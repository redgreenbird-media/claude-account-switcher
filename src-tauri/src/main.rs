// No console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod apps;
mod claude;
mod instances;
mod live;
mod names;
mod parallel;
mod profiles;
mod shell;
mod usage;

use profiles::{Store, Target};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, WindowEvent,
};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_dialog::DialogExt as _;

const PANEL: &str = "panel";
const TRAY: &str = "main";
const WIDTH: f64 = 380.0;
/// A names lookup that found nothing is tried again after this long (a fresh sign-in fills the cache later).
const NAMES_RETRY: Duration = Duration::from_secs(120);
/// How long a new sign-in ("Neu anmelden") is waited for before the account goes back unchanged.
const RELOGIN_WAIT: Duration = Duration::from_secs(15 * 60);
/// A new login counts as done once Claude has not changed it for this long (it writes a token per org).
const RELOGIN_SETTLE: Duration = Duration::from_secs(8);

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Settings {
    /// Off once the user unticks "Mit Windows starten"; on by default.
    no_autostart: bool,
    last_folder: Option<String>,
    /// The shortcuts written per account ("als App einrichten").
    apps: BTreeMap<String, Vec<PathBuf>>,
}

struct App {
    store: Store,
    names: Mutex<HashMap<String, names::Info>>,
    tried: Mutex<HashMap<String, Instant>>,
    /// What a running switch is doing.
    busy: Mutex<Option<String>>,
    /// The last switch's error, until the next one.
    error: Mutex<Option<String>>,
    /// A new sign-in is waited for in the main Desktop ("Neu anmelden").
    waiting: AtomicBool,
    /// Asks that wait to stop and give the account back as it is.
    cancel: AtomicBool,
    hidden_at: Mutex<Option<Instant>>,
    settings: Mutex<Settings>,
    /// Asks the live poll to read now instead of at its next minute.
    poll_now: Mutex<Option<mpsc::Sender<()>>>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountView {
    id: String,
    email: String,
    name: String,
    is_current: bool,
    has_profile: bool,
    windows: Vec<usage::Window>,
    measured_at: Option<i64>,
    /// The e-mail the account's terminal login belongs to, once signed in there.
    terminal: Option<String>,
    /// Runs in a Claude Desktop window of its own.
    in_window: bool,
    /// Its Claude Desktop runs, in the main one or its own window, so it can be closed.
    running: bool,
    /// A Code session's engine runs in that Desktop.
    code_running: bool,
    /// The name its app and window carry: `Claude (<label>)`.
    label: String,
    /// What its icon was drawn from, once there is one.
    icon_key: Option<String>,
    /// Set up as an app of its own: its shortcuts are there.
    app: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct View {
    found: bool,
    current: Option<String>,
    busy: Option<String>,
    /// The busy step is the wait for a new sign-in, which can be cancelled.
    waiting: bool,
    error: Option<String>,
    accounts: Vec<AccountView>,
    now: i64,
}

impl App {
    fn settings_file(&self) -> PathBuf {
        self.store.root.join("app-settings.json")
    }

    fn save_settings(&self) {
        if let Ok(b) = serde_json::to_vec_pretty(&*self.settings.lock().unwrap()) {
            let _ = fs::write(self.settings_file(), b);
        }
    }

    /// Every login on disk the live poll reads tokens from: the main Desktop's, each account's own
    /// window's, and the saved profiles' (encrypted with the main Desktop's key).
    fn live_sources(&self) -> Vec<live::Source> {
        let Some(main) = claude::find_user_data() else { return Vec::new() };
        let main_state = main.join("Local State");
        let mut sources = vec![live::Source { config: main.join("config.json"), local_state: main_state.clone() }];
        for id in self.store.saved() {
            sources.push(live::Source { config: self.store.profiles().join(&id).join("auth.json"), local_state: main_state.clone() });
        }
        for e in fs::read_dir(self.store.root.join("desktop")).into_iter().flatten().flatten() {
            let dir = e.path();
            sources.push(live::Source { config: dir.join("config.json"), local_state: dir.join("Local State") });
        }
        sources
    }

    /// Name, e-mail and organization of `id`, from the cache or the account's own web data.
    fn info(&self, id: &str, data_dir: &Path) -> Option<names::Info> {
        if let Some(i) = self.names.lock().unwrap().get(id).filter(|i| !i.org.is_empty()) {
            return Some(i.clone());
        }
        let due = self.tried.lock().unwrap().get(id).map_or(true, |t| t.elapsed() > NAMES_RETRY);
        if due {
            self.tried.lock().unwrap().insert(id.to_string(), Instant::now());
            if let Some(found) = names::find(data_dir, id) {
                let mut names = self.names.lock().unwrap();
                names.insert(id.to_string(), found);
                if let Ok(b) = serde_json::to_vec_pretty(&*names) {
                    let _ = fs::write(self.store.root.join("names.json"), b);
                }
            }
        }
        self.names.lock().unwrap().get(id).cloned()
    }

    /// The name an account's app and windows carry, once its name or e-mail is known.
    fn label(&self, id: &str) -> Option<String> {
        self.names.lock().unwrap().get(id).map(|i| apps::label(&i.name, &i.email)).filter(|l| !l.is_empty())
    }

    /// Writes the account's shortcuts, or removes them, and keeps where they are.
    fn set_app(&self, id: &str, on: bool) -> Result<(), String> {
        let old = self.settings.lock().unwrap().apps.remove(id).unwrap_or_default();
        apps::remove_shortcuts(&old);
        let result = if on {
            let account = self.view().accounts.into_iter().find(|a| a.id == id).ok_or("unbekannter Account")?;
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            self.store.create_shortcuts(&exe, id, &account.label, &account.email).map(|paths| {
                self.settings.lock().unwrap().apps.insert(id.to_string(), paths);
            })
        } else {
            self.store.log(&format!("app {id}: shortcuts removed"));
            Ok(())
        };
        self.save_settings();
        result
    }

    /// Renames the shortcuts of an account whose name changed since they were written.
    fn sync_apps(&self, view: &View) {
        let set: Vec<(String, Vec<PathBuf>)> = self.settings.lock().unwrap().apps.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        for (id, paths) in set {
            let Some(a) = view.accounts.iter().find(|a| a.id == id) else { continue };
            if paths.iter().any(|p| p.exists()) && apps::shortcut_paths(&apps::app_name(&a.label)) != paths {
                let _ = self.set_app(&id, true);
            }
        }
    }

    /// Account names in the titles of the running Desktops, and their own taskbar button with the
    /// account's name and icon for the accounts' own windows (the main Desktop keeps Claude's).
    fn decorate(&self) {
        let Some(main) = claude::find_user_data() else { return };
        let Ok(exe) = std::env::current_exe() else { return };
        if let Some(label) = claude::signed_in(&main).and_then(|id| self.label(&id)) {
            shell::decorate(&claude::claude_pids(&main), &label, None);
        }
        for e in fs::read_dir(self.store.root.join("desktop")).into_iter().flatten().flatten() {
            let id = e.file_name().to_string_lossy().to_string();
            let Some(label) = claude::is_uuid(&id).then(|| self.label(&id)).flatten() else { continue };
            let pids = claude::claude_pids(&e.path());
            if !pids.is_empty() {
                shell::decorate(&pids, &label, Some(&self.store.identity(&exe, &id, &label)));
            }
        }
    }

    fn view(&self) -> View {
        let now = usage::now_ms();
        let user_data = claude::find_user_data();
        let current = user_data.as_deref().and_then(claude::signed_in);
        let mut ids: Vec<String> = current.iter().cloned().collect();
        for id in self.store.saved() {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        let recorded = usage::recorded(&self.store.root);
        let history = user_data.as_deref().map(usage::history).unwrap_or_default();

        let infos: Vec<(String, Option<names::Info>)> = ids
            .iter()
            .map(|id| {
                let dir = match (&user_data, Some(id) == current.as_ref()) {
                    (Some(ud), true) => ud.clone(),
                    _ => self.store.profiles().join(id).join("data"),
                };
                (id.clone(), self.info(id, &dir))
            })
            .collect();
        // The org the account's usage is counted under: the mod knows it for sure, the web data's first membership otherwise.
        let org_of = |id: &str, info: &Option<names::Info>| {
            recorded.get(id).map(|r| r.org.clone()).filter(|o| !o.is_empty()).or_else(|| info.as_ref().map(|i| i.org.clone())).unwrap_or_default()
        };
        let orgs: Vec<String> = infos.iter().map(|(id, i)| org_of(id, i)).collect();

        let accounts = infos
            .iter()
            .zip(&orgs)
            .map(|((id, info), org)| {
                // Desktop's samples name only the org: use them when no other account shares it.
                let shared = (!org.is_empty() && orgs.iter().filter(|o| *o == org).count() == 1).then(|| history.get(org)).flatten();
                // The account's own window samples only this account: its org's figures, or its newest ones.
                let own_dir = self.store.instance(id);
                let own = (self.store.instance_account(id).as_deref() == Some(id.as_str())).then(|| usage::history(&own_dir)).unwrap_or_default();
                let own = own.get(org).or_else(|| own.values().max_by_key(|s| s.at)).cloned();
                let sample = [shared.cloned(), own].into_iter().flatten().max_by_key(|s| s.at);
                let rec = recorded.get(id);
                let windows = usage::windows(rec, sample.as_ref(), now);
                let is_current = Some(id) == current.as_ref();
                let open: Vec<bool> = self.store.desktops(user_data.as_deref(), id).iter().filter_map(|d| claude::running(d)).collect();
                let email = info
                    .as_ref()
                    .map(|i| i.email.clone())
                    .or_else(|| rec.map(|r| r.email.clone()))
                    .filter(|e| !e.is_empty())
                    .unwrap_or_else(|| format!("Account {}", &id[..8]));
                AccountView {
                    id: id.clone(),
                    name: info.as_ref().map(|i| i.name.clone()).unwrap_or_default(),
                    is_current,
                    has_profile: self.store.has_profile(id),
                    measured_at: windows.iter().filter_map(|w| w.at).max(),
                    windows,
                    terminal: parallel::signed_in_as(id),
                    in_window: !is_current && !open.is_empty(),
                    running: !open.is_empty(),
                    code_running: open.contains(&true),
                    label: apps::label(&info.as_ref().map(|i| i.name.clone()).unwrap_or_default(), &email),
                    icon_key: self.store.icon_key(id),
                    app: self.settings.lock().unwrap().apps.get(id).is_some_and(|p| p.iter().any(|p| p.exists())),
                    email,
                }
            })
            .collect();

        View {
            found: user_data.is_some(),
            current,
            busy: self.busy.lock().unwrap().clone(),
            waiting: self.waiting.load(Ordering::SeqCst),
            error: self.error.lock().unwrap().clone(),
            accounts,
            now,
        }
    }
}

/// Recomputes the view: tray tooltip, `view.json` for the mod, the panel if it is open.
fn refresh(app: &AppHandle) -> View {
    let st = app.state::<App>();
    let view = st.view();
    let current = view.accounts.iter().find(|a| a.is_current);
    let tip = match current {
        Some(a) => {
            let figures: Vec<String> = a
                .windows
                .iter()
                .map(|w| format!("{} {}", if w.kind == "five_hour" { "5h" } else { "Woche" }, w.percent.map_or("–".into(), |p| format!("{} %", p.round()))))
                .collect();
            format!("Claude: {}\n{}", a.email, figures.join(" · "))
        }
        None => "Claude Accounts".into(),
    };
    if let Some(tray) = app.tray_by_id(TRAY) {
        let _ = tray.set_tooltip(Some(tip.chars().take(120).collect::<String>()));
    }
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    let mut file = serde_json::to_value(&view).unwrap_or_default();
    file["app"] = serde_json::Value::String(exe);
    let _ = claude::write_json(&st.store.root.join("view.json"), &file);
    let _ = app.emit("view", &view);
    st.sync_apps(&view);
    view
}

fn begin_swap(app: &AppHandle, target: Target) -> Result<(), String> {
    let st = app.state::<App>();
    let user_data = claude::find_user_data().ok_or("Claude Desktop nicht gefunden")?;
    let expect = claude::signed_in(&user_data);
    let what = match &target {
        Target::Account(id) => {
            if expect.as_deref() == Some(id.as_str()) {
                return Err("Dieser Account ist schon angemeldet".into());
            }
            let email = st.view().accounts.into_iter().find(|a| &a.id == id).map(|a| a.email).unwrap_or_default();
            format!("Wechsle zu {email} – Claude startet neu …")
        }
        Target::New => "Melde ab für einen neuen Account – Claude startet neu …".into(),
    };
    claim(app, what)?;
    refresh(app);
    let app = app.clone();
    std::thread::spawn(move || {
        let st = app.state::<App>();
        let result = match &target {
            // The account's own window gives the account up first.
            Target::Account(id) => st.store.take_back(id),
            Target::New => Ok(()),
        }
        .and_then(|_| st.store.swap(&user_data, expect.as_deref(), &target, true));
        *st.busy.lock().unwrap() = None;
        *st.error.lock().unwrap() = result.err();
        refresh(&app);
    });
    Ok(())
}

/// Takes the busy slot for a switch, or says one is running.
fn claim(app: &AppHandle, what: String) -> Result<(), String> {
    let st = app.state::<App>();
    let mut busy = st.busy.lock().unwrap();
    if busy.is_some() {
        return Err("Es läuft schon ein Wechsel oder ein Schliessen".into());
    }
    *busy = Some(what);
    *st.error.lock().unwrap() = None;
    Ok(())
}

/// Ends the account's Claude Desktop with all its processes: closing its window only hides it in
/// the tray. Other accounts' Desktops keep running.
fn begin_close(app: &AppHandle, id: String) -> Result<(), String> {
    let st = app.state::<App>();
    let email = st.view().accounts.into_iter().find(|a| a.id == id).ok_or("unbekannter Account")?.email;
    claim(app, format!("Schliesse Claude Desktop von {email} …"))?;
    refresh(app);
    let app = app.clone();
    std::thread::spawn(move || {
        let st = app.state::<App>();
        // Read now that no switch can move the account.
        let desktops = st.store.desktops(claude::find_user_data().as_deref(), &id);
        let result = desktops.iter().try_for_each(|dir| claude::stop(dir));
        st.store.log(&format!("close {id}: {}", result.as_ref().map_or_else(String::as_str, |_| "done")));
        *st.busy.lock().unwrap() = None;
        *st.error.lock().unwrap() = result.err();
        refresh(&app);
    });
    Ok(())
}

/// A new sign-in for an account whose login Claude calls too old, in the main Desktop.
///
/// An account's own window cannot sign in again: the browser hands the sign-in back with a
/// `claude://` link, and Windows opens those in the main Desktop (the package itself, started
/// without `--user-data-dir`). So the account is switched into the main Desktop, where the user
/// signs in; once Claude holds a new login for the same account, the main Desktop's account comes
/// back and the window opens again with the new login.
fn begin_relogin(app: &AppHandle, id: String) -> Result<(), String> {
    let st = app.state::<App>();
    let main = claude::find_user_data().ok_or("Claude Desktop nicht gefunden")?;
    let before = claude::signed_in(&main);
    if before.as_deref() == Some(id.as_str()) {
        return Err("Dieser Account ist im Haupt-Desktop angemeldet: dort direkt neu anmelden".into());
    }
    let account = st.view().accounts.into_iter().find(|a| a.id == id).ok_or("unbekannter Account")?;
    if !account.has_profile && !account.in_window {
        return Err(format!("kein gespeicherter Login für {}", account.email));
    }
    claim(app, format!("Wechsle {} in den Haupt-Desktop zum Neu-Anmelden …", account.email))?;
    st.cancel.store(false, Ordering::SeqCst);
    refresh(app);
    let app = app.clone();
    std::thread::spawn(move || {
        let st = app.state::<App>();
        let result = relogin_steps(&app, &main, &id, &account.email, before.as_deref(), account.in_window);
        st.waiting.store(false, Ordering::SeqCst);
        *st.busy.lock().unwrap() = None;
        *st.error.lock().unwrap() = result.err();
        refresh(&app);
    });
    Ok(())
}

fn relogin_steps(app: &AppHandle, main: &Path, id: &str, email: &str, before: Option<&str>, reopen: bool) -> Result<(), String> {
    let st = app.state::<App>();
    let set_busy = |text: String| {
        *st.busy.lock().unwrap() = Some(text);
        refresh(app);
    };
    st.store.log(&format!("relogin {id}: start"));
    st.store.take_back(id)?;
    st.store.swap(main, before, &Target::Account(id.to_string()), true)?;

    let token = |p: &Path| claude::read_json(&p.join("config.json")).and_then(|c| c.get("oauth:tokenCacheV2").cloned());
    let old = token(main);
    st.waiting.store(true, Ordering::SeqCst);
    set_busy(format!("Im Claude-Desktop-Fenster bei {email} neu anmelden (Sign in again). Danach geht es von selbst zurück."));
    let started = Instant::now();
    let mut changed_at: Option<(Instant, Option<serde_json::Value>)> = None;
    let outcome = loop {
        if st.cancel.load(Ordering::SeqCst) {
            break Err(None);
        }
        if started.elapsed() > RELOGIN_WAIT {
            break Err(Some(format!("keine neue Anmeldung für {email} innert 15 Minuten")));
        }
        std::thread::sleep(Duration::from_secs(1));
        let now = token(main);
        match claude::signed_in(main) {
            Some(other) if other != id => {
                st.waiting.store(false, Ordering::SeqCst);
                st.store.log(&format!("relogin {id}: main Desktop signed in as {other} instead"));
                return Err(format!("Im Haupt-Desktop ist jetzt ein anderer Account angemeldet als {email}; nichts zurückgewechselt"));
            }
            Some(_) if now.is_some() && now != old => match &changed_at {
                Some((at, seen)) if *seen == now => {
                    if at.elapsed() >= RELOGIN_SETTLE {
                        break Ok(());
                    }
                }
                _ => changed_at = Some((Instant::now(), now)),
            },
            _ => changed_at = None,
        }
    };
    st.waiting.store(false, Ordering::SeqCst);
    st.store.log(&format!("relogin {id}: {}", if outcome.is_ok() { "new login" } else { "no new login" }));

    if let Some(prev) = before {
        set_busy(format!("Wechsle zurück, {email} kommt wieder in sein Fenster …"));
        st.store.swap(main, Some(id), &Target::Account(prev.to_string()), true)?;
        if reopen {
            st.store.open_instance(main, id)?;
        }
    }
    // Cancelled is no error; the account is back as it was.
    outcome.or_else(|e| e.map_or(Ok(()), Err))
}

// ---- commands ---------------------------------------------------------------

#[tauri::command]
fn get_view(app: AppHandle) -> View {
    refresh(&app)
}

#[tauri::command]
fn switch_account(app: AppHandle, id: String) -> Result<(), String> {
    if !claude::is_uuid(&id) {
        return Err("ungültige Account-ID".into());
    }
    begin_swap(&app, Target::Account(id))
}

#[tauri::command]
fn add_account(app: AppHandle) -> Result<(), String> {
    begin_swap(&app, Target::New)
}

#[tauri::command]
fn relogin(app: AppHandle, id: String) -> Result<(), String> {
    if !claude::is_uuid(&id) {
        return Err("ungültige Account-ID".into());
    }
    begin_relogin(&app, id)
}

#[tauri::command]
fn close_desktop(app: AppHandle, id: String) -> Result<(), String> {
    if !claude::is_uuid(&id) {
        return Err("ungültige Account-ID".into());
    }
    begin_close(&app, id)
}

/// Stops waiting for a new sign-in; the account goes back as it is.
#[tauri::command]
fn cancel_relogin(app: AppHandle) {
    app.state::<App>().cancel.store(true, Ordering::SeqCst);
}

/// Opens the account in a Claude Desktop window of its own, next to the main one. The account
/// signed in to the main Desktop brings that one to the front (started again, Claude shows its window).
fn open_window(app: &AppHandle, id: &str) -> Result<(), String> {
    let st = app.state::<App>();
    let main = claude::find_user_data().ok_or("Claude Desktop nicht gefunden")?;
    if claude::signed_in(&main).as_deref() == Some(id) {
        return claude::start(&main);
    }
    let result = st.store.open_instance(&main, id);
    refresh(app);
    result
}

#[tauri::command]
async fn open_desktop(app: AppHandle, id: String) -> Result<(), String> {
    if !claude::is_uuid(&id) {
        return Err("ungültige Account-ID".into());
    }
    tauri::async_runtime::spawn_blocking(move || open_window(&app, &id)).await.map_err(|e| e.to_string())?
}

/// Claude's logo as a data URL, for the panel to draw the accounts' icons on; `None` without Claude.
#[tauri::command]
fn claude_logo() -> Option<String> {
    use base64::Engine as _;
    let png = fs::read(claude::logo(&claude::find_user_data()?)?).ok()?;
    Some(format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png)))
}

/// Keeps the icon the panel drew for an account: PNGs of several sizes, as base64.
#[tauri::command]
fn save_icon(app: AppHandle, id: String, key: String, pngs: Vec<String>) -> Result<(), String> {
    use base64::Engine as _;
    if !claude::is_uuid(&id) || key.len() > 200 || pngs.len() > 8 {
        return Err("ungültiges Icon".into());
    }
    let pngs = pngs
        .iter()
        .map(|p| base64::engine::general_purpose::STANDARD.decode(p.trim_start_matches("data:image/png;base64,")).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    if pngs.iter().map(Vec::len).sum::<usize>() > 4 << 20 {
        return Err("Icon zu gross".into());
    }
    app.state::<App>().store.save_icon(&id, &key, &pngs)
}

/// Sets the account up as an app of its own (shortcuts in the Start menu and on the desktop) or removes it.
#[tauri::command]
async fn set_app(app: AppHandle, id: String, on: bool) -> Result<(), String> {
    if !claude::is_uuid(&id) {
        return Err("ungültige Account-ID".into());
    }
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || handle.state::<App>().set_app(&id, on)).await.map_err(|e| e.to_string())??;
    refresh(&app);
    Ok(())
}

/// Asks for a folder and opens a terminal there running Claude Code with the account's own login.
#[tauri::command]
async fn open_terminal(app: AppHandle, id: String) -> Result<(), String> {
    if !claude::is_uuid(&id) {
        return Err("ungültige Account-ID".into());
    }
    hide_panel(app.clone());
    let st = app.state::<App>();
    let account = st.view().accounts.into_iter().find(|a| a.id == id).ok_or("unbekannter Account")?;
    let start = st.settings.lock().unwrap().last_folder.clone().map(PathBuf::from).filter(|p| p.is_dir());
    let mut dialog = app.dialog().file().set_title(format!("Ordner für Claude Code ({})", account.email));
    if let Some(dir) = start {
        dialog = dialog.set_directory(dir);
    }
    let Some(folder) = tauri::async_runtime::spawn_blocking(move || dialog.blocking_pick_folder()).await.map_err(|e| e.to_string())? else {
        return Ok(());
    };
    let folder = folder.into_path().map_err(|e| e.to_string())?;
    st.settings.lock().unwrap().last_folder = Some(folder.to_string_lossy().to_string());
    st.save_settings();
    parallel::launch(&id, &account.email, &folder)
}

#[tauri::command]
fn hide_panel(app: AppHandle) {
    if let Some(w) = app.get_webview_window(PANEL) {
        let _ = w.hide();
        *app.state::<App>().hidden_at.lock().unwrap() = Some(Instant::now());
    }
}

/// Sizes the panel to its content and puts it above the tray, in the work area's corner.
#[tauri::command]
fn fit_panel(app: AppHandle, height: f64) {
    let Some(w) = app.get_webview_window(PANEL) else { return };
    let height = height.clamp(120.0, 900.0);
    let _ = w.set_size(LogicalSize::new(WIDTH, height));
    let monitor = w.current_monitor().ok().flatten().or_else(|| w.primary_monitor().ok().flatten());
    if let Some(m) = monitor {
        let scale = m.scale_factor();
        let area = m.work_area();
        let (pw, ph) = ((WIDTH * scale) as i32, (height * scale) as i32);
        let margin = (12.0 * scale) as i32;
        let x = area.position.x + area.size.width as i32 - pw - margin;
        let y = area.position.y + area.size.height as i32 - ph - margin;
        let _ = w.set_position(PhysicalPosition::new(x, y));
    }
}

fn show_panel(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(PANEL) {
        if let Some(tx) = app.state::<App>().poll_now.lock().unwrap().as_ref() {
            let _ = tx.send(());
        }
        refresh(app);
        let _ = app.emit("shown", ());
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn toggle_panel(app: &AppHandle) {
    let Some(w) = app.get_webview_window(PANEL) else { return };
    if w.is_visible().unwrap_or(false) {
        hide_panel(app.clone());
        return;
    }
    // A click on the tray icon first takes the focus from an open panel, which hides it: that click means "close".
    let just_hidden = app.state::<App>().hidden_at.lock().unwrap().is_some_and(|t| t.elapsed() < Duration::from_millis(350));
    if !just_hidden {
        show_panel(app);
    }
}

fn set_autostart(app: &AppHandle, on: bool) {
    if cfg!(debug_assertions) {
        return;
    }
    let al = app.autolaunch();
    if on {
        let _ = al.enable();
    } else if al.is_enabled().unwrap_or(false) {
        let _ = al.disable();
    }
}

/// `--switch <uuid>` / `--add` / `--desktop <uuid>` (from the Claude Code mod and the account shortcuts), `--app <uuid> on|off`, `--terminal <uuid> <folder>`, else open the panel unless started `--hidden`.
fn handle_args(app: &AppHandle, args: &[String]) {
    let pos = |flag: &str| args.iter().position(|a| a == flag);
    let result = if let Some(i) = pos("--switch") {
        match args.get(i + 1).filter(|id| claude::is_uuid(id)) {
            Some(id) => begin_swap(app, Target::Account(id.clone())),
            None => Err("--switch braucht eine Account-ID".into()),
        }
    } else if let Some(i) = pos("--desktop") {
        match args.get(i + 1).filter(|id| claude::is_uuid(id)) {
            Some(id) => open_window(app, id),
            None => Err("--desktop braucht eine Account-ID".into()),
        }
    } else if let Some(i) = pos("--app") {
        // `--app <uuid> on|off`: the panel's App button and its removal.
        match (args.get(i + 1).filter(|id| claude::is_uuid(id)), args.get(i + 2).map(String::as_str)) {
            (Some(id), Some(on @ ("on" | "off"))) => {
                let result = app.state::<App>().set_app(id, on == "on");
                refresh(app);
                result
            }
            _ => Err("--app braucht eine Account-ID und on oder off".into()),
        }
    } else if pos("--add").is_some() {
        begin_swap(app, Target::New)
    } else if let Some(i) = pos("--terminal") {
        // `--terminal <uuid> <folder>`: the panel's Terminal button without the folder picker.
        match (args.get(i + 1).filter(|id| claude::is_uuid(id)), args.get(i + 2)) {
            (Some(id), Some(folder)) => {
                let email = app.state::<App>().view().accounts.into_iter().find(|a| &a.id == id).map(|a| a.email).unwrap_or_else(|| id.clone());
                parallel::launch(id, &email, Path::new(folder))
            }
            _ => Err("--terminal braucht eine Account-ID und einen Ordner".into()),
        }
    } else {
        if pos("--hidden").is_none() {
            show_panel(app);
        }
        Ok(())
    };
    if let Err(e) = result {
        *app.state::<App>().error.lock().unwrap() = Some(e);
        show_panel(app);
    }
}

/// Started from inside a job object (a shell in a Claude Code session, an installer
/// run from one), this app would end with that job: closing Claude for a switch
/// ends its job and with it the switch halfway. Starts a copy outside the job
/// instead and returns true, so this one exits before claiming the single instance.
#[cfg(windows)]
fn left_job() -> bool {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use windows_sys::Win32::System::{
        JobObjects::IsProcessInJob,
        Threading::{GetCurrentProcess, CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW},
    };

    const MARK: &str = "--detached";
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut in_job = 0;
    let checked = unsafe { IsProcessInJob(GetCurrentProcess(), std::ptr::null_mut(), &mut in_job) } != 0;
    if cfg!(debug_assertions) || !checked || in_job == 0 || args.iter().any(|a| a == MARK) {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else { return false };
    // Most jobs let a child break away; Claude's do.
    if Command::new(&exe).args(&args).arg(MARK).creation_flags(CREATE_BREAKAWAY_FROM_JOB).spawn().is_ok() {
        return true;
    }
    // Otherwise WMI starts it, which is never inside the caller's job.
    let line = std::iter::once(exe.to_string_lossy().to_string())
        .chain(args)
        .chain([MARK.to_string()])
        .map(|a| format!("\"{}\"", a.replace('"', "")))
        .collect::<Vec<_>>()
        .join(" ");
    let command = format!(
        "$r = Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{{ CommandLine = '{}' }}; exit $r.ReturnValue",
        line.replace('\'', "''")
    );
    Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &command])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(not(windows))]
fn left_job() -> bool {
    false
}

fn main() {
    if left_job() {
        return;
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _| handle_args(app, &args)))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, Some(vec!["--hidden"])))
        .invoke_handler(tauri::generate_handler![get_view, switch_account, add_account, relogin, cancel_relogin, close_desktop, open_desktop, open_terminal, set_app, save_icon, claude_logo, hide_panel, fit_panel])
        .setup(|app| {
            let root = claude::local_app_data().join("ClaudeAccountSwitcher");
            fs::create_dir_all(root.join("profiles"))?;
            fs::create_dir_all(root.join("limits"))?;
            let names: HashMap<String, names::Info> = fs::read(root.join("names.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
            let settings: Settings = fs::read(root.join("app-settings.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
            let autostart = !settings.no_autostart;
            app.manage(App {
                store: Store { root },
                names: Mutex::new(names),
                tried: Mutex::default(),
                busy: Mutex::default(),
                error: Mutex::default(),
                waiting: AtomicBool::new(false),
                cancel: AtomicBool::new(false),
                hidden_at: Mutex::default(),
                settings: Mutex::new(settings),
                poll_now: Mutex::default(),
            });
            set_autostart(app.handle(), autostart);

            let open_item = MenuItem::with_id(app, "open", "Accounts öffnen", true, None::<&str>)?;
            let auto_item = CheckMenuItem::with_id(app, "autostart", "Mit Windows starten", true, autostart, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "Beenden", true, None::<&str>)?;
            TrayIconBuilder::with_id(TRAY)
                .icon(app.default_window_icon().cloned().ok_or("icon missing")?)
                .tooltip("Claude Accounts")
                .menu(&Menu::with_items(app, &[&open_item, &auto_item, &quit_item])?)
                .show_menu_on_left_click(false)
                .on_menu_event(move |app, e| match e.id.as_ref() {
                    "open" => show_panel(app),
                    "autostart" => {
                        let st = app.state::<App>();
                        let on = {
                            let mut s = st.settings.lock().unwrap();
                            s.no_autostart = !s.no_autostart;
                            !s.no_autostart
                        };
                        st.save_settings();
                        set_autostart(app, on);
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, e| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                        toggle_panel(tray.app_handle());
                    }
                })
                .build(app)?;

            let handle = app.handle().clone();
            std::thread::spawn(move || loop {
                refresh(&handle);
                std::thread::sleep(Duration::from_secs(30));
            });
            // Account names and icons on the Desktops' windows, soon after a window opens.
            let handle = app.handle().clone();
            std::thread::spawn(move || loop {
                handle.state::<App>().decorate();
                std::thread::sleep(Duration::from_secs(2));
            });
            // Live limits from Anthropic, every minute and when the panel opens (at most every 15 s).
            let (tx, rx) = mpsc::channel::<()>();
            *app.state::<App>().poll_now.lock().unwrap() = Some(tx);
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let Some(mut poller) = live::Poller::new() else { return };
                loop {
                    let st = handle.state::<App>();
                    let started = Instant::now();
                    if !poller.poll(&st.live_sources(), &st.store.root.join("limits")).is_empty() {
                        refresh(&handle);
                    }
                    let _ = rx.recv_timeout(Duration::from_secs(60));
                    while rx.try_recv().is_ok() {}
                    if let Some(rest) = Duration::from_secs(15).checked_sub(started.elapsed()) {
                        std::thread::sleep(rest);
                    }
                }
            });
            let args: Vec<String> = std::env::args().collect();
            handle_args(app.handle(), &args);
            Ok(())
        })
        .on_window_event(|window, event| match event {
            WindowEvent::Focused(false) if window.label() == PANEL => hide_panel(window.app_handle().clone()),
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                hide_panel(window.app_handle().clone());
            }
            _ => {}
        })
        .run(tauri::generate_context!())
        .expect("error while running Claude Accounts");
}