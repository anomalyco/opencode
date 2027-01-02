// Single strict-CSP boot module for OpenCode Web (Rune):
// 1. Trailing-slash mount normalization & immediate URL credential stripping (before any storage/UI/locale work).
// 2. Guarded storage access (works in-memory when localStorage/sessionStorage are disabled).
// 3. Single validated server target shared with Rust (`app.start(server, token)`).
// 4. Explicit candidate vs verified credential state machine (zero cookies; preserves working saved tokens).
// 5. Frame-0 `oc-2` theme/skeleton sync, Tier-0 prefetches (`window.opencodeStarted`), streaming Wasm + warming,
//    quiet SW registration + one-shot `LinkError` self-heal, and `runepanic` recovery.

/* bounded-response-reader */
const readBoundedBody = typeof boundedBody === 'function' ? boundedBody : async function (response, url, maxBytes) {
  if (response.type === 'opaqueredirect') {
    return { status: 302, headers: [], body: new Uint8Array(0), type: 'opaqueredirect', redirected: true, exceeded: false, limit: 0, length: null };
  }
  const path = new URL(url, location.href).pathname;
  const message = /\/api\/session\/[^/]+\/message(?:\/|$)/.test(path);
  const single = message && (/[?&]limit=1(?:&|$)/.test(url) || /\/api\/session\/[^/]+\/message\/[^/?]+$/.test(path));
  const explicit = typeof maxBytes === 'number' && Number.isFinite(maxBytes) && maxBytes >= 0 ? Math.floor(maxBytes) : null;
  const defaultLimit = single ? 64 << 20 : message ? 32 << 20 : 64 << 20;
  const limit = response.status >= 300 ? 65536 : explicit !== null ? explicit : defaultLimit;
  const rawLength = response.headers.get('content-length');
  const parsedLength = rawLength !== null && rawLength.trim() !== '' ? Number(rawLength) : NaN;
  const length = Number.isFinite(parsedLength) && parsedLength >= 0 ? parsedLength : null;
  const declaredOver = response.status < 300 && length !== null && length > limit;
  const budget = response.status >= 300 ? limit : declaredOver ? (message ? 8192 : 0) : limit + 1;
  const chunks = [];
  let size = 0;
  let truncated = declaredOver;
  if (response.body) {
    const reader = response.body.getReader();
    try {
      while (size < budget) {
        const { done, value } = await reader.read();
        if (done) break;
        const n = Math.min(budget - size, value.length);
        chunks.push(n === value.length ? value : value.slice(0, n));
        size += n;
      }
      if (size === budget) {
        if (response.status < 300 && !declaredOver && size > limit) truncated = true;
        await reader.cancel();
      }
    } finally { reader.releaseLock(); }
  }
  const exceeded = response.status < 300 && (declaredOver || truncated || size > limit);
  const body = new Uint8Array(size);
  let pos = 0;
  for (const chunk of chunks) { body.set(chunk, pos); pos += chunk.length; }
  return { status: response.status, headers: [...response.headers], body, type: response.type ?? 'default', redirected: !!response.redirected, exceeded, limit, length };
};

// Normalize bare mount paths (`/rune` -> `/rune/`) and legacy slashless SPA routes
// (`/settings` -> `/?settings=`, `/server/local/session/ses_...` -> `/?session=ses_...`)
// before kicking off any fetches.
const mountPath = new URL('.', import.meta.url).pathname;
const needsSlash = !/\/$|\.html$/.test(location.pathname);
if (needsSlash) {
  if (location.pathname !== mountPath && location.pathname.startsWith(mountPath)) {
    const relPath = location.pathname.slice(mountPath.length).replace(/^\/+|\/+$/g, '');
    const nextParams = new URLSearchParams(location.search);
    const sessionMatch = relPath.match(/(?:^|\/)session\/(ses_[A-Za-z0-9_-]+)(?:\/|$)/);
    if (sessionMatch && !nextParams.has('session')) {
      nextParams.set('session', sessionMatch[1]);
    } else if ((relPath === 'settings' || relPath.startsWith('settings/')) && !nextParams.has('settings')) {
      nextParams.set('settings', '');
    }
    const qs = nextParams.toString();
    location.replace(`${mountPath}${qs ? `?${qs}` : ''}${location.hash}`);
  } else {
    location.replace(`${location.pathname}/${location.search}${location.hash}`);
  }
}

const PAGE = JSON.parse(document.querySelector('#page')?.textContent ?? '{}');
const isPlayground = PAGE.playground === true;
let messages = PAGE.en ?? {};
const say = (key, vars = {}) => (messages[key] ?? PAGE.en?.[key] ?? key).replace(/\{\{(\w+)\}\}/g, (_, n) => vars[n] ?? '');
const statusEl = document.querySelector('#status');
const skeletonEl = document.querySelector('#shell-skeleton');
const params = new URLSearchParams(location.search);
// Validates WebAssembly + reference-types (`externref`) + fixed-width SIMD (`v128.const`)
// + extended-const (`i32.add` in global init): Chrome/Edge 114+, Firefox 112+, Safari/iOS 17.4+.
const hasWasm = typeof WebAssembly === 'object'
  && typeof WebAssembly.validate === 'function'
  && WebAssembly.validate(new Uint8Array([0,97,115,109,1,0,0,0,1,5,1,96,1,111,0,3,2,1,0,6,9,1,127,0,65,1,65,2,106,11,10,23,1,21,0,253,12,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,26,11]));
// Capture the controller at boot start so mismatch recovery can detect a replacement worker
// that another tab began activating while this page was loading.
const bootController = !needsSlash && navigator.serviceWorker ? (navigator.serviceWorker.controller ?? null) : null;

function decodeAuthToken(raw) {
  if (raw === null) return null;
  try {
    const norm = raw.trim().replace(/ /g, '+').replace(/-/g, '+').replace(/_/g, '/');
    const pad = norm.padEnd(norm.length + (4 - norm.length % 4) % 4, '=');
    const decoded = new TextDecoder('utf-8', { fatal: true }).decode(Uint8Array.from(atob(pad), c => c.charCodeAt(0)));
    const colon = decoded.indexOf(':');
    return colon >= 0 ? decoded.slice(colon + 1) : raw;
  } catch { return raw; }
}

// Strip URL credentials FIRST — before any storage access, theme sync, or locale fetches —
// including in playground mode (where extracted credentials are discarded).
function extractUrlAuth() {
  const rawHash = location.hash;
  const body = rawHash.startsWith('#') ? rawHash.slice(1) : '';
  const hashParams = new URLSearchParams(body);
  const pairCode = hashParams.get('pair')?.trim() || null;
  const hashToken = hashParams.get('token')?.trim() || null;
  const hashStripped = hashParams.has('pair') || hashParams.has('token');
  const cleanHash = hashStripped
    ? (() => {
        const kept = body.split('&').filter(part => {
          if (!part) return false;
          const rawKey = part.includes('=') ? part.slice(0, part.indexOf('=')) : part;
          let k = rawKey;
          try { k = decodeURIComponent(rawKey.replace(/\+/g, ' ')); } catch {}
          return k !== 'pair' && k !== 'token';
        });
        return kept.length ? `#${kept.join('&')}` : '';
      })()
    : rawHash;
  const queryPassword = params.get('password')?.trim() || null;
  const queryAuthToken = decodeAuthToken(params.get('auth_token'))?.trim() || null;
  const queryStripped = params.has('password') || params.has('auth_token');
  if (queryStripped) { params.delete('password'); params.delete('auth_token'); }
  if (hashStripped || queryStripped) {
    const qs = params.toString();
    try { history.replaceState(null, '', `${location.pathname}${qs ? `?${qs}` : ''}${cleanHash}`); } catch {}
  }
  return isPlayground
    ? { pairCode: null, directToken: null }
    : { pairCode, directToken: hashToken ?? queryAuthToken ?? queryPassword };
}
const initialUrlAuth = needsSlash ? { pairCode: null, directToken: null } : extractUrlAuth();

const SIGNIN_KEY = 'opencode-rune.signin';
const SESSION_TOKEN_KEY = 'opencode-rune.session-token';
const WASM_MISMATCH_KEY = 'opencode-rune.wasm-mismatch-reload';
const PROXY_REAUTH_KEY = 'opencode-rune.proxy-reauth-at';
const PROXY_REAUTH_COOLDOWN_MS = 15000;
const PROXY_REAUTH_WINDOW_MS = 60000;
const PROXY_REAUTH_MAX_ATTEMPTS = 2;
const PROXY_REAUTH_STARTUP_MS = 30000;
const PROXY_REAUTH_SW_ACK_MS = 100;
const WARM_CRASH_KEY = 'opencode-rune.warm-pending';
const LEGACY_SW_CACHE_RE = /^rune-v2-[0-9a-f]{12}$/;
const REDEEM_TIMEOUT_MS = 10000;
const REDEEM_MAX_BYTES = 65536;
const VALID_PAIR_CODE = /^[A-Za-z0-9_-]+$/;
const THEME_COLORS = { light: '#fafafa', dark: '#080808' };
const THEME_KEYS = new Set([
  'opencode.global.dat:rune.settings',
  'opencode.global.dat:theme',
  'opencode.global.dat:settings.v3',
  'opencode-color-scheme',
]);

// Guarded storage access: never throws when browser storage is disabled (e.g. strict privacy /
// sandboxed iframes); falls back cleanly to in-memory startup.
function safeStorage(kind) {
  try { return window[kind] ?? null; } catch { return null; }
}
function safeGetItem(kind, key) {
  try { return safeStorage(kind)?.getItem(key) ?? null; } catch { return null; }
}
function safeSetItem(kind, key, value) {
  try { const s = safeStorage(kind); if (!s) return false; s.setItem(key, value); return true; } catch { return false; }
}
function safeRemoveItem(kind, key) {
  try { safeStorage(kind)?.removeItem(key); } catch {}
}
const readJson = (kind, key, fallback) => {
  try {
    const raw = safeGetItem(kind, key);
    return raw ? (JSON.parse(raw) ?? fallback) : fallback;
  } catch { return fallback; }
};
const writeJson = (kind, key, value) => {
  if (value && Object.keys(value).length) safeSetItem(kind, key, JSON.stringify(value));
  else safeRemoveItem(kind, key);
};

