// Panel of Claude Accounts: renders the view the app sends and forwards clicks.
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const COLORS = ['#D97757', '#5B8DEF', '#3FA66B', '#A66BD9', '#D9A23F', '#3FA6A6'];
const LABELS = { five_hour: '5 Std.', seven_day: 'Woche' };
const DAYS = ['So', 'Mo', 'Di', 'Mi', 'Do', 'Fr', 'Sa'];
const DAY = 86400000;
const $ = (id) => document.getElementById(id);
let view = null;

function span(ms) {
  const minutes = Math.max(1, Math.round(ms / 60000));
  if (minutes < 60) return `${minutes} min`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours} h ${minutes % 60} min`;
  return `${Math.floor(hours / 24)} T ${hours % 24} h`;
}

function clock(at, now) {
  const d = new Date(at);
  const hm = d.toLocaleTimeString('de-CH', { hour: '2-digit', minute: '2-digit' });
  if (d.toDateString() === new Date(now).toDateString()) return `heute ${hm}`;
  if (d.toDateString() === new Date(now + DAY).toDateString()) return `morgen ${hm}`;
  return `${DAYS[d.getDay()]} ${d.getDate()}.${d.getMonth() + 1}. ${hm}`;
}

function initials(name, email) {
  const source = name || email.split('@')[0].replace(/[._-]/g, ' ');
  const parts = source.split(/\s+/).filter(Boolean);
  if (parts.length >= 2) return (parts[0][0] + parts[parts.length - 1][0]).toUpperCase();
  return (parts[0] || '?').slice(0, 2).toUpperCase();
}

function color(email) {
  let h = 0;
  for (const c of email) h = (h * 31 + c.charCodeAt(0)) % 9973;
  return COLORS[h % COLORS.length];
}

// ---- account icons: Claude's logo with the account's initials, for its app and window ----

const ICON_SIZES = [256, 64, 48, 32, 24, 16];
let logo = null;
const drawn = new Map();

function logoImage() {
  logo ??= invoke('claude_logo').then((url) => url && new Promise((done) => {
    const img = new Image();
    img.onload = () => done(img);
    img.onerror = () => done(null);
    img.src = url;
  })).catch(() => null);
  return logo;
}

function drawIcon(img, size, text, fill) {
  const c = document.createElement('canvas');
  c.width = c.height = size;
  const g = c.getContext('2d');
  if (img) g.drawImage(img, 0, 0, size, size);
  else {
    g.fillStyle = '#D97757';
    g.beginPath();
    g.roundRect(0, 0, size, size, size * 0.22);
    g.fill();
  }
  // Badge in the lower right corner, with a white ring so it stands apart from the logo.
  const r = size * 0.3, ring = Math.max(1, size * 0.04), at = size - r - ring;
  g.fillStyle = '#fff';
  g.beginPath(); g.arc(at, at, r + ring, 0, 2 * Math.PI); g.fill();
  g.fillStyle = fill;
  g.beginPath(); g.arc(at, at, r, 0, 2 * Math.PI); g.fill();
  // Below 32 px letters are a blur: the colour tells the accounts apart there.
  if (size >= 32) {
    g.fillStyle = '#fff';
    g.font = `600 ${Math.round(r * (text.length > 1 ? 0.92 : 1.1))}px "Segoe UI Variable Display", "Segoe UI", sans-serif`;
    g.textAlign = 'center';
    g.textBaseline = 'middle';
    g.fillText(text, at, at + r * 0.05);
  }
  return c.toDataURL('image/png');
}

// Draws the account's icon unless the app keeps one drawn from the same initials and colour.
async function ensureIcon(a) {
  const img = await logoImage();
  const text = initials(a.name, a.email), fill = color(a.email);
  const key = `v1|${img ? 'logo' : 'plain'}|${text}|${fill}`;
  if (a.iconKey === key || drawn.get(a.id) === key) return;
  drawn.set(a.id, key);
  await document.fonts.ready;
  const pngs = ICON_SIZES.map((size) => drawIcon(img, size, text, fill));
  await invoke('save_icon', { id: a.id, key, pngs }).catch(() => drawn.delete(a.id));
}

async function setApp(a, on) {
  if (on) await ensureIcon(a);
  await invoke('set_app', { id: a.id, on });
}

// ---- context menu ----

let openMenu = null;

function closeMenu() {
  openMenu?.remove();
  openMenu = null;
}

function showMenu(e, items, text) {
  e.preventDefault();
  closeMenu();
  // A button pressed with the keyboard reports no pointer position: open next to it.
  let { clientX: x, clientY: y } = e;
  if (!x && !y) ({ left: x, bottom: y } = e.target.getBoundingClientRect());
  openMenu = el('div', { class: 'menu', role: 'menu' },
    text ? el('p', {}, text) : null,
    items.filter(Boolean).map(([label, act]) => el('button', { role: 'menuitem', onclick: () => { closeMenu(); act(); } }, label)));
  document.body.append(openMenu);
  const { width, height } = openMenu.getBoundingClientRect();
  openMenu.style.left = `${Math.max(4, Math.min(x, innerWidth - width - 4))}px`;
  openMenu.style.top = `${Math.max(4, y + height > innerHeight - 4 ? y - height : y)}px`;
  openMenu.querySelector('button')?.focus();
}

function powerIcon() {
  const NS = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(NS, 'svg');
  for (const [k, v] of [['viewBox', '0 0 16 16'], ['width', '14'], ['height', '14']]) svg.setAttribute(k, v);
  const path = document.createElementNS(NS, 'path');
  for (const [k, v] of [['d', 'M8 2v6M4.8 4.2a5 5 0 1 0 6.4 0'], ['fill', 'none'], ['stroke', 'currentColor'], ['stroke-width', '1.6'], ['stroke-linecap', 'round']]) path.setAttribute(k, v);
  svg.append(path);
  return svg;
}

function el(tag, props = {}, ...children) {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (k === 'class') node.className = v;
    else if (k === 'style') node.setAttribute('style', v);
    else if (k.startsWith('on')) node.addEventListener(k.slice(2), v);
    else if (v !== undefined && v !== false) node.setAttribute(k, v === true ? '' : v);
  }
  for (const c of children.flat()) if (c != null && c !== false) node.append(c);
  return node;
}

// Weekly budget up to the end of the current day of the window: one seventh per started day, so
// that spending at this pace lasts exactly until the reset. Null without a known window end.
function pace(w, now) {
  const end = w.resetsAt || w.resetsBy;
  if (w.kind !== 'seven_day' || w.isReset || !end) return null;
  const elapsed = now - (end - 7 * DAY);
  const day = Math.min(7, Math.max(1, Math.ceil(elapsed / DAY)));
  return { day, percent: Math.round((day / 7) * 100) };
}

function bar(w, now) {
  const has = w.percent !== null && w.percent !== undefined;
  const pct = has ? Math.round(Math.min(100, Math.max(0, w.percent))) : 0;
  const level = pct >= 90 ? 'bad' : pct >= 70 ? 'warn' : '';
  const target = has ? pace(w, now) : null;
  let reset = '';
  if (w.isReset) reset = 'zurückgesetzt';
  else if (w.resetsAt) reset = `Reset in ${span(w.resetsAt - now)} · ${clock(w.resetsAt, now)}`;
  // Without an exact reset time: the latest it can be, one window length after the window was first seen.
  else if (has && w.resetsBy) reset = `Reset spätestens ${clock(w.resetsBy, now)}`;
  const hint = target ? `Tag ${target.day} von 7: bis heute ${target.percent} % verbrauchen, dann reicht es bis zum Reset` : undefined;
  return el('div', { class: 'bar' },
    el('span', { class: 'label' }, LABELS[w.kind] || w.kind),
    el('div', { class: 'track', title: hint },
      el('div', { class: `fill ${level}`, style: `width:${pct}%` }),
      target ? el('div', { class: `pace${pct > target.percent ? ' over' : ''}`, style: `left:${target.percent}%` }) : null,
    ),
    el('span', { class: 'value' }, has ? `${pct} %` : '–'),
    reset || target ? el('span', { class: 'reset', title: hint }, [reset, target ? `Soll heute ${target.percent} %` : ''].filter(Boolean).join(' · ')) : null,
  );
}

// Ends the account's Claude Desktop; asks first while a Code session runs there.
function closeDesktop(e, a) {
  const go = () => run(invoke('close_desktop', { id: a.id }));
  if (!a.codeRunning) return go();
  showMenu(e, [['Trotzdem schliessen', go], ['Abbrechen', () => {}]], 'Dort läuft noch Claude Code. Beim Schliessen wird die Sitzung beendet.');
}

function card(a, busy) {
  const title = a.name || a.email.split('@')[0];
  const action = a.isCurrent
    ? el('span', { class: 'badge' }, 'Aktiv')
    : a.inWindow
      ? el('span', { class: 'badge outline', title: 'Läuft in einem eigenen Claude-Desktop-Fenster' }, 'Eigenes Fenster')
      : a.hasProfile
      ? el('button', { class: 'primary', disabled: busy, onclick: () => run(invoke('switch_account', { id: a.id })) }, 'Wechseln')
      : el('span', {});
  const age = a.measuredAt
    ? (view.now - a.measuredAt < 120000 ? 'Stand: gerade eben' : `Stand: vor ${span(view.now - a.measuredAt)}`)
    : 'Noch keine Limits – erscheinen, sobald Claude Desktop mit diesem Account läuft.';
  let term = null;
  if (a.terminal) {
    const same = a.terminal.toLowerCase() === a.email.toLowerCase();
    term = el('span', { class: same ? 'ok' : 'mismatch', title: same ? 'Im Terminal angemeldet' : `Im Terminal ist ${a.terminal} angemeldet` }, same ? '✓' : '!');
  }
  // A click anywhere on the card but its buttons shows the account's Claude Desktop: the main one,
  // its own window, or a new window from the saved login.
  const showable = !busy && (a.isCurrent || a.inWindow || a.hasProfile);
  const show = (e) => {
    if (e.target.closest('button') || (e.type === 'keydown' && e.key !== 'Enter' && e.key !== ' ')) return;
    e.preventDefault();
    run(invoke('open_desktop', { id: a.id }));
  };
  const appName = `Claude (${a.label})`;
  const menuItems = (e) => [
    !a.isCurrent && !a.inWindow && a.hasProfile && !busy ? ['Wechseln', () => run(invoke('switch_account', { id: a.id }))] : null,
    !a.isCurrent && (a.hasProfile || a.inWindow) && !busy ? ['Neu anmelden', () => run(invoke('relogin', { id: a.id }))] : null,
    showable ? [a.isCurrent ? 'Claude Desktop zeigen' : a.inWindow ? 'Fenster zeigen' : 'In eigenem Fenster öffnen', () => run(invoke('open_desktop', { id: a.id }))] : null,
    a.running && !busy ? ['Schliessen', () => closeDesktop(e, a)] : null,
    ['Terminal öffnen', () => run(invoke('open_terminal', { id: a.id }))],
    a.app ? [`App «${appName}» entfernen`, () => run(setApp(a, false))] : [`Als App «${appName}» einrichten`, () => run(setApp(a, true))],
  ];
  return el('article', {
    oncontextmenu: (e) => showMenu(e, menuItems(e)),
    class: `card${a.isCurrent ? ' current' : ''}${showable ? ' showable' : ''}`,
    title: showable ? (a.isCurrent ? 'Claude Desktop nach vorne holen' : a.inWindow ? 'Das Claude-Desktop-Fenster dieses Accounts nach vorne holen' : 'Claude Desktop mit diesem Account in einem eigenen Fenster öffnen') : undefined,
    role: showable ? 'button' : undefined,
    tabindex: showable ? '0' : undefined,
    onclick: showable ? show : undefined,
    onkeydown: showable ? show : undefined,
  },
    el('div', { class: 'top' },
      el('div', { class: 'avatar', style: `background:${color(a.email)}` }, initials(a.name, a.email)),
      el('div', { class: 'who' }, el('b', {}, title), el('span', {}, a.email)),
      action,
      // The place stays when nothing runs, so the card does not move.
      a.running
        ? el('button', {
          class: 'icon power',
          disabled: busy,
          title: 'Claude Desktop dieses Accounts schliessen (läuft sonst im Hintergrund weiter)',
          'aria-label': `Claude Desktop von ${title} schliessen`,
          onclick: (e) => closeDesktop(e, a),
        }, powerIcon())
        : el('span', {}),
    ),
    el('div', { class: 'bars' }, a.windows.map((w) => bar(w, view.now))),
    el('div', { class: 'foot' },
      el('span', { class: 'age' }, age),
      !a.isCurrent && (a.hasProfile || a.inWindow) ? el('button', {
        disabled: busy,
        title: a.inWindow ? 'Das Claude-Desktop-Fenster dieses Accounts nach vorne holen' : 'Claude Desktop mit diesem Account in einem eigenen Fenster öffnen, neben dem Haupt-Desktop',
        onclick: () => run(invoke('open_desktop', { id: a.id })),
      }, a.inWindow ? 'Zeigen' : 'Fenster') : null,
      el('button', {
        title: a.terminal ? 'Claude Code mit diesem Account in einem Terminal öffnen' : 'Claude Code mit diesem Account in einem Terminal öffnen – beim ersten Mal mit /login anmelden',
        onclick: () => run(invoke('open_terminal', { id: a.id })),
      }, term, 'Terminal'),
      a.isCurrent || a.hasProfile || a.inWindow ? el('button', {
        title: a.app
          ? `«${appName}» ist im Startmenü und auf dem Desktop. Rechtsklick auf den Account: entfernen`
          : `Als eigene App einrichten: «${appName}» im Startmenü und auf dem Desktop, öffnet diesen Account im eigenen Fenster`,
        onclick: () => run(setApp(a, true)),
      }, a.app ? el('span', { class: 'ok' }, '✓') : null, 'App') : null,
    ),
  );
}

function render() {
  if (!view) return;
  const busy = !!view.busy;
  const notice = $('notice');
  notice.hidden = !(view.busy || view.error);
  notice.replaceChildren(
    el('span', {}, view.busy || (view.error ? `Fehlgeschlagen: ${view.error}` : '')),
    view.waiting ? el('button', { title: 'Nicht mehr warten: der Account geht unverändert zurück', onclick: () => run(invoke('cancel_relogin')) }, 'Abbrechen') : null,
  );
  notice.className = `notice${view.error && !view.busy ? ' error' : ''}`;
  const list = $('list');
  list.replaceChildren();
  if (!view.found) list.append(el('p', { class: 'empty' }, 'Claude Desktop nicht gefunden.'));
  else if (view.accounts.length === 0) list.append(el('p', { class: 'empty' }, 'In Claude Desktop ist niemand angemeldet. Melde dich an, dann erscheint der Account hier.'));
  else for (const a of view.accounts) list.append(card(a, busy));
  for (const a of view.accounts) ensureIcon(a);
  $('add').disabled = busy || !view.found;
  requestAnimationFrame(() => invoke('fit_panel', { height: document.querySelector('.panel').getBoundingClientRect().height }));
}

async function run(promise) {
  try {
    await promise;
  } catch (e) {
    view = { ...view, error: String(e) };
    render();
  }
}

async function load() {
  view = await invoke('get_view');
  render();
}

$('close').addEventListener('click', () => invoke('hide_panel'));
$('add').addEventListener('click', () => run(invoke('add_account')));
document.addEventListener('keydown', (e) => {
  if (e.key !== 'Escape') return;
  if (openMenu) closeMenu();
  else invoke('hide_panel');
});
document.addEventListener('pointerdown', (e) => { if (openMenu && !openMenu.contains(e.target)) closeMenu(); });
window.addEventListener('blur', closeMenu);
listen('view', (e) => { view = e.payload; render(); });
listen('shown', load);
setInterval(() => { if (view) { view = { ...view, now: Date.now() }; render(); } }, 60000);
load();