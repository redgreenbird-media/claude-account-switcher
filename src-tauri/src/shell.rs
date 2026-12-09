//! Windows shell: shortcuts, and how Claude Desktop's windows show in the taskbar.
//!
//! The taskbar groups windows by their AppUserModelID. Claude's windows get the
//! package's, so every Desktop, whatever its account, shares one button. A
//! window's ID and relaunch properties can be set from outside the process
//! (they live in the window's property store), which gives an account's own
//! window a taskbar button of its own, with the account's name and icon.

use std::path::PathBuf;

/// How an account's own window shows in the taskbar.
pub struct Identity {
    pub aumid: String,
    /// The taskbar button's name, `Claude (Name)`.
    pub name: String,
    /// What a pinned button starts.
    pub relaunch: String,
    pub icon: PathBuf,
}

/// The title with the account's name after it, `None` where it has it already (or has no title).
pub fn titled(current: &str, label: &str) -> Option<String> {
    let suffix = format!(" ({label})");
    (!current.is_empty() && !current.ends_with(&suffix)).then(|| format!("{current}{suffix}"))
}

#[cfg(windows)]
pub use imp::{create_shortcut, decorate, known_folder, package_path, Folder};

#[cfg(windows)]
mod imp {
    use super::{titled, Identity};
    use std::{
        path::{Path, PathBuf},
        sync::Mutex,
        time::SystemTime,
    };
    use windows::{
        core::{Interface, HSTRING, PCWSTR, PWSTR},
        Win32::{
            Foundation::{HANDLE, HWND, LPARAM, PROPERTYKEY, WPARAM},
            Storage::{
                EnhancedStorage::{PKEY_AppUserModel_ID, PKEY_AppUserModel_RelaunchCommand, PKEY_AppUserModel_RelaunchDisplayNameResource, PKEY_AppUserModel_RelaunchIconResource},
                Packaging::Appx::{GetPackagePathByFullName, GetPackagesByPackageFamily},
            },
            System::{
                Com::{CoCreateInstance, CoInitializeEx, CoTaskMemAlloc, CoTaskMemFree, CoUninitialize, IPersistFile, StructuredStorage::{PropVariantClear, PROPVARIANT}, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED},
                Variant::VT_LPWSTR,
            },
            UI::{
                Shell::{FOLDERID_Desktop, FOLDERID_Programs, IShellLinkW, PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow}, SHGetKnownFolderPath, ShellLink, KF_FLAG_DEFAULT},
                WindowsAndMessaging::{
                    EnumWindows, GetSystemMetrics, GetWindow, GetWindowLongW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, LoadImageW, SendMessageTimeoutW, GWL_EXSTYLE, GW_OWNER, ICON_BIG, ICON_SMALL, IMAGE_ICON,
                    LR_LOADFROMFILE, SMTO_ABORTIFHUNG, SM_CXICON, SM_CXSMICON, WM_GETICON, WM_SETICON, WM_SETTEXT, WS_EX_TOOLWINDOW,
                },
            },
        },
    };

    pub enum Folder {
        StartMenu,
        Desktop,
    }

    pub fn known_folder(which: Folder) -> Option<PathBuf> {
        let id = match which {
            Folder::StartMenu => &FOLDERID_Programs,
            Folder::Desktop => &FOLDERID_Desktop,
        };
        unsafe {
            let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
            let path = p.to_string().ok().map(PathBuf::from);
            CoTaskMemFree(Some(p.0 as _));
            path
        }
    }

    /// The folder a packaged app of this family is installed in.
    pub fn package_path(family: &str) -> Option<PathBuf> {
        unsafe {
            let family = HSTRING::from(family);
            let (mut count, mut len) = (0u32, 0u32);
            let _ = GetPackagesByPackageFamily(&family, &mut count, None, &mut len, None);
            if count == 0 || len == 0 {
                return None;
            }
            let mut names = vec![PWSTR::null(); count as usize];
            let mut buf = vec![0u16; len as usize];
            if GetPackagesByPackageFamily(&family, &mut count, Some(names.as_mut_ptr()), &mut len, Some(PWSTR(buf.as_mut_ptr()))).is_err() {
                return None;
            }
            // Several versions while an update is staged: the last is the newest.
            let name = PCWSTR(names.last()?.0);
            let mut len = 0u32;
            let _ = GetPackagePathByFullName(name, &mut len, None);
            let mut path = vec![0u16; len as usize];
            GetPackagePathByFullName(name, &mut len, Some(PWSTR(path.as_mut_ptr()))).ok().ok()?;
            Some(PathBuf::from(String::from_utf16_lossy(&path[..len.saturating_sub(1) as usize])))
        }
    }

    /// A string property value in COM memory, handed over to the store: a window's store frees the
    /// string it is given (one from Rust's heap corrupted it), so it is never freed here. A few
    /// bytes leak where a store copies instead.
    fn text_value(text: &[u16]) -> PROPVARIANT {
        let mut v = PROPVARIANT::default();
        unsafe {
            let copy = CoTaskMemAlloc(std::mem::size_of_val(text)) as *mut u16;
            if copy.is_null() {
                return v;
            }
            std::ptr::copy_nonoverlapping(text.as_ptr(), copy, text.len());
            let inner = &mut *v.Anonymous.Anonymous;
            inner.vt = VT_LPWSTR;
            inner.Anonymous.pwszVal = PWSTR(copy);
        }
        v
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn read_text(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
        unsafe {
            let mut v = store.GetValue(key).ok()?;
            let inner = &*v.Anonymous.Anonymous;
            let s = (inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null()).then(|| inner.Anonymous.pwszVal.to_string().unwrap_or_default());
            let _ = PropVariantClear(&mut v);
            s
        }
    }

    /// Sets `key` to `value` unless it has that value already; true when it changed something.
    fn set_text(store: &IPropertyStore, key: &PROPERTYKEY, value: &str) -> bool {
        if read_text(store, key).as_deref() == Some(value) {
            return false;
        }
        let text = wide(value);
        unsafe { store.SetValue(key, &text_value(&text)).is_ok() }
    }

    /// Runs `f` on a thread of its own in a single-threaded COM apartment, as the shell's objects want.
    fn in_sta<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
        std::thread::spawn(move || unsafe {
            let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let result = f();
            if com.is_ok() {
                CoUninitialize();
            }
            result
        })
        .join()
        .unwrap_or_else(|_| Err("abgebrochen".into()))
    }

    /// Writes a shortcut that starts `target args`, with this icon, and groups in the taskbar under `aumid`.
    pub fn create_shortcut(link: &Path, target: &Path, args: &str, icon: &Path, description: &str, aumid: &str) -> Result<(), String> {
        let (link, target, icon) = (link.to_path_buf(), target.to_path_buf(), icon.to_path_buf());
        let (args, description, aumid) = (args.to_string(), description.to_string(), aumid.to_string());
        in_sta(move || unsafe {
            let fail = |e: windows::core::Error| format!("Verknüpfung {}: {}", link.display(), e.message());
            let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(fail)?;
            shell.SetPath(&HSTRING::from(target.as_os_str())).map_err(fail)?;
            shell.SetArguments(&HSTRING::from(args)).map_err(fail)?;
            shell.SetIconLocation(&HSTRING::from(icon.as_os_str()), 0).map_err(fail)?;
            shell.SetDescription(&HSTRING::from(description)).map_err(fail)?;
            let store: IPropertyStore = shell.cast().map_err(fail)?;
            let id = wide(&aumid);
            store.SetValue(&PKEY_AppUserModel_ID, &text_value(&id)).map_err(fail)?;
            store.Commit().map_err(fail)?;
            let file: IPersistFile = shell.cast().map_err(fail)?;
            file.Save(&HSTRING::from(link.as_os_str()), true).map_err(fail)
        })
    }

    /// Icons loaded from the accounts' `.ico` files, by path, with the file's time: (big, small).
    /// Kept for the life of the app, since the windows they are set on use them.
    static ICONS: Mutex<Vec<(PathBuf, SystemTime, isize, isize)>> = Mutex::new(Vec::new());

    fn icons(path: &Path) -> Option<(isize, isize)> {
        let time = std::fs::metadata(path).and_then(|m| m.modified()).ok()?;
        let mut cache = ICONS.lock().unwrap();
        if let Some(c) = cache.iter().find(|c| c.0 == path && c.1 == time) {
            return Some((c.2, c.3));
        }
        let load = |metric| unsafe {
            let size = GetSystemMetrics(metric);
            LoadImageW(None, &HSTRING::from(path.as_os_str()), IMAGE_ICON, size, size, LR_LOADFROMFILE).ok().map(|h: HANDLE| h.0 as isize)
        };
        let (big, small) = (load(SM_CXICON)?, load(SM_CXSMICON)?);
        cache.retain(|c| c.0 != path);
        cache.push((path.to_path_buf(), time, big, small));
        Some((big, small))
    }

    /// A message to a window of another process that gives up after a second if it hangs.
    fn send(hwnd: HWND, msg: u32, w: usize, l: isize) -> Option<usize> {
        let mut out = 0usize;
        let ok = unsafe { SendMessageTimeoutW(hwnd, msg, WPARAM(w), LPARAM(l), SMTO_ABORTIFHUNG, 1000, Some(&mut out)) };
        (ok.0 != 0).then_some(out)
    }

    /// The visible top-level windows of these processes, as the taskbar shows them.
    fn windows_of(pids: &[u32]) -> Vec<HWND> {
        struct Search<'a> {
            pids: &'a [u32],
            found: Vec<HWND>,
        }
        unsafe extern "system" fn each(hwnd: HWND, l: LPARAM) -> windows::core::BOOL {
            let search = &mut *(l.0 as *mut Search);
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if search.pids.contains(&pid)
                && IsWindowVisible(hwnd).as_bool()
                && GetWindow(hwnd, GW_OWNER).is_err()
                && GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 == 0
            {
                search.found.push(hwnd);
            }
            true.into()
        }
        let mut search = Search { pids, found: Vec::new() };
        unsafe {
            let _ = EnumWindows(Some(each), LPARAM(&mut search as *mut Search as isize));
        }
        search.found
    }

    /// Puts the account's name after the title of these processes' windows and, with an identity,
    /// gives them a taskbar button of their own with the account's name and icon.
    pub fn decorate(pids: &[u32], label: &str, identity: Option<&Identity>) {
        for hwnd in windows_of(pids) {
            let mut buf = [0u16; 512];
            let len = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
            if let Some(title) = titled(&String::from_utf16_lossy(&buf[..len]), label) {
                let title = wide(&title);
                send(hwnd, WM_SETTEXT, 0, title.as_ptr() as isize);
            }
            let Some(identity) = identity else { continue };
            if let Ok(store) = unsafe { SHGetPropertyStoreForWindow::<IPropertyStore>(hwnd) } {
                // The relaunch properties count only together, and before the ID moves the button.
                let icon = format!("{},0", identity.icon.display());
                set_text(&store, &PKEY_AppUserModel_RelaunchCommand, &identity.relaunch);
                set_text(&store, &PKEY_AppUserModel_RelaunchDisplayNameResource, &identity.name);
                set_text(&store, &PKEY_AppUserModel_RelaunchIconResource, &icon);
                set_text(&store, &PKEY_AppUserModel_ID, &identity.aumid);
            }
            if let Some((big, small)) = icons(&identity.icon) {
                for (kind, icon) in [(ICON_BIG, big), (ICON_SMALL, small)] {
                    if send(hwnd, WM_GETICON, kind as usize, 0) != Some(icon as usize) {
                        send(hwnd, WM_SETICON, kind as usize, icon);
                    }
                }
            }
        }
    }
}

#[cfg(not(windows))]
pub enum Folder {
    StartMenu,
    Desktop,
}
#[cfg(not(windows))]
pub fn known_folder(_: Folder) -> Option<PathBuf> {
    None
}
#[cfg(not(windows))]
pub fn package_path(_: &str) -> Option<PathBuf> {
    None
}
#[cfg(not(windows))]
pub fn create_shortcut(_: &std::path::Path, _: &std::path::Path, _: &str, _: &std::path::Path, _: &str, _: &str) -> Result<(), String> {
    Err("nur unter Windows".into())
}
#[cfg(not(windows))]
pub fn decorate(_: &[u32], _: &str, _: Option<&Identity>) {}

#[cfg(test)]
mod tests {
    use super::titled;

    #[test]
    fn title_gets_the_name_once() {
        assert_eq!(titled("Claude", "Mixin").as_deref(), Some("Claude (Mixin)"));
        assert_eq!(titled("Claude (Mixin)", "Mixin"), None);
        assert_eq!(titled("", "Mixin"), None);
    }
}