const parseUrl = (input, base) => { try { return base === undefined ? new URL(input) : new URL(input, base); } catch { return null; } };
const normalizeBase = at => (at ?? '').trim().replace(/\/+$/, '');
const normalizeServerBase = raw => {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  if (!trimmed || /\s/.test(trimmed)) return null;
  const parsed = parseUrl(trimmed);
  if (!parsed || (parsed.protocol !== 'http:' && parsed.protocol !== 'https:')) return null;
  if (parsed.username || parsed.password || parsed.search || parsed.hash) return null;
  return `${parsed.origin}${parsed.pathname.replace(/\/+$/, '')}`;
};
const serverKey = at => normalizeServerBase(at) ?? normalizeBase(at);
const isRootKey = key => { const u = parseUrl(key); return !!u && (u.pathname === '' || u.pathname === '/'); };
const loopback = host => ['localhost', '127.0.0.1', '[::1]'].includes(host);
const isBlockedHttp = base => location.protocol === 'https:' && /^http:\/\//i.test(base) && !loopback(parseUrl(base)?.hostname ?? '');
const authOf = pw => pw?.trim() ? `Basic ${btoa(String.fromCharCode(...new TextEncoder().encode(`opencode:${pw.trim()}`)))}` : '';

// Single server target resolution shared by boot and Rust: reject malformed or conflicting
// explicit `?server=` values instead of silently falling back to the mount base.
function resolvePageServer() {
  if (isPlayground) return { kind: 'playground', url: null, explicit: false };
  const rawServers = params.getAll('server');
  if (rawServers.length > 0) {
    let resolved = null;
    for (const raw of rawServers) {
      const normalized = normalizeServerBase(raw);
      if (!normalized || (resolved !== null && resolved !== normalized)) {
        return { kind: 'invalid', url: null, explicit: true };
      }
      resolved = normalized;
    }
    return { kind: 'ok', url: resolved, explicit: true };
  }
  const mountBase = new URL('./', location.href).href.replace(/\/+$/, '');
  return { kind: 'ok', url: mountBase, explicit: false };
}

// ── Explicit Frame-0 & live `oc-2` theme state machine ───────────────────────────────────────
function normalizeScheme(v) {
  if (typeof v !== 'string') return null;
  const s = v.trim().toLowerCase();
  return s === 'light' || s === 'dark' || s === 'system' ? s : null;
}
function readStoredScheme() {
  for (const key of THEME_KEYS) {
    try {
      const raw = safeGetItem('localStorage', key);
      if (raw === null) continue;
      const direct = normalizeScheme(raw);
      if (direct) return direct;
      const parsed = JSON.parse(raw);
      if (typeof parsed === 'string') { const s = normalizeScheme(parsed); if (s) return s; continue; }
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) continue;
      const s = normalizeScheme(parsed.appearance) ?? normalizeScheme(parsed.colorScheme)
        ?? normalizeScheme(parsed.scheme) ?? normalizeScheme(parsed.mode)
        ?? normalizeScheme(parsed.appearance?.colorScheme) ?? normalizeScheme(parsed.appearance?.scheme);
      if (s) return s;
    } catch {}
  }
  return null;
}
function stepTheme(state, event) {
  const resolve = (mode, dark) => (mode === 'system' ? (dark ? 'dark' : 'light') : mode);
  if (event.type === 'init') {
    const mode = event.query ?? event.stored ?? 'system';
    return { state: { mode, effective: resolve(mode, event.systemDark), lastStored: event.stored }, writeAttr: true, writeMeta: true };
  }
  if (event.type === 'storage') {
    if (event.stored === state.lastStored) return { state, writeAttr: false, writeMeta: false };
    const mode = event.query ?? event.stored ?? 'system';
    const effective = resolve(mode, event.systemDark);
    const changed = mode !== state.mode || effective !== state.effective;
    return { state: { mode, effective, lastStored: event.stored }, writeAttr: changed, writeMeta: changed };
  }
  if (event.type === 'media') {
    if (state.mode !== 'system') return { state, writeAttr: false, writeMeta: false };
    return { state: { ...state, effective: event.systemDark ? 'dark' : 'light' }, writeAttr: true, writeMeta: true };
  }
  if (event.type === 'attr') {
    const explicit = event.value === 'light' || event.value === 'dark' ? event.value : null;
    if (explicit) {
      return { state: { ...state, mode: explicit, effective: explicit }, writeAttr: false, writeMeta: true };
    }
    return { state: { ...state, mode: 'system', effective: event.systemDark ? 'dark' : 'light' }, writeAttr: true, writeMeta: true };
  }
  return { state, writeAttr: false, writeMeta: false };
}
function applyInitialAppearance() {
  const root = document.documentElement;
  const qTheme = params.get('theme');
  const queryTheme = qTheme === 'light' || qTheme === 'dark' ? qTheme : null;
  const sidebarClosed = params.get('sidebar-closed');
  const forcedClosed = sidebarClosed !== null && sidebarClosed !== '0' && sidebarClosed !== 'false';
  const queryLayout = params.get('tab-layout');
  let sidebarOpen = false;
  let sidebarWidth = null;
  let mobileTitlebar = 'top';
  let storedScheme = null;

  if (isPlayground) {
    sidebarOpen = !forcedClosed && (queryLayout === 'vertical' || queryLayout === 'inbox');
  } else {
    const runeSettings = readJson('localStorage', 'opencode.global.dat:rune.settings', null);
    const settingsV3 = readJson('localStorage', 'opencode.global.dat:settings.v3', null);
    const layout = readJson('localStorage', 'opencode.global.dat:layout', null);
    storedScheme = readStoredScheme();
    const navObj = settingsV3?.navigation ?? runeSettings?.newNavigation;
    const tabLayout = queryLayout ?? settingsV3?.appearance?.tabLayout ?? runeSettings?.tabLayout;
    const hasSidebar = navObj?.enabled === true
      ? !(navObj?.mode === 'tabs' && navObj?.tabPosition === 'top')
      : (tabLayout === 'vertical' || tabLayout === 'inbox');
    const storedOpen = typeof layout?.sidebar?.opened === 'boolean' ? layout.sidebar.opened
      : typeof settingsV3?.appearance?.sidebarOpen === 'boolean' ? settingsV3.appearance.sidebarOpen
      : typeof runeSettings?.sidebar_open === 'boolean' ? runeSettings.sidebar_open : true;
    sidebarOpen = hasSidebar && !forcedClosed && storedOpen;
    if (typeof layout?.tabsSidebarWidth === 'number' && Number.isFinite(layout.tabsSidebarWidth) && layout.tabsSidebarWidth >= 136 && layout.tabsSidebarWidth <= 640) {
      sidebarWidth = Math.round(layout.tabsSidebarWidth);
    }
    if ((settingsV3?.general?.mobileTitlebarPosition ?? runeSettings?.mobileTitlebarPosition) === 'bottom') {
      mobileTitlebar = 'bottom';
    }
  }

  let themeState = { mode: 'system', effective: 'light', lastStored: null };
  const darkMedia = typeof matchMedia === 'function' ? matchMedia('(prefers-color-scheme: dark)') : null;
  const dispatchTheme = event => {
    const { state, writeAttr, writeMeta } = stepTheme(themeState, event);
    themeState = state;
    if (writeAttr && root.dataset.scheme !== state.effective) root.dataset.scheme = state.effective;
    if (writeMeta) {
      const color = THEME_COLORS[state.effective] ?? THEME_COLORS.light;
      for (const meta of document.querySelectorAll('meta[name="theme-color"]')) {
        let c = color;
        if (state.mode === 'system') {
          const m = meta.getAttribute('media') ?? '';
          if (m.includes('dark')) c = THEME_COLORS.dark;
          else if (m.includes('light')) c = THEME_COLORS.light;
        }
        if (meta.getAttribute('content') !== c) meta.setAttribute('content', c);
      }
    }
  };
  dispatchTheme({ type: 'init', query: queryTheme, stored: storedScheme, systemDark: !!darkMedia?.matches });
  darkMedia?.addEventListener?.('change', () => dispatchTheme({ type: 'media', systemDark: darkMedia.matches }));
  if (typeof MutationObserver === 'function') {
    new MutationObserver(() => dispatchTheme({ type: 'attr', value: root.dataset.scheme ?? '', systemDark: !!darkMedia?.matches }))
      .observe(root, { attributes: true, attributeFilter: ['data-scheme'] });
  }
  const ls = isPlayground ? null : safeStorage('localStorage');
  if (ls) {
    const onThemeStorage = () => dispatchTheme({ type: 'storage', query: queryTheme, stored: readStoredScheme(), systemDark: !!darkMedia?.matches });
    window.addEventListener('storage', ev => { if (ev.key === null || THEME_KEYS.has(ev.key)) onThemeStorage(); });
    try {
      const proto = Storage.prototype;
      for (const fn of ['setItem', 'removeItem', 'clear']) {
        const orig = proto[fn];
        if (typeof orig !== 'function') continue;
        proto[fn] = function () {
          const r = orig.apply(this, arguments);
          if (this === ls && (fn === 'clear' || (typeof arguments[0] === 'string' && THEME_KEYS.has(arguments[0])))) {
            try { onThemeStorage(); } catch {}
          }
          return r;
        };
      }
    } catch {}
  }
  root.dataset.sidebar = sidebarOpen ? 'open' : 'closed';
  if (sidebarOpen && sidebarWidth !== null) root.style.setProperty('--sk-side-w', `${sidebarWidth}px`);
  root.dataset.mobileTitlebar = mobileTitlebar;
  // iOS Home Screen apps can report navigator.standalone === true while display-mode is false.
  if (typeof navigator !== 'undefined' && navigator.standalone === true) root.dataset.standalone = 'true';
  // Use `resizes-content` on Android to avoid Chromium/Brave's `visualViewport.height`
  // bottom-toolbar gap while keeping iOS Safari 27.3+ and desktop on `resizes-visual`.
  if (typeof document !== 'undefined' && typeof navigator !== 'undefined'
    && (navigator.userAgentData?.platform === 'Android' || /\bAndroid\b/i.test(navigator.userAgent ?? ''))) {
    const viewport = document.querySelector('meta[name="viewport"]');
    if (viewport) {
      const raw = viewport.getAttribute('content');
      const content = raw ?? '';
      const trimmed = content.trim().replace(/[,\s]+$/, '');
      const next = /\binteractive-widget\s*=/i.test(content)
        ? content.replace(/\binteractive-widget\s*=\s*resizes-visual\b/i, 'interactive-widget=resizes-content')
        : (trimmed ? `${trimmed},interactive-widget=resizes-content` : 'interactive-widget=resizes-content');
      if (next !== raw) viewport.setAttribute('content', next);
    }
  }
}
if (!needsSlash) applyInitialAppearance();

// ── Explicit `#status` + `#shell-skeleton` state machine ─────────────────────────────────────
let statusState = { kind: 'idle' };
function setStatus(next) {
  statusState = next;
  if (next.kind === 'done') { skeletonEl?.remove(); statusEl?.remove(); return; }
  if (skeletonEl) skeletonEl.hidden = next.kind !== 'loading';
  if (!statusEl) return;
  statusEl.dataset.kind = next.kind;
  if (next.kind === 'idle') { statusEl.textContent = ''; return; }
  if (next.kind === 'loading') { statusEl.textContent = localeState.kind === 'loading' ? '' : say('rune.web.loading'); return; }
  statusEl.textContent = next.key ? (localeState.kind === 'loading' ? '' : say(next.key)) : (next.text ?? '');
}

// ── iOS keyboard viewport realignment ────────────────────────────────────────────────────────
// iOS keeps the layout viewport at full height for its keyboard and pans the visual
// viewport up to reveal the focused field. Flicking the keyboard down dismisses it
// while the field keeps focus, and WebKit often leaves that pan in place
// (bugs.webkit.org/254861): everything docked at the bottom of the exact-fit page
// (the skeleton composer, and the Rune canvas the app presents) then sits a
// keyboard-height above the bottom edge, with its touch bar unreachable, and
// nothing scrolls it back — the document is overflow-hidden with
// overscroll-behavior:none. So when the keyboard has just closed and the two
// viewports disagree, ask for the scroll position back: iOS treats the scrollTo
// as a scroll and snaps the visual viewport to the layout viewport. This is the
// Rune Web port of the former SolidJS app's `KeyboardInsets`
// (`packages/app/src/runtime/platform/keyboard.ts`), whose safe-area zeroing the
// Rust shell already reproduces via `keyboard_resizes_viewport`; the pan realign
// and the shell cap below were the pieces that never carried over.
// Browsers that honor interactive-widget=resizes-content (Chrome on Android,
// Safari 27.3+) shrink the layout viewport instead, and a JS-owned exact-fit
// shell (here `#shell-skeleton`, `position:fixed; inset:0` — the analog of the
// old standalone `height:100vh` `#root`, deliberately not swapped to dvh: WebKit
// excludes the safe-area insets from dvh in installed apps) would extend behind
// the keyboard, so while the keyboard is open the skeleton is capped at the
// visible area there. The Rune canvas needs no cap: Rune/winit sizes it on
// window resize, and on resizes-visual browsers (this page's meta)
// height + offsetTop already reaches the shell bottom, so the cap never engages.
const KEYBOARD_MIN_PX = 100;
const KEYBOARD_SETTLE_MS = 350;
let keyboardViewportState = { kind: 'closed', baseline: document.documentElement.clientHeight };
let keyboardRealignFrame = 0;
const keyboardTimers = new Set();
function keyboardEditing() {
  const active = document.activeElement;
  return (
    active instanceof HTMLElement &&
    (active.isContentEditable || active.matches('input:not([readonly]), textarea:not([readonly])'))
  );
}
function keyboardDisplaced(viewport) {
  return window.scrollY > 1 || viewport.offsetTop > 1 || viewport.pageTop - window.scrollY > 1;
}
function realignKeyboardViewport() {
  keyboardRealignFrame = 0;
  const viewport = window.visualViewport;
  if (!viewport || viewport.scale > 1.01) return;
  // Only act once the visual viewport is back near the full height: the resize
  // can fire mid-animation, and while the keyboard is opening the height is
  // still travelling. The settled check is also what makes the flick-dismiss
  // case (focus retained, keyboard gone) reachable.
  if (keyboardViewportState.baseline - viewport.height * viewport.scale > KEYBOARD_MIN_PX) return;
  if (!keyboardDisplaced(viewport)) return;
  if (window.scrollY > 1 || document.documentElement.scrollTop > 1) window.scrollTo(0, 0);
  else window.scrollTo(window.scrollX || 0, window.scrollY || 0);
}
function scheduleKeyboardRealign() {
  if (!keyboardRealignFrame) keyboardRealignFrame = requestAnimationFrame(realignKeyboardViewport);
}
function settleKeyboardViewport() {
  // The resize can fire before the reported height catches up, so the first
  // correction waits a frame and the second outlasts the dismiss animation.
  scheduleKeyboardRealign();
  const timer = setTimeout(() => {
    keyboardTimers.delete(timer);
    realignKeyboardViewport();
  }, KEYBOARD_SETTLE_MS);
  keyboardTimers.add(timer);
}
function stepKeyboardViewport(state, event) {
  // `visible` is the scaled visual-viewport height; the open/closed call is
  // made against the no-keyboard baseline because a resizes-content browser
  // shrinks clientHeight itself while the keyboard is up. iOS retains the
  // home-indicator inset above its keyboard (hence the 100px floor), and pinch
  // zoom (scale > 1.01) never counts as a keyboard.
  const visible = event.height * event.scale;
  const isOpen = event.editing && state.baseline - visible > KEYBOARD_MIN_PX;
  const baseline = !isOpen && event.scale <= 1.01 ? event.clientHeight : state.baseline;
  const effects = [];
  if (event.type === 'scroll') {
    if (!isOpen) effects.push('realign');
    return { state: { kind: isOpen ? 'open' : state.kind, baseline }, effects };
  }
  if (isOpen) effects.push('zero-inset', { type: 'cap-shell', visibleBottom: event.offsetTop + visible });
  if (!isOpen) effects.push('restore-inset', 'release-shell');
  if (state.kind === 'open' && !isOpen) effects.push('settle');
  return { state: { kind: isOpen ? 'open' : 'closed', baseline }, effects };
}
function dispatchKeyboardViewport(event) {
  const { state, effects } = stepKeyboardViewport(keyboardViewportState, event);
  keyboardViewportState = state;
  for (const effect of effects) {
    if (effect === 'zero-inset') document.documentElement.style.setProperty('--safe-area-inset-bottom', '0px');
    else if (effect === 'restore-inset') document.documentElement.style.removeProperty('--safe-area-inset-bottom');
    else if (effect === 'realign') scheduleKeyboardRealign();
    else if (effect === 'settle') settleKeyboardViewport();
    else if (effect.type === 'cap-shell') {
      if (!skeletonEl) continue;
      if (skeletonEl.style.height || skeletonEl.getBoundingClientRect().height > effect.visibleBottom + KEYBOARD_MIN_PX) {
        skeletonEl.style.height = `${Math.round(effect.visibleBottom)}px`;
      }
    } else if (effect === 'release-shell' && skeletonEl?.style.height) skeletonEl.style.height = '';
  }
}
function watchKeyboardViewport() {
  const viewport = window.visualViewport;
  if (!viewport) return;
  const reading = type => {
    // iOS retains the home-indicator inset above its keyboard. Ignore pinch
    // zoom and small viewport changes from browser chrome, not just focus.
    const root = document.documentElement;
    dispatchKeyboardViewport({
      type,
      editing: keyboardEditing(),
      height: viewport.height,
      scale: viewport.scale,
      offsetTop: viewport.offsetTop,
      clientHeight: root.clientHeight,
    });
  };
  const sync = () => reading('sync');
  const scroll = () => reading('scroll');
  sync();
  viewport.addEventListener('resize', sync);
  viewport.addEventListener('scroll', scroll);
  window.addEventListener('resize', sync);
  document.addEventListener('focusin', sync);
  document.addEventListener('focusout', sync);
  // Page-lifetime listeners: boot.js never unmounts, so there is no cleanup
  // counterpart (the old component unmounted with its route tree).
}
if (!needsSlash) watchKeyboardViewport();

// ── Explicit locale catalog state machine (`idle | loading | fallback | loaded`) ─────────────
function detectLocale() {
  const tags = PAGE.locales ?? [];
  const known = id => typeof id === 'string' && (id === 'en' || tags.some(([k]) => k === id));
  const arg = params.get('language');
  if (known(arg)) return arg;
  if (!isPlayground) {
    const saved = readJson('localStorage', 'opencode.global.dat:language', null)?.locale;
    if (known(saved)) return saved;
  }
  for (const wanted of navigator.languages ?? [navigator.language]) {
    const w = String(wanted ?? '').toLowerCase();
    const exact = tags.find(([, tag]) => tag.toLowerCase() === w);
    if (exact) return exact[0];
    if (w.startsWith('zh')) return /hant|-tw|-hk|-mo/.test(w) ? 'zht' : 'zh';
    const base = tags.find(([id, tag]) => tag.toLowerCase() === w.split('-')[0] || id === w.split('-')[0]);
    if (base) return base[0];
  }
  return 'en';
}
let localeState = { kind: 'idle', id: needsSlash ? 'en' : detectLocale(), promise: Promise.resolve() };
function stepLocale(state, event) {
  if (event.type === 'start' && state.kind === 'idle') {
    if (needsSlash || state.id === 'en') {
      return { state: { kind: 'loaded', id: state.id, promise: Promise.resolve() }, effects: needsSlash ? [] : ['meta', 'refresh'] };
    }
    return { state: { kind: 'loading', id: state.id, promise: event.promise, resolve: event.resolve }, effects: ['meta', 'fetch'] };
  }
  if (event.type === 'ok' && state.kind === 'loading') {
    return { state: { kind: 'loaded', id: state.id, promise: state.promise }, effects: [{ type: 'install', raw: event.raw, parsed: event.parsed }, 'refresh', { type: 'resolve', fn: state.resolve }] };
  }
  if (event.type === 'fail' && state.kind === 'loading') {
    return { state: { kind: 'fallback', id: state.id, promise: state.promise }, effects: ['refresh', { type: 'resolve', fn: state.resolve }] };
  }
  return { state, effects: [] };
}
function dispatchLocale(event) {
  const { state, effects } = stepLocale(localeState, event);
  localeState = state;
  for (const fx of effects) {
    if (fx === 'meta') {
      const meta = (PAGE.locales ?? []).find(([k]) => k === state.id);
      document.documentElement.lang = meta?.[1] ?? state.id;
      document.documentElement.dir = meta?.[2] ? 'rtl' : 'ltr';
    } else if (fx === 'refresh') {
      if (statusState.kind === 'loading' || (statusState.kind === 'error' && statusState.key)) setStatus(statusState);
    } else if (fx === 'fetch') {
      const localeUrl = PAGE.build ? `i18n/${state.id}.json?b=${encodeURIComponent(PAGE.build)}` : `i18n/${state.id}.json`;
      fetch(localeUrl, { credentials: 'same-origin', redirect: 'manual' })
        .then(async r => {
          if (r.type === 'opaqueredirect' || !r.ok) { dispatchLocale({ type: 'fail' }); return; }
          const raw = await r.text();
          dispatchLocale({ type: 'ok', raw, parsed: JSON.parse(raw) });
        })
        .catch(() => dispatchLocale({ type: 'fail' }));
    } else if (fx.type === 'install') {
      window.opencodeInitialLocale = [state.id, fx.raw];
      const bootMessages = Array.isArray(fx.parsed) ? fx.parsed[1] : fx.parsed;
      messages = bootMessages && typeof bootMessages === 'object' && !Array.isArray(bootMessages) ? bootMessages : {};
    } else if (fx.type === 'resolve') {
      fx.fn?.();
    }
  }
}
let resolveLocale = null;
dispatchLocale({ type: 'start', promise: new Promise(r => { resolveLocale = r; }), resolve: resolveLocale });
if (!needsSlash) setStatus(hasWasm ? { kind: 'loading' } : { kind: 'error', key: 'rune.web.needsWasm' });

// ── Explicit token storage & candidate/verified state machine (same-origin credentials pass) ─
const folder = location.pathname.replace(/[^/]*$/, '') || '/';
function clearLegacyCookies() {
  const secure = location.protocol === 'https:' ? '; Secure' : '';
  for (const name of ['opencode-rune-signin', 'opencode-rune-server']) {
    for (const path of new Set([folder, '/'])) {
      try { document.cookie = `${name}=; Path=${path}; Max-Age=0; SameSite=Strict${secure}`; } catch {}
    }
  }
}
function localKeys(at) {
  const key = serverKey(at);
  const keys = new Set([key, (at ?? '').trim(), normalizeBase(at)].filter(Boolean));
  if (key && isRootKey(key)) {
    const origin = parseUrl(at)?.origin;
    if (origin) { keys.add(origin); keys.add(`${origin}/`); }
  }
  return [...keys];
}
function readStoredToken(at) {
  const key = serverKey(at);
  if (!key) return null;
  const sess = readJson('sessionStorage', SESSION_TOKEN_KEY, {})[key];
  if (typeof sess === 'string' && sess.trim()) return sess.trim();
  const page = readJson('localStorage', SIGNIN_KEY, {});
  for (const k of localKeys(at)) {
    if (typeof page[k] === 'string' && page[k].trim()) return page[k].trim();
  }
  return null;
}
function saveStoredToken(at, token) {
  const key = serverKey(at);
  const val = typeof token === 'string' ? token.trim() : '';
  if (!key || !val) return;
  const sess = readJson('sessionStorage', SESSION_TOKEN_KEY, {});
  sess[key] = val;
  writeJson('sessionStorage', SESSION_TOKEN_KEY, sess);
  const page = readJson('localStorage', SIGNIN_KEY, {});
  for (const k of localKeys(at)) { if (k !== key) delete page[k]; }
  page[key] = val;
  writeJson('localStorage', SIGNIN_KEY, page);
}
function revokeMatchingToken(at, expectedAuth) {
  const key = serverKey(at);
  if (key && expectedAuth) {
    const sess = readJson('sessionStorage', SESSION_TOKEN_KEY, {});
    if (typeof sess[key] === 'string' && authOf(sess[key]) === expectedAuth) {
      delete sess[key];
      writeJson('sessionStorage', SESSION_TOKEN_KEY, sess);
    }
    const page = readJson('localStorage', SIGNIN_KEY, {});
    let changed = false;
    for (const k of localKeys(at)) {
      if (typeof page[k] === 'string' && authOf(page[k]) === expectedAuth) { delete page[k]; changed = true; }
    }
    if (changed) writeJson('localStorage', SIGNIN_KEY, page);
  }
  clearLegacyCookies();
}
function forgetStoredToken(at) {
  const key = serverKey(at);
  if (key) {
    const sess = readJson('sessionStorage', SESSION_TOKEN_KEY, {});
    if (key in sess) { delete sess[key]; writeJson('sessionStorage', SESSION_TOKEN_KEY, sess); }
    const page = readJson('localStorage', SIGNIN_KEY, {});
    let changed = false;
    for (const k of localKeys(at)) { if (k in page) { delete page[k]; changed = true; } }
    if (changed) writeJson('localStorage', SIGNIN_KEY, page);
  }
  clearLegacyCookies();
}

// Explicit page credential state machine (`none | candidate | verified`):
// Unverified URL/pair candidates stay in memory until the matching server confirms success,
// preserving any existing verified saved sign-in on rejection or transport failure.
function stepAuth(state, event) {
  switch (event.type) {
    case 'init': {
      const server = serverKey(event.server);
      const token = typeof event.token === 'string' ? event.token.trim() : '';
      if (!server || !token) return { state: { kind: 'none', server }, effects: [] };
      const authHeader = authOf(token);
      if (event.verified) {
        return { state: { kind: 'verified', server, token, authHeader }, effects: [] };
      }
      return { state: { kind: 'candidate', server, token, authHeader }, effects: [] };
    }
    case 'confirmed': {
      const server = serverKey(event.server);
      const authHeader = typeof event.authHeader === 'string' ? event.authHeader : '';
      if (state.kind === 'candidate' && state.server === server && state.authHeader === authHeader) {
        return {
          state: { kind: 'verified', server, token: state.token, authHeader },
          effects: [{ type: 'persist', server, token: state.token }],
        };
      }
      return { state, effects: [] };
    }
    case 'setVerified': {
      const server = serverKey(event.server);
      const token = typeof event.token === 'string' ? event.token.trim() : '';
      if (!server || !token) return { state, effects: [] };
      const effects = [{ type: 'persist', server, token }];
      if (server === state.server) {
        return { state: { kind: 'verified', server, token, authHeader: authOf(token) }, effects };
      }
      return { state, effects };
    }
    case 'rejected': {
      const server = serverKey(event.server);
      const authHeader = typeof event.authHeader === 'string' ? event.authHeader : '';
      if (!server || server !== state.server) return { state, effects: [] };
      if (state.kind === 'candidate' && state.authHeader === authHeader) {
        // Candidate was never written to storage: drop it and preserve any existing verified token.
        return { state: { kind: 'none', server }, effects: [{ type: 'clearFirstReads' }, { type: 'clearLegacyCookies' }] };
      }
      if (state.kind === 'verified' && state.authHeader === authHeader) {
        return {
          state: { kind: 'none', server },
          effects: [{ type: 'clearFirstReads' }, { type: 'revokeMatching', server, authHeader }],
        };
      }
      return { state, effects: [] };
    }
    case 'signOut':
      return {
        state: { kind: 'none', server: state.server },
        effects: [{ type: 'clearFirstReads' }, { type: 'forgetAll', server: state.server }],
      };
    default:
      return { state, effects: [] };
  }
}

async function redeemPairingCode(base, code) {
  const cleanBase = normalizeBase(base);
  const cleanCode = (code ?? '').trim();
  if (!cleanBase || !VALID_PAIR_CODE.test(cleanCode)) return { kind: 'notServer' };
  if (isBlockedHttp(cleanBase)) return { kind: 'insecure' };
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), REDEEM_TIMEOUT_MS);
  try {
    const url = `${cleanBase}/auth/connect/${encodeURIComponent(cleanCode)}`;
    const r = await fetch(url, {
      method: 'GET',
      headers: { Accept: 'application/json' },
      credentials: 'same-origin',
      cache: 'no-store',
      redirect: 'manual',
      signal: ctrl.signal,
    });
    if (r.type === 'opaqueredirect' || (r.status >= 300 && r.status < 400)) return { kind: 'notServer' };
    if (r.status === 401 || r.status === 410) return { kind: 'expired' };
    if (r.status === 403) return { kind: 'forbidden' };
    if (r.status === 408 || r.status === 429 || (r.status >= 500 && r.status < 600)) return { kind: 'retryable' };
    if (!r.ok) return { kind: 'notServer' };
    const ct = r.headers.get('content-type') ?? '';
    if (ct && !/\bjson\b/i.test(ct)) return { kind: 'notServer' };
    const done = await readBoundedBody(r, url, REDEEM_MAX_BYTES);
    if (done.exceeded) return { kind: 'notServer' };
    let parsed = null;
    try { parsed = JSON.parse(new TextDecoder().decode(done.body)); } catch {}
    const token = (typeof parsed?.token === 'string' ? parsed.token : typeof parsed?.data?.token === 'string' ? parsed.data.token : '').trim();
    return token ? { kind: 'ok', token } : { kind: 'notServer' };
  } catch {
    return { kind: 'unreachable' };
  } finally {
    clearTimeout(timer);
  }
}

// ── Same-origin reverse-proxy re-auth reload (bounded time-only cooldown + sliding window) ───
let reauthTriggered = false;
let startupReauthDisarmed = false;
let pageServerKey = '';
const OPENCODE_WWW_AUTHENTICATE = 'basic realm="secure area"';
const MAX_AUTH_BODY_BYTES = 16384;
function isSameOriginPageServer(base) {
  const key = serverKey(base);
  if (!key || !pageServerKey || key !== pageServerKey) return false;
  const parsed = parseUrl(key);
  return !!parsed && parsed.origin === location.origin;
}
function isJsonContentType(ct) {
  const media = ct.split(';')[0].trim();
  return media === 'application/json' || media.endsWith('+json');
}
async function readSmallAuthText(r) {
  const cl = Number(r.headers.get('content-length'));
  if (Number.isFinite(cl) && cl > MAX_AUTH_BODY_BYTES) {
    r.body?.cancel?.().catch(() => {});
    return null;
  }
  if (!r.body || typeof r.body.getReader !== 'function') {
    try {
      const text = await r.text();
      return text.length <= MAX_AUTH_BODY_BYTES ? text : null;
    } catch {
      return null;
    }
  }
  const reader = r.body.getReader();
  const chunks = [];
  let total = 0;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      const len = value ? value.byteLength : 0;
      if (total + len > MAX_AUTH_BODY_BYTES) {
        reader.cancel().catch(() => {});
        return null;
      }
      if (len > 0) {
        chunks.push(value);
        total += len;
      }
    }
  } catch {
    reader.cancel().catch(() => {});
    return null;
  } finally {
    try { reader.releaseLock(); } catch {}
  }
  const out = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    out.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return new TextDecoder().decode(out);
}
async function isProxyAuthChallenge(r, isJson) {
  const wwwAuth = (r.headers.get('www-authenticate') ?? '').trim().toLowerCase();
  if (!isJson || (wwwAuth && wwwAuth !== OPENCODE_WWW_AUTHENTICATE)) {
    r.body?.cancel?.().catch(() => {});
    return true;
  }
  const text = await readSmallAuthText(r);
  if (text === null) return true;
  try {
    const parsed = JSON.parse(text);
    const expected = r.status === 401 ? 'UnauthorizedError' : 'ForbiddenError';
    return parsed?._tag !== expected;
  } catch {
    return true;
  }
}
function reloadBypassingSwNav() {
  const controller = navigator.serviceWorker?.controller;
  if (!controller) {
    location.reload();
    return;
  }
  let reloaded = false;
  const go = () => {
    if (reloaded) return;
    reloaded = true;
    location.reload();
  };
  try {
    const channel = new MessageChannel();
    channel.port1.onmessage = go;
    controller.postMessage({ type: 'BYPASS_NEXT_NAV' }, [channel.port2]);
    setTimeout(go, PROXY_REAUTH_SW_ACK_MS);
  } catch {
    try { controller.postMessage({ type: 'BYPASS_NEXT_NAV' }); } catch {}
    go();
  }
}
function triggerSameOriginReauth(base) {
  if (isPlayground || reauthTriggered || startupReauthDisarmed || !navigator.onLine || !isSameOriginPageServer(base)) return false;
  const elapsed = typeof performance !== 'undefined' && typeof performance.now === 'function' ? performance.now() : 0;
  if (elapsed > PROXY_REAUTH_STARTUP_MS) return false;
  const now = Date.now();
  const raw = readJson('sessionStorage', PROXY_REAUTH_KEY, null);
  const stored = Array.isArray(raw) ? raw : (typeof raw === 'number' ? [raw] : []);
  // Pure wall-clock expiration (never cleared by partial-route 200 OK or auth confirmation):
  // retain timestamps within the sliding window (and briefly keep small backward clock jumps).
  const recent = stored.filter(
    t => typeof t === 'number' && Number.isFinite(t) && t > 0 && now - t < PROXY_REAUTH_WINDOW_MS && t - now <= PROXY_REAUTH_WINDOW_MS,
  );
  const last = recent.length > 0 ? Math.max(...recent) : 0;
  if (last > 0 && now - last < PROXY_REAUTH_COOLDOWN_MS) return false;
  if (recent.length >= PROXY_REAUTH_MAX_ATTEMPTS) return false;
  recent.push(now);
  // Fail closed when sessionStorage cannot persist the cooldown window so we never reload-loop.
  if (!safeSetItem('sessionStorage', PROXY_REAUTH_KEY, JSON.stringify(recent))) return false;
  reauthTriggered = true;
  clearFirstReads();
  stopWarming();
  reloadBypassingSwNav();
  return true;
}

// ── Tier-0 prefetches (`window.opencodeStarted`) ─────────────────────────────────────────────
let firstReadControllers = [];
function clearFirstReads() {
  for (const c of firstReadControllers) c.abort();
  firstReadControllers = [];
  delete window.opencodeStarted;
}
function startFirstReads(base, token) {
  const key = serverKey(base);
  if (!key || isBlockedHttp(key)) return;
  clearFirstReads();
  const auth = authOf(token);
  const paths = ['/api/project', '/api/session?parentID=null&archived=false&order=desc&limit=500', '/api/session/active'];
  const rawSid = (params.get('session')?.trim() ?? '').replace(/^@session:/, '');
  const sessionPath = /^ses_[A-Za-z0-9_-]+$/.test(rawSid) ? `/api/session/${encodeURIComponent(rawSid)}/message?limit=12&order=desc` : null;
  if (sessionPath) paths.push(sessionPath);
  const map = new Map();
  for (const path of paths) {
    const url = key + path;
    const headers = auth ? { Authorization: auth } : {};
    if (path === sessionPath) headers['X-OpenCode-Capabilities'] = 'experimental-media-uri';
    const controller = new AbortController();
    firstReadControllers.push(controller);
    const entry = { auth, controller, promise: null, done: undefined };
    entry.promise = fetch(url, { headers, credentials: 'same-origin', cache: 'no-store', redirect: 'manual', signal: controller.signal }).then(async r => {
      const isRedirect = r.type === 'opaqueredirect' || r.redirected || (r.status >= 300 && r.status < 400);
      const ct = (r.headers.get('content-type') ?? '').toLowerCase();
      const media = ct.split(';')[0].trim();
      const isHtml = media === 'text/html' || media === 'application/xhtml+xml';
      const isHtmlWall = isHtml && (r.ok || r.status === 401 || r.status === 403);
      const isJson = isJsonContentType(ct);
      if ((isRedirect || isHtmlWall || r.status === 401 || r.status === 403) && window.opencodeStarted === map) {
        map.delete(url);
        let shouldReauth = isRedirect || isHtmlWall;
        if (shouldReauth) {
          r.body?.cancel?.().catch(() => {});
        } else {
          shouldReauth = await isProxyAuthChallenge(r, isJson);
        }
        if (shouldReauth) {
          triggerSameOriginReauth(key);
        }
        throw new Error(isRedirect ? `redirected: ${r.status || 302}` : isHtmlWall ? `html login wall: ${r.status}` : `http status: ${r.status}`);
      }
      entry.done = await readBoundedBody(r, url);
      return entry.done;
    });
    entry.promise.catch(() => { if (window.opencodeStarted === map) map.delete(url); });
    map.set(url, entry);
  }
  window.opencodeStarted = map;
}

// ── Streaming Wasm + desktop worker warming ──────────────────────────────────────────────────
const buildSuffix = PAGE.build ? `?v=${encodeURIComponent(PAGE.build)}` : '';
const wasmUrl = `app_bg.wasm${buildSuffix}`;
const appUrl = new URL(`app.js${buildSuffix}`, import.meta.url).href;
const warmPrefix = typeof PAGE.build === 'string' && PAGE.build ? `${WARM_CRASH_KEY}:${PAGE.build}:` : null;
let warmState = { kind: 'idle' };
let warmSentinelKey = null;
function hasWarmSentinel(prefix) {
  try {
    const s = safeStorage('localStorage');
    if (!s) return false;
    for (let i = 0; i < s.length; i++) if (s.key(i)?.startsWith(prefix)) return true;
  } catch {}
  return false;
}
function clearWarmSentinel() {
  if (!warmSentinelKey) return;
  const key = warmSentinelKey;
  warmSentinelKey = null;
  window.removeEventListener('pagehide', clearWarmSentinel);
  safeRemoveItem('localStorage', key);
}
function stopWarming() {
  if (warmState.kind === 'active') {
    for (const t of warmState.timers) clearInterval(t);
    for (const w of warmState.workers) { w.onmessage = null; w.onerror = null; w.terminate(); }
  }
  warmState = { kind: 'stopped' };
  clearWarmSentinel();
}
function startWarming(compiledPromise) {
  const cores = navigator.hardwareConcurrency ?? 2;
  const uad = navigator.userAgentData;
  const headless = !!navigator.webdriver
    || /HeadlessChrome/i.test(navigator.userAgent ?? '')
    || (Array.isArray(uad?.brands) && uad.brands.some(b => /HeadlessChrome/i.test(b?.brand ?? '')));
  const enabled = !needsSlash && hasWasm && !!uad && !uad.mobile && !headless && params.get('warm') !== '0'
    && !(navigator.deviceMemory < 4) && cores >= 4
    && (!warmPrefix || !hasWarmSentinel(warmPrefix));
  if (!enabled) return;
  const count = Math.min(3, Math.max(1, (cores >> 1) - 1));
  const warmerUrl = new URL(`warm.js${buildSuffix}`, import.meta.url);
  const spawn = () => { try { return new Worker(warmerUrl, { name: 'warm' }); } catch { return null; } };
  const lanes = Array.from({ length: count }, spawn).filter(Boolean);
  if (!lanes.length) return;
  warmState = { kind: 'active', workers: new Set(lanes), timers: new Set() };
  compiledPromise.then(compiled => {
    if (warmState.kind !== 'active') return;
    if (!(compiled instanceof WebAssembly.Module) || !WebAssembly.Module.customSections(compiled, 'rune.warm').length) {
      stopWarming();
      return;
    }
    if (warmPrefix) {
      if (hasWarmSentinel(warmPrefix)) { stopWarming(); return; }
      const key = warmPrefix + (globalThis.crypto?.randomUUID?.() ?? `${Date.now()}-${Math.random().toString(36).slice(2)}`);
      if (safeSetItem('localStorage', key, '1')) {
        warmSentinelKey = key;
        window.addEventListener('pagehide', clearWarmSentinel, { once: true });
      }
    }
    const state = warmState;
    const run = (worker, lane, after = -1) => {
      if (warmState !== state) { worker.terminate(); return; }
      let at = after;
      let heard = performance.now();
      const finish = () => {
        clearInterval(watch); state.timers.delete(watch);
        worker.onmessage = null; worker.onerror = null; worker.terminate(); state.workers.delete(worker);
        if (warmState === state && state.workers.size === 0) { warmState = { kind: 'stopped' }; clearWarmSentinel(); }
      };
      const watch = setInterval(() => {
        if (warmState !== state) { clearInterval(watch); return; }
        if (performance.now() - heard < 1000) return;
        finish();
        const next = spawn();
        if (next && warmState === state) { state.workers.add(next); run(next, lane, at + 32); }
        else if (next) next.terminate();
      }, 250);
      state.timers.add(watch);
      worker.onmessage = ({ data }) => {
        if (warmState !== state) { finish(); return; }
        heard = performance.now();
        if (data >= 0) { at = data; return; }
        finish();
      };
      worker.onerror = () => finish();
      worker.postMessage({ module: compiled, lane, count: lanes.length, after });
    };
    lanes.forEach((w, lane) => run(w, lane));
  }, () => stopWarming());
}

// ── Quiet SW registration & one-shot JS/Wasm mismatch recovery ───────────────────────────────
const SW_CHECK_SPACING_MS = 60_000;
const SW_CHECK_INTERVAL_MS = 10 * 60_000;
const SW_APPLY_TIMEOUT_MS = 10_000;
const SW_ACTIVATE_TIMEOUT_MS = 3_000;

function isWasmMismatch(err, phase = 'start') {
  if (typeof WebAssembly === 'object' && typeof WebAssembly.LinkError === 'function' && err instanceof WebAssembly.LinkError) return true;
  const name = err && typeof err === 'object' ? String(err.name ?? '') : '';
  if (name === 'LinkError' || name === 'BuildMismatchError') return true;
  const msg = err instanceof Error ? err.message : String(err ?? '');
  if (
    /import function .* must be callable|function import requires a callable|import object field .* is not a function|WebAssembly\.instantiate(?:Streaming)?\(\): Import #|incompatible import type|does not provide an export named|failed to fetch dynamically imported module|error loading dynamically imported module|importing a module script failed|expected a javascript(?:-or-wasm)? module script/i.test(msg)
  ) {
    return true;
  }
  if (phase === 'module' && name === 'SyntaxError' && !/\bJSON\b/i.test(msg)) return true;
  if ((phase === 'module' || phase === 'wasm') && (err instanceof TypeError || name === 'TypeError') && /\bis not a function\b/i.test(msg)) {
    return true;
  }
  return false;
}

function queryWorkerBuild(worker, timeoutMs = 1_000) {
  if (!worker || worker.state === 'redundant') return Promise.resolve(null);
  return new Promise(resolve => {
    let settled = false;
    const done = value => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      resolve(value);
    };
    const timer = setTimeout(() => done(null), timeoutMs);
    try {
      const channel = new MessageChannel();
      channel.port1.onmessage = ev => done(typeof ev.data?.build === 'string' && ev.data.build ? ev.data.build : null);
      worker.postMessage({ type: 'GET_BUILD' }, [channel.port2]);
    } catch {
      done(null);
    }
  });
}

async function isReplacementWorker(worker) {
  if (!worker || worker.state === 'redundant') return false;
  if (bootController && worker !== bootController) return true;
  if (worker.state === 'activating') return true;
  if (PAGE.build) {
    const build = await queryWorkerBuild(worker);
    if (build && build !== PAGE.build) return true;
  }
  return false;
}

async function isConfirmedBrokenWorker(worker) {
  if (!worker || worker.state === 'redundant' || worker.state === 'activating') return false;
  if (bootController && worker !== bootController) return false;
  if (PAGE.build) {
    const build = await queryWorkerBuild(worker);
    if (worker.state === 'redundant' || worker.state === 'activating') return false;
    if (build && build !== PAGE.build) return false;
    if (build === PAGE.build) return true;
  }
  return worker.state !== 'redundant' && worker.state !== 'activating' && !!bootController && worker === bootController;
}

function waitForWorkerState(worker, targetStates, timeoutMs) {
  if (!worker) return Promise.resolve('missing');
  if (targetStates.includes(worker.state)) return Promise.resolve('reached');
  if (worker.state === 'redundant') return Promise.resolve('redundant');
  return new Promise(resolve => {
    let settled = false;
    const done = outcome => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      worker.removeEventListener('statechange', onState);
      resolve(outcome);
    };
    const onState = () => {
      if (targetStates.includes(worker.state)) done('reached');
      else if (worker.state === 'redundant') done('redundant');
    };
    const timer = setTimeout(() => done('timeout'), timeoutMs);
    worker.addEventListener('statechange', onState);
    onState();
  });
}

function waitForActivation(worker, timeoutMs) {
  const sw = navigator.serviceWorker;
  if (!sw || !worker) return Promise.resolve('missing');
  const ready = () => worker.state === 'activated' && sw.controller === worker;
  if (ready()) return Promise.resolve('activated');
  if (worker.state === 'redundant') return Promise.resolve('redundant');
  return new Promise(resolve => {
    let settled = false;
    const done = outcome => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      worker.removeEventListener('statechange', check);
      sw.removeEventListener('controllerchange', check);
      resolve(outcome);
    };
    const check = () => {
      if (ready()) done('activated');
      else if (worker.state === 'redundant') done('redundant');
    };
    const timer = setTimeout(() => done('timeout'), timeoutMs);
    worker.addEventListener('statechange', check);
    sw.addEventListener('controllerchange', check);
    check();
  });
}

async function activateReplacementForRecovery(worker, cleanupBrokenCache) {
  const sw = navigator.serviceWorker;
  if (!sw || !worker) return false;
  await cleanupBrokenCache();
  if (worker.state === 'installed') {
    const activation = waitForActivation(worker, SW_APPLY_TIMEOUT_MS);
    try { worker.postMessage({ type: 'SKIP_WAITING' }); } catch { return false; }
    const outcome = await activation;
    if (outcome === 'activated') {
      location.reload();
      return true;
    }
  } else {
    const outcome = await waitForActivation(worker, SW_APPLY_TIMEOUT_MS);
    if (outcome === 'activated') {
      location.reload();
      return true;
    }
  }
  // Honor activation outcome: only reload if a replacement worker is confirmed both activated
  // and controlling; if it is still activating on a slow device, wait for it instead of reloading early.
  const current = sw.controller ?? null;
  if (current && (await isReplacementWorker(current))) {
    if (current.state === 'activated') {
      location.reload();
      return true;
    }
    if (current.state === 'activating') {
      const waited = await waitForActivation(current, SW_APPLY_TIMEOUT_MS);
      if (waited === 'activated') {
        location.reload();
        return true;
      }
    }
  }
  return false;
}

async function recoverWasmMismatch(err, phase, onFatalError) {
  const sw = navigator.serviceWorker;
  if (isPlayground || !navigator.onLine || !isWasmMismatch(err, phase) || !sw) return false;
  const reg = await sw.getRegistration('./').catch(() => null);
  if (!reg && !sw.controller) return false;
  if (safeGetItem('sessionStorage', WASM_MISMATCH_KEY) === '1') return false;
  if (!safeSetItem('sessionStorage', WASM_MISMATCH_KEY, '1')) return false;
  const scope = new URL('./', location.href);
  const scopePart = encodeURIComponent(scope.pathname);
  const prefix = `rune-v2:${scopePart}:`;
  const stagePrefix = `rune-v2-stage:${scopePart}:`;
  const workboxLegacy = `workbox-precache-v2-${scope.href}`;
  const isLegacy = name =>
    LEGACY_SW_CACHE_RE.test(name) || name === workboxLegacy || name.startsWith(`${workboxLegacy}-`);
  const brokenCaches = new Set(PAGE.build ? [`${prefix}${PAGE.build}`, `${stagePrefix}${PAGE.build}`] : []);
  const cleanupBrokenCache = async () => {
    for (const name of await caches.keys()) {
      if (brokenCaches.has(name) || isLegacy(name)) await caches.delete(name).catch(() => {});
    }
  };
  const observePendingInstall = pending => {
    setStatus({ kind: 'loading' });
    const finishPending = () => {
      if (pending.state === 'installed' || pending.state === 'activated') {
        pending.removeEventListener('statechange', finishPending);
        activateReplacementForRecovery(pending, cleanupBrokenCache).then(reloaded => {
          if (!reloaded) {
            safeRemoveItem('sessionStorage', WASM_MISMATCH_KEY);
            onFatalError?.(err);
          }
        });
      } else if (pending.state === 'redundant') {
        pending.removeEventListener('statechange', finishPending);
        safeRemoveItem('sessionStorage', WASM_MISMATCH_KEY);
        onFatalError?.(err);
      }
    };
    pending.addEventListener('statechange', finishPending);
    finishPending();
  };
  try {
    // Check first whether another tab has already started activating or switched to a replacement
    // worker while this tab was loading the old build.
    const existingReplacement =
      sw.controller && (await isReplacementWorker(sw.controller))
        ? sw.controller
        : reg?.active && (await isReplacementWorker(reg.active))
          ? reg.active
          : null;
    if (existingReplacement) {
      const reloaded = await activateReplacementForRecovery(existingReplacement, cleanupBrokenCache);
      if (reloaded) return true;
      safeRemoveItem('sessionStorage', WASM_MISMATCH_KEY);
      return false;
    }

    await reg?.update().catch(() => {});
    const installing = reg?.installing ?? null;
    if (installing) {
      const outcome = await waitForWorkerState(installing, ['installed', 'activated'], SW_APPLY_TIMEOUT_MS);
      if (outcome === 'timeout' && (installing.state === 'installing' || installing.state === 'activating')) {
        // Slow Wasm download in progress: preserve registration and staged cache, and observe
        // the pending worker to completion instead of destroying the repair build.
        observePendingInstall(installing);
        return true;
      }
    }
    const waiting = reg?.waiting ?? null;
    if (waiting) {
      const reloaded = await activateReplacementForRecovery(waiting, cleanupBrokenCache);
      if (reloaded) return true;
      safeRemoveItem('sessionStorage', WASM_MISMATCH_KEY);
      return false;
    }
    const postUpdateReplacement =
      sw.controller && (await isReplacementWorker(sw.controller))
        ? sw.controller
        : reg?.active && (await isReplacementWorker(reg.active))
          ? reg.active
          : null;
    if (postUpdateReplacement) {
      const reloaded = await activateReplacementForRecovery(postUpdateReplacement, cleanupBrokenCache);
      if (reloaded) return true;
      safeRemoveItem('sessionStorage', WASM_MISMATCH_KEY);
      return false;
    }
    if (reg?.installing) {
      observePendingInstall(reg.installing);
      return true;
    }
    const reconcileReplacement = async regCandidate => {
      if (regCandidate?.waiting) {
        const reloaded = await activateReplacementForRecovery(regCandidate.waiting, async () => {});
        if (reloaded) return true;
        safeRemoveItem('sessionStorage', WASM_MISMATCH_KEY);
        return false;
      }
      if (regCandidate?.installing) {
        observePendingInstall(regCandidate.installing);
        return true;
      }
      const replacement =
        sw.controller && (await isReplacementWorker(sw.controller))
          ? sw.controller
          : regCandidate?.active && (await isReplacementWorker(regCandidate.active))
            ? regCandidate.active
            : null;
      if (replacement) {
        const reloaded = await activateReplacementForRecovery(replacement, async () => {});
        if (reloaded) return true;
        safeRemoveItem('sessionStorage', WASM_MISMATCH_KEY);
        return false;
      }
      return null;
    };
    // No replacement found yet: remove only the confirmed broken build's caches, then recheck
    // registration and controller identity after async cleanup before unregistering anything.
    await cleanupBrokenCache();
    const freshReg = await sw.getRegistration('./').catch(() => null);
    if (!freshReg && !sw.controller) {
      location.reload();
      return true;
    }
    const initialReconciled = await reconcileReplacement(freshReg);
    if (initialReconciled !== null) return initialReconciled;
    if (freshReg) {
      // Capture candidate active worker and controller BEFORE awaiting `GET_BUILD`, then
      // synchronously recheck that the exact same non-redundant worker is still active,
      // controller is unchanged, and no installing/waiting replacement appeared immediately
      // before calling `unregister()`. Otherwise reconcile the replacement instead.
      const candidateActive = freshReg.active ?? null;
      const candidateController = sw.controller ?? null;
      const canConfirmCandidate =
        !!candidateActive &&
        candidateActive.state !== 'redundant' &&
        candidateActive.state !== 'activating' &&
        (!candidateController || candidateController === candidateActive) &&
        !freshReg.installing &&
        !freshReg.waiting;
      const confirmedBroken = canConfirmCandidate
        ? await isConfirmedBrokenWorker(candidateActive)
        : false;
      if (
        confirmedBroken &&
        candidateActive.state !== 'redundant' &&
        candidateActive.state !== 'activating' &&
        freshReg.active === candidateActive &&
        (sw.controller ?? null) === candidateController &&
        !freshReg.installing &&
        !freshReg.waiting
      ) {
        await freshReg.unregister().catch(() => {});
        location.reload();
        return true;
      }
      const latestReg = await sw.getRegistration('./').catch(() => null);
      if (!latestReg && !sw.controller) {
        location.reload();
        return true;
      }
      const postConfirmReconciled = await reconcileReplacement(latestReg);
      if (postConfirmReconciled !== null) return postConfirmReconciled;
    }
    safeRemoveItem('sessionStorage', WASM_MISMATCH_KEY);
    return false;
  } catch {
    safeRemoveItem('sessionStorage', WASM_MISMATCH_KEY);
    return false;
  }
}

// Explicit service-worker update machine (`idle | ready | applying | activating | reloading`,
// matching `packages/gui-plugins/src/updater/web-driver.ts` & `web-machine.ts`): keeps upgrades
// waiting until the user clicks Reload in the in-app `oc-2` toast/pill, and reloads ONLY when
// the replacing worker is confirmed both `state === 'activated'` and `sw.controller === worker`.
let swUpdateState = { kind: 'idle' };
let swApplyTimer = null;
let watchSwWorker = null;
let reconcileSwUpdate = null;
function publishSwUpdateState(kind) {
  window.opencodeWebUpdateState = kind === 'activating' || kind === 'reloading' ? 'applying' : kind;
  window.dispatchEvent(new CustomEvent('opencodewebupdate', { detail: { state: window.opencodeWebUpdateState } }));
}
function stepSwUpdate(state, event) {
  if (state.kind === 'reloading') return { state, effects: [] };
  switch (event.type) {
    case 'waiting':
      if (!event.worker || state.kind === 'applying' || state.kind === 'activating') return { state, effects: [] };
      if (state.kind === 'ready' && state.worker === event.worker) return { state, effects: [] };
      return { state: { kind: 'ready', worker: event.worker }, effects: [{ type: 'publish', kind: 'ready' }] };
    case 'redundant':
      if ((state.kind === 'ready' || state.kind === 'applying' || state.kind === 'activating') && state.worker === event.worker) {
        return {
          state: { kind: 'idle' },
          effects: [{ type: 'clearTimer' }, { type: 'publish', kind: 'idle' }, { type: 'reconcile', target: null }],
        };
      }
      return { state, effects: [] };
    case 'apply':
      if (state.kind !== 'ready') return { state, effects: [] };
      if (state.worker.state === 'activated' && event.controller === state.worker) {
        return {
          state: { kind: 'reloading' },
          effects: [{ type: 'clearTimer' }, { type: 'publish', kind: 'applying' }, { type: 'reload' }],
        };
      }
      if (state.worker.state === 'redundant') {
        return {
          state: { kind: 'idle' },
          effects: [{ type: 'clearTimer' }, { type: 'publish', kind: 'idle' }, { type: 'reconcile', target: null }],
        };
      }
      if (event.controller === state.worker) {
        return {
          state: { kind: 'activating', worker: state.worker },
          effects: [
            { type: 'publish', kind: 'applying' },
            { type: 'armTimer', ms: SW_ACTIVATE_TIMEOUT_MS },
            { type: 'watchWorker', worker: state.worker },
          ],
        };
      }
      return {
        state: { kind: 'applying', worker: state.worker },
        effects: [
          { type: 'publish', kind: 'applying' },
          { type: 'armTimer', ms: SW_APPLY_TIMEOUT_MS },
          { type: 'watchWorker', worker: state.worker },
          { type: 'skipWaiting', worker: state.worker },
        ],
      };
    case 'controllerchange':
      if (state.kind !== 'applying' && state.kind !== 'activating' && !event.replaced) return { state, effects: [] };
      if (!event.controller || event.controller.state === 'redundant') {
        return {
          state: { kind: 'idle' },
          effects: [{ type: 'clearTimer' }, { type: 'publish', kind: 'idle' }, { type: 'reconcile', target: null }],
        };
      }
      if (event.controller.state === 'activated') {
        return {
          state: { kind: 'reloading' },
          effects: [{ type: 'clearTimer' }, { type: 'publish', kind: 'applying' }, { type: 'reload' }],
        };
      }
      return {
        state: { kind: 'activating', worker: event.controller },
        effects: [
          { type: 'publish', kind: 'applying' },
          { type: 'armTimer', ms: SW_ACTIVATE_TIMEOUT_MS },
          { type: 'watchWorker', worker: event.controller },
        ],
      };
    case 'activated':
      if (
        (state.kind === 'activating' || state.kind === 'applying') &&
        state.worker === event.worker &&
        event.controller === event.worker
      ) {
        return { state: { kind: 'reloading' }, effects: [{ type: 'clearTimer' }, { type: 'reload' }] };
      }
      return { state, effects: [] };
    case 'applyTimeout':
      if (state.kind === 'applying' || state.kind === 'activating') {
        return { state, effects: [{ type: 'reconcile', target: state.worker }] };
      }
      return { state, effects: [] };
    case 'reconciled': {
      const controller = event.controller ?? null;
      const isReplacement = !!controller && (controller === event.target || event.controllerReplaced);
      if (isReplacement && controller.state === 'activated') {
        return {
          state: { kind: 'reloading' },
          effects: [{ type: 'clearTimer' }, { type: 'publish', kind: 'applying' }, { type: 'reload' }],
        };
      }
      if (isReplacement && (controller.state === 'activating' || controller.state === 'installed')) {
        return {
          state: { kind: 'activating', worker: controller },
          effects: [
            { type: 'publish', kind: 'applying' },
            { type: 'armTimer', ms: SW_ACTIVATE_TIMEOUT_MS },
            { type: 'watchWorker', worker: controller },
          ],
        };
      }
      if (event.waiting && controller) {
        return {
          state: { kind: 'ready', worker: event.waiting },
          effects: [
            { type: 'clearTimer' },
            { type: 'publish', kind: 'ready' },
            { type: 'watchWorker', worker: event.waiting },
          ],
        };
      }
      const nextEffects = [{ type: 'clearTimer' }, { type: 'publish', kind: 'idle' }];
      if (event.installing) nextEffects.push({ type: 'watchWorker', worker: event.installing });
      return { state: { kind: 'idle' }, effects: nextEffects };
    }
    default:
      return { state, effects: [] };
  }
}
function dispatchSwUpdate(event) {
  const { state, effects } = stepSwUpdate(swUpdateState, event);
  swUpdateState = state;
  for (const fx of effects) {
    if (fx.type === 'publish') publishSwUpdateState(fx.kind);
    else if (fx.type === 'clearTimer') { if (swApplyTimer !== null) { clearTimeout(swApplyTimer); swApplyTimer = null; } }
    else if (fx.type === 'armTimer') {
      if (swApplyTimer !== null) clearTimeout(swApplyTimer);
      if (swUpdateState.kind !== 'reloading') {
        swApplyTimer = setTimeout(() => { swApplyTimer = null; dispatchSwUpdate({ type: 'applyTimeout' }); }, fx.ms);
      }
    } else if (fx.type === 'watchWorker') {
      watchSwWorker?.(fx.worker);
    } else if (fx.type === 'reconcile') {
      reconcileSwUpdate?.(fx.target ?? null);
    } else if (fx.type === 'skipWaiting') {
      try { fx.worker.postMessage({ type: 'SKIP_WAITING' }); } catch { reconcileSwUpdate?.(fx.worker); return false; }
    } else if (fx.type === 'reload') {
      location.reload();
    }
  }
  return true;
}
function registerWebSw() {
  if (isPlayground || !navigator.serviceWorker) return;
  const sw = navigator.serviceWorker;
  let initialController = sw.controller ?? null;
  let activeController = initialController;
  const tracked = new WeakSet();
  const reportBuild = controller => {
    if (controller && PAGE.build) {
      try { controller.postMessage({ type: 'CLIENT_BUILD', build: PAGE.build }); } catch {}
    }
  };
  reportBuild(activeController);
  window.opencodeWebUpdateState = 'idle';
  window.opencodeApplyWebUpdate = () => {
    if (swUpdateState.kind !== 'ready') return false;
    const ok = dispatchSwUpdate({ type: 'apply', controller: sw.controller ?? null });
    return ok && (swUpdateState.kind === 'applying' || swUpdateState.kind === 'activating' || swUpdateState.kind === 'reloading');
  };
  const watchWorker = worker => {
    if (!worker || tracked.has(worker)) return;
    tracked.add(worker);
    const onState = () => {
      if (worker.state === 'installed' && sw.controller) dispatchSwUpdate({ type: 'waiting', worker });
      else if (worker.state === 'activated') dispatchSwUpdate({ type: 'activated', worker, controller: sw.controller ?? null });
      else if (worker.state === 'redundant') dispatchSwUpdate({ type: 'redundant', worker });
    };
    worker.addEventListener('statechange', onState);
    onState();
  };
  watchSwWorker = watchWorker;
  reconcileSwUpdate = target => {
    sw.getRegistration('./')
      .catch(() => null)
      .then(reg => {
        const controller = sw.controller ?? null;
        const controllerReplaced = initialController !== null && controller !== null && controller !== initialController;
        dispatchSwUpdate({
          type: 'reconciled',
          target,
          controller,
          controllerReplaced,
          waiting: reg?.waiting ?? null,
          installing: reg?.installing ?? null,
        });
      });
  };
  sw.addEventListener('controllerchange', () => {
    const prev = activeController;
    const next = sw.controller ?? null;
    activeController = next;
    if (initialController === null && next !== null && swUpdateState.kind !== 'applying' && swUpdateState.kind !== 'activating') {
      initialController = next;
    }
    const replaced = prev !== null && next !== null && next !== prev;
    // Report `PAGE.build` only on initial first-install claim; never post the outgoing build ID
    // to an activating replacement worker right before reloading.
    if (prev === null && next !== null && swUpdateState.kind !== 'applying' && swUpdateState.kind !== 'activating') {
      reportBuild(next);
    }
    dispatchSwUpdate({ type: 'controllerchange', controller: next, replaced });
  });
  sw.register('sw.js', { scope: './', updateViaCache: 'none' })
    .then(reg => {
      reportBuild(sw.controller ?? reg.active);
      if (reg.waiting && sw.controller) { watchWorker(reg.waiting); dispatchSwUpdate({ type: 'waiting', worker: reg.waiting }); }
      if (reg.installing) watchWorker(reg.installing);
      reg.addEventListener('updatefound', () => watchWorker(reg.installing));
      let lastCheck = Date.now();
      const checkForUpdate = () => {
        if (!navigator.onLine) return;
        const now = Date.now();
        if (now - lastCheck < SW_CHECK_SPACING_MS) return;
        lastCheck = now;
        reg.update().catch(() => {});
      };
      document.addEventListener('visibilitychange', () => { if (document.visibilityState === 'visible') checkForUpdate(); });
      window.addEventListener('online', checkForUpdate);
      setInterval(() => { if (document.visibilityState === 'visible') checkForUpdate(); }, SW_CHECK_INTERVAL_MS);
    })
    .catch(() => {});
}

// ── Explicit `runepanic` recovery overlay (`oc-2` styling, zero `#009fff`) ───────────────────
let panicState = { kind: 'idle' };
window.addEventListener('runepanic', event => {
  event.preventDefault();
  if (panicState.kind === 'shown') return;
  panicState = { kind: 'shown' };
  stopWarming();
  clearFirstReads();
  for (const el of document.querySelectorAll('canvas[data-rune-canvas]')) el.remove();
  if (skeletonEl) skeletonEl.hidden = true;
  if (statusEl) statusEl.hidden = true;
  const message = typeof event.detail?.message === 'string' && event.detail.message.trim()
    ? event.detail.message.trim().slice(0, 300)
    : 'An unexpected error interrupted this tab.';
  const overlay = document.createElement('div');
  overlay.id = 'panic-recovery';
  overlay.setAttribute('role', 'alertdialog');
  overlay.setAttribute('aria-modal', 'true');
  overlay.style.cssText = 'position:fixed;inset:0;z-index:20;box-sizing:border-box;display:grid;place-items:center;padding:24px;background:var(--bg-deep);touch-action:manipulation;';
  const card = document.createElement('div');
  card.className = 'panic-card';
  const heading = document.createElement('h2');
  heading.textContent = 'OpenCode ran into a problem';
  heading.style.cssText = 'margin:0 0 8px;font-size:14px;font-weight:600;color:var(--fg);';
  const body = document.createElement('p');
  body.textContent = 'Reload this tab to continue. Unsaved changes from the last few seconds may need to be re-entered.';
  body.style.cssText = 'margin:0 0 10px;font-size:13px;line-height:19px;color:var(--fg-muted);';
  const pre = document.createElement('pre');
  pre.textContent = message;
  pre.style.cssText = 'margin:0 0 14px;padding:8px 10px;font:11px/16px ui-monospace,monospace;white-space:pre-wrap;word-break:break-word;border:1px solid var(--border);border-radius:6px;background:var(--bg-deep);color:var(--fg-muted);max-height:120px;overflow:auto;';
  const actions = document.createElement('div');
  actions.style.cssText = 'display:flex;justify-content:flex-end;gap:8px;';
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = 'panic-btn';
  btn.textContent = 'Reload';
  btn.onclick = () => location.reload();
  actions.append(btn);
  card.append(heading, body, pre, actions);
  overlay.append(card);
  document.body.append(overlay);
  btn.focus();
});

// ── Main boot sequence ───────────────────────────────────────────────────────────────────────
if (!needsSlash) {
  const target = resolvePageServer();
  const pageServer = target.kind === 'ok' ? target.url : null;
  pageServerKey = pageServer ? serverKey(pageServer) : '';
  let authState = { kind: 'none', server: pageServerKey };
  const dispatchAuth = event => {
    const { state, effects } = stepAuth(authState, event);
    authState = state;
    for (const fx of effects) {
      if (fx.type === 'persist') saveStoredToken(fx.server, fx.token);
      else if (fx.type === 'clearFirstReads') clearFirstReads();
      else if (fx.type === 'clearLegacyCookies') clearLegacyCookies();
      else if (fx.type === 'revokeMatching') revokeMatchingToken(fx.server, fx.authHeader);
      else if (fx.type === 'forgetAll') { if (fx.server) forgetStoredToken(fx.server); else clearLegacyCookies(); }
    }
  };

  if (!isPlayground && target.kind === 'ok') {
    window.opencodeSetPageToken = (base, token) => dispatchAuth({ type: 'setVerified', server: base, token });
    const disarmStartupReauth = () => { startupReauthDisarmed = true; };
    window.addEventListener('pointerdown', disarmStartupReauth, { once: true, capture: true, passive: true });
    window.addEventListener('keydown', disarmStartupReauth, { once: true, capture: true, passive: true });
    window.opencodeAuthConfirmed = (base, confirmedAuth) => {
      if (isSameOriginPageServer(base)) startupReauthDisarmed = true;
      dispatchAuth({ type: 'confirmed', server: base, authHeader: confirmedAuth });
    };
    window.opencodeAuthRejected = (rejectedBase, rejectedAuth) => dispatchAuth({ type: 'rejected', server: rejectedBase, authHeader: rejectedAuth });
    window.opencodeAuthIntercepted = interceptedBase => triggerSameOriginReauth(interceptedBase);
    window.opencodeReauthPage = () => {
      safeRemoveItem('sessionStorage', PROXY_REAUTH_KEY);
      reauthTriggered = true;
      clearFirstReads();
      stopWarming();
      reloadBypassingSwNav();
    };
    window.opencodeSignOut = () => {
      dispatchAuth({ type: 'signOut' });
      const nextUrl = new URL(folder, location.origin);
      const next = new URLSearchParams(location.search);
      next.delete('password');
      next.delete('auth_token');
      next.delete('settings');
      if (target.explicit && pageServer) next.set('server', pageServer);
      else next.delete('server');
      nextUrl.search = next.toString();
      location.replace(nextUrl.href);
    };
  }

  (async () => {
    if (!hasWasm) {
      await localeState.promise;
      setStatus({ kind: 'error', key: 'rune.web.needsWasm' });
      return;
    }
    if (target.kind === 'invalid') {
      await localeState.promise;
      setStatus({ kind: 'error', key: 'server.connect.address.invalid' });
      return;
    }

    const appPromise = import(appUrl);
    appPromise.catch(() => {});
    // Defer `chunk-loader.js` and `split-manifest.json` past Frame 0; a thin proxy matching
    // `web-chunk-loader.mjs`'s window globals queues any early split load until it resolves.
    const isSplit = PAGE.split === true;
    let splitLoader = null;
    let splitLoaderPromise = null;
    let resolveSplitMain;
    let rejectSplitMain;
    const splitMainPromise = new Promise((resolve, reject) => {
      resolveSplitMain = resolve;
      rejectSplitMain = reject;
    });
    splitMainPromise.catch(() => {});
    const installSplitProxy = () => {
      if (!isSplit || splitLoader) return;
      window.__runeSplitLoad = (chunkName, loadOptions) =>
        ensureSplitLoader().then(loader => loader.load(chunkName, loadOptions));
      window.__runeSplitPrefetch = (chunkName, loadOptions) => {
        if (typeof chunkName !== 'string' || !chunkName) return Promise.resolve(null);
        return ensureSplitLoader().then(
          loader => loader.prefetch(chunkName, loadOptions),
          () => null,
        );
      };
      window.__runeSplitChunks = () => (splitLoader ? splitLoader.chunks() : []);
    };
    const ensureSplitLoader = () => {
      if (splitLoader) return Promise.resolve(splitLoader);
      if (!splitLoaderPromise) {
        const pending = Promise.all([
          import(new URL(`chunk-loader.js${buildSuffix}`, import.meta.url).href),
          splitMainPromise,
        ])
          .then(([{ createSplitLoader }, main]) => {
            let loader = null;
            try {
              loader = createSplitLoader({
                baseUrl: new URL('.', import.meta.url).href,
                manifestUrl: new URL(`split-manifest.json${buildSuffix}`, import.meta.url).href,
                mainWasmUrl: new URL(`app_bg.wasm${buildSuffix}`, import.meta.url).href,
              });
              loader.bindMain(main.wasm, { mainModule: main.mainModule });
              loader.getManifest().catch(() => {});
              splitLoader = loader;
              return loader;
            } catch (error) {
              loader?.destroy?.();
              installSplitProxy();
              throw error;
            }
          })
          .catch(error => {
            if (splitLoaderPromise === pending) splitLoaderPromise = null;
            throw error;
          });
        splitLoaderPromise = pending;
      }
      return splitLoaderPromise;
    };
    const checkWasmResponse = response => {
      if (response.headers.get('x-opencode-build-mismatch') === '1') {
        const err = new Error(`Build version mismatch while fetching ${wasmUrl} (${response.status})`);
        err.name = 'BuildMismatchError';
        throw err;
      }
      return response;
    };
    const compileWasmBytes = r => r.arrayBuffer().then(b => WebAssembly.compile(b));
    const fetchedWasm = fetch(wasmUrl).then(checkWasmResponse);
    const compiledWasm = typeof WebAssembly.compileStreaming === 'function'
      ? WebAssembly.compileStreaming(fetchedWasm).catch(err => {
          if (err && typeof err === 'object' && err.name === 'BuildMismatchError') throw err;
          return fetch(wasmUrl).then(checkWasmResponse).then(compileWasmBytes);
        })
      : fetchedWasm.then(compileWasmBytes);
    compiledWasm.catch(() => {});
    startWarming(compiledWasm);

    let token = null;
    if (!isPlayground && pageServer) {
      const stored = readStoredToken(pageServer);
      let candidate = null;
      if (initialUrlAuth.pairCode) {
        const redeemed = await redeemPairingCode(pageServer, initialUrlAuth.pairCode);
        if (redeemed.kind === 'ok') {
          candidate = redeemed.token;
        } else {
          window.opencodeInitialPairError = redeemed.kind;
        }
      } else if (initialUrlAuth.directToken) {
        candidate = initialUrlAuth.directToken;
      }
      if (candidate && authOf(candidate) !== authOf(stored)) {
        token = candidate;
        dispatchAuth({ type: 'init', server: pageServer, token, verified: false });
      } else if (stored) {
        token = stored;
        dispatchAuth({ type: 'init', server: pageServer, token, verified: true });
      } else {
        dispatchAuth({ type: 'init', server: pageServer, token: null, verified: false });
      }
      startFirstReads(pageServer, token);
    }

    const showBootError = error => {
      setStatus({ kind: 'error', text: error instanceof Error ? error.message : String(error) });
      console.error(error);
    };
    let bootPhase = 'module';
    try {
      const [app, mod] = await Promise.all([appPromise, compiledWasm, localeState.promise]);
      installSplitProxy();
      bootPhase = 'wasm';
      const wasm = await app.default({ module_or_path: mod });
      if (isSplit) resolveSplitMain({ wasm, mainModule: mod });
      globalThis.__runeWasm = wasm;
      stopWarming();
      document.addEventListener('runepresent', () => {
        stopWarming();
        safeRemoveItem('sessionStorage', WASM_MISMATCH_KEY);
        setStatus({ kind: 'done' });
        registerWebSw();
        if (isSplit) ensureSplitLoader().catch(() => {});
      }, { once: true });
      bootPhase = 'start';
      await app.start(pageServer ?? undefined, token ?? undefined);
    } catch (error) {
      if (isSplit) rejectSplitMain(error);
      stopWarming();
      clearFirstReads();
      if (await recoverWasmMismatch(error, bootPhase, showBootError)) return;
      showBootError(error);
    }
  })();
}