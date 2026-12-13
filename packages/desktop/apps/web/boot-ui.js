// Frame-0 appearance sync (theme, sidebar skeleton, mobile titlebar), `#status` / `#shell-skeleton`
// controller, cold-offline recovery state machine, and runtime panic recovery overlay.

function readStoredObject(key) {
  try {
    const raw = localStorage.getItem(key);
    if (!raw) return null;
    const parsed = JSON.parse(raw);
    return parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

const THEME_COLORS = { light: '#fafafa', dark: '#080808' };
const THEME_STORAGE_KEYS = new Set([
  'opencode.global.dat:rune.settings',
  'opencode.global.dat:theme',
  'opencode.global.dat:settings.v3',
  'opencode-color-scheme',
]);

function normalizeScheme(value) {
  if (typeof value !== 'string') return null;
  const v = value.trim().toLowerCase();
  return v === 'light' || v === 'dark' || v === 'system' ? v : null;
}

function readStoredSchemeFromKey(key) {
  try {
    const raw = localStorage.getItem(key);
    if (raw === null) return null;
    const direct = normalizeScheme(raw);
    if (direct) return direct;
    const parsed = JSON.parse(raw);
    if (typeof parsed === 'string') return normalizeScheme(parsed);
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return null;
    // `features/settings/src/lib.rs` saves `scheme` under `rune.settings.appearance`
    // (`"light" | "dark" | "system"`); also check `theme`, `settings.v3`, and flat fallbacks.
    return normalizeScheme(parsed.appearance)
      ?? normalizeScheme(parsed.colorScheme)
      ?? normalizeScheme(parsed.scheme)
      ?? normalizeScheme(parsed.mode)
      ?? normalizeScheme(parsed.appearance?.colorScheme)
      ?? normalizeScheme(parsed.appearance?.scheme);
  } catch {
    return null;
  }
}

function readStoredScheme() {
  for (const key of THEME_STORAGE_KEYS) {
    const scheme = readStoredSchemeFromKey(key);
    if (scheme) return scheme;
  }
  return null;
}

function syncThemeColorMeta(mode, effective) {
  const metas = document.querySelectorAll('meta[name="theme-color"]');
  const fallbackColor = THEME_COLORS[effective] ?? THEME_COLORS.light;
  if (metas.length === 0) {
    const meta = document.createElement('meta');
    meta.name = 'theme-color';
    meta.content = fallbackColor;
    document.head?.append(meta);
    return;
  }
  for (const meta of metas) {
    let color = fallbackColor;
    if (mode === 'system') {
      const media = meta.getAttribute('media') ?? '';
      if (media.includes('dark')) color = THEME_COLORS.dark;
      else if (media.includes('light')) color = THEME_COLORS.light;
    }
    if (meta.getAttribute('content') !== color) {
      meta.setAttribute('content', color);
    }
  }
}

// Canonical scheme precedence (identical at boot and on live storage updates):
// `?theme=light|dark` URL parameter > stored keys in `THEME_STORAGE_KEYS` order > `'system'`.
const resolveThemeMode = (queryTheme, storedScheme) => queryTheme ?? storedScheme ?? 'system';
const resolveScheme = (mode, systemDark) => (mode === 'system' ? (systemDark ? 'dark' : 'light') : mode);

// Explicit runtime theme / status-bar sync state:
// `{ mode: 'system' | 'light' | 'dark', effective: 'light' | 'dark', lastStored: string | null }`.
let themeState = { mode: 'system', effective: 'light', lastStored: null };

export function stepTheme(state, event) {
  if (event.type === 'init') {
    const mode = resolveThemeMode(event.query, event.stored);
    const effective = resolveScheme(mode, event.systemDark);
    return { state: { mode, effective, lastStored: event.stored }, writeAttr: true, writeMeta: true };
  }
  if (event.type === 'storage') {
    if (event.stored === state.lastStored) {
      return { state, writeAttr: false, writeMeta: false };
    }
    const mode = resolveThemeMode(event.query, event.stored);
    const effective = resolveScheme(mode, event.systemDark);
    const changed = mode !== state.mode || effective !== state.effective;
    return {
      state: { mode, effective, lastStored: event.stored },
      writeAttr: changed,
      writeMeta: changed,
    };
  }
  if (event.type === 'media') {
    if (state.mode !== 'system') return { state, writeAttr: false, writeMeta: false };
    const effective = event.systemDark ? 'dark' : 'light';
    return { state: { ...state, effective }, writeAttr: true, writeMeta: true };
  }
  if (event.type === 'attr') {
    const explicit = event.value === 'light' || event.value === 'dark' ? event.value : null;
    if (explicit) {
      if (explicit === state.effective && (state.mode === explicit || state.mode === 'system')) {
        return { state, writeAttr: false, writeMeta: true };
      }
      return { state: { ...state, mode: explicit, effective: explicit }, writeAttr: false, writeMeta: true };
    }
    const effective = event.systemDark ? 'dark' : 'light';
    return { state: { ...state, mode: 'system', effective }, writeAttr: true, writeMeta: true };
  }
  return { state, writeAttr: false, writeMeta: false };
}

// Stamp saved scheme, sidebar state, and mobile titlebar placement synchronously before first
// paint so saved dark mode never flashes `#fafafa` and `#shell-skeleton` matches Frame 0 geometry.
// Keep scheme listeners alive after Frame 1 so iOS/Android PWA status bars track live toggles.
export function applyInitialAppearance(params, isPlayground) {
  const root = document.documentElement;
  const queryThemeArg = params.get('theme');
  const queryTheme = queryThemeArg === 'light' || queryThemeArg === 'dark' ? queryThemeArg : null;
  let sidebarOpen = false;
  let sidebarWidth = null;
  let mobileTitlebar = 'top';
  let storedScheme = null;

  const sidebarClosedArg = params.get('sidebar-closed');
  const sidebarForcedClosed = sidebarClosedArg !== null && sidebarClosedArg !== '0' && sidebarClosedArg !== 'false';
  const queryTabLayout = params.get('tab-layout');

  if (isPlayground) {
    sidebarOpen = !sidebarForcedClosed && (queryTabLayout === 'vertical' || queryTabLayout === 'inbox');
  } else {
    const runeSettings = readStoredObject('opencode.global.dat:rune.settings');
    const settingsV3 = readStoredObject('opencode.global.dat:settings.v3');
    const layout = readStoredObject('opencode.global.dat:layout');
    storedScheme = readStoredScheme();

    // Match `Settings::effective_tab_layout` (`features/settings/src/lib.rs:496`), excluding
    // `Organize::Consolidated` which is disabled on `wasm32` (`features/settings/src/prefs.rs:227`).
    const navObj = settingsV3?.navigation ?? runeSettings?.newNavigation;
    const newNavOn = navObj?.enabled === true;
    const tabLayout = queryTabLayout ?? settingsV3?.appearance?.tabLayout ?? runeSettings?.tabLayout;
    const hasSidebarLayout = newNavOn
      ? !(navObj?.mode === 'tabs' && navObj?.tabPosition === 'top')
      : (tabLayout === 'vertical' || tabLayout === 'inbox');
    const storedOpen = typeof layout?.sidebar?.opened === 'boolean'
      ? layout.sidebar.opened
      : typeof settingsV3?.appearance?.sidebarOpen === 'boolean'
        ? settingsV3.appearance.sidebarOpen
        : typeof runeSettings?.sidebar_open === 'boolean'
          ? runeSettings.sidebar_open
          : true;
    sidebarOpen = hasSidebarLayout && !sidebarForcedClosed && storedOpen;

    const savedWidth = layout?.tabsSidebarWidth;
    if (typeof savedWidth === 'number' && Number.isFinite(savedWidth) && savedWidth >= 136 && savedWidth <= 640) {
      sidebarWidth = Math.round(savedWidth);
    }

    const savedMobilePos = settingsV3?.general?.mobileTitlebarPosition ?? runeSettings?.mobileTitlebarPosition;
    if (savedMobilePos === 'bottom') {
      mobileTitlebar = 'bottom';
    }
  }

  const darkMedia = typeof matchMedia === 'function' ? matchMedia('(prefers-color-scheme: dark)') : null;
  const dispatchTheme = (event) => {
    const { state, writeAttr, writeMeta } = stepTheme(themeState, event);
    themeState = state;
    if (writeAttr && root.dataset.scheme !== state.effective) {
      root.dataset.scheme = state.effective;
    }
    if (writeMeta) {
      syncThemeColorMeta(state.mode, state.effective);
    }
  };

  dispatchTheme({
    type: 'init',
    query: queryTheme,
    stored: storedScheme,
    systemDark: !!darkMedia?.matches,
  });

  if (darkMedia?.addEventListener) {
    darkMedia.addEventListener('change', e => dispatchTheme({ type: 'media', systemDark: e.matches }));
  }

  if (typeof MutationObserver === 'function') {
    new MutationObserver(() => {
      dispatchTheme({ type: 'attr', value: root.dataset.scheme, systemDark: !!darkMedia?.matches });
    }).observe(root, { attributes: true, attributeFilter: ['data-scheme'] });
  }

  if (!isPlayground) {
    let ls = null;
    try { ls = window.localStorage; } catch {}
    const onThemeStorage = () => {
      dispatchTheme({
        type: 'storage',
        stored: readStoredScheme(),
        query: queryTheme,
        systemDark: !!darkMedia?.matches,
      });
    };
    window.addEventListener('storage', event => {
      if (ls && event.storageArea && event.storageArea !== ls) return;
      if (event.key !== null && !THEME_STORAGE_KEYS.has(event.key)) return;
      onThemeStorage();
    });
    if (ls) {
      try {
        const proto = Storage.prototype;
        const origSetItem = proto.setItem;
        const origRemoveItem = proto.removeItem;
        const origClear = proto.clear;
        if (typeof origSetItem === 'function') {
          proto.setItem = function setItem() {
            const result = origSetItem.apply(this, arguments);
            if (this === ls && typeof arguments[0] === 'string' && THEME_STORAGE_KEYS.has(arguments[0])) {
              try { onThemeStorage(); } catch {}
            }
            return result;
          };
        }
        if (typeof origRemoveItem === 'function') {
          proto.removeItem = function removeItem() {
            const result = origRemoveItem.apply(this, arguments);
            if (this === ls && typeof arguments[0] === 'string' && THEME_STORAGE_KEYS.has(arguments[0])) {
              try { onThemeStorage(); } catch {}
            }
            return result;
          };
        }
        if (typeof origClear === 'function') {
          proto.clear = function clear() {
            const result = origClear.apply(this, arguments);
            if (this === ls) {
              try { onThemeStorage(); } catch {}
            }
            return result;
          };
        }
      } catch {}
    }
  }

  root.dataset.sidebar = sidebarOpen ? 'open' : 'closed';
  if (sidebarOpen && sidebarWidth !== null) root.style.setProperty('--sk-side-w', `${sidebarWidth}px`);
  root.dataset.mobileTitlebar = mobileTitlebar;
}

// Explicit `#status` + `#shell-skeleton` display state:
// `{ kind: 'idle' } | { kind: 'loading' } | { kind: 'offline' } | { kind: 'error', key?: string, text: string } | { kind: 'done' }`.
export function createStatusController({ status, skeleton, say, isLocaleReady }) {
  let statusView = { kind: 'idle' };
  function setStatus(next) {
    statusView = next;
    if (next.kind === 'done') {
      skeleton?.remove();
      status?.remove();
      return;
    }
    if (skeleton) skeleton.hidden = next.kind !== 'loading';
    if (!status) return;
    status.dataset.kind = next.kind;
    if (next.kind === 'idle' || next.kind === 'offline') { status.textContent = ''; return; }
    if (next.kind === 'loading') { status.textContent = isLocaleReady() ? say('rune.web.loading') : ''; return; }
    if (next.key) { status.textContent = isLocaleReady() ? say(next.key) : ''; return; }
    status.textContent = next.text;
  }
  function refreshStatus() {
    if (statusView.kind === 'loading' || (statusView.kind === 'error' && statusView.key)) {
      setStatus(statusView);
    }
  }
  return { setStatus, refreshStatus, getView: () => statusView };
}

// Explicit cold-offline recovery state:
// `{ kind: 'idle' } | { kind: 'waiting', onOnline: () => void } | { kind: 'retrying' }`.
export function stepOffline(state, event) {
  switch (event.type) {
    case 'fail':
      return {
        state: { kind: 'waiting', onOnline: event.onOnline },
        removeListener: state.kind === 'waiting' ? state.onOnline : null,
        addListener: event.onOnline,
        show: true,
        runBoot: false,
      };
    case 'retry':
      if (state.kind !== 'waiting') {
        return { state, removeListener: null, addListener: null, show: null, runBoot: false };
      }
      return {
        state: { kind: 'retrying' },
        removeListener: state.onOnline,
        addListener: null,
        show: false,
        runBoot: true,
      };
    case 'clear':
      return {
        state: { kind: 'idle' },
        removeListener: state.kind === 'waiting' ? state.onOnline : null,
        addListener: null,
        show: false,
        runBoot: false,
      };
    default:
      return { state, removeListener: null, addListener: null, show: null, runBoot: false };
  }
}

export function createOfflineController({ offlineBox, offlineRetryBtn, setStatus, onRetry }) {
  let offlineState = { kind: 'idle' };
  function dispatch(event) {
    const { state, removeListener, addListener, show, runBoot } = stepOffline(offlineState, event);
    offlineState = state;
    if (removeListener) window.removeEventListener('online', removeListener);
    if (addListener) window.addEventListener('online', addListener, { once: true });
    if (show === true) {
      if (offlineBox) offlineBox.hidden = false;
      setStatus({ kind: 'offline' });
    } else if (show === false) {
      if (offlineBox) offlineBox.hidden = true;
    }
    if (runBoot) onRetry();
  }
  if (offlineRetryBtn) {
    offlineRetryBtn.onclick = () => dispatch({ type: 'retry' });
  }
  return { dispatch };
}

// Explicit runtime panic recovery state (`runepanic`): `{ kind: 'idle' } | { kind: 'shown' }`.
export function installPanicRecovery({ isPlayground, stopWarming, clearFirstReads, clearOffline, stage, unstarted }) {
  let panicView = { kind: 'idle' };
  function showPanicRecovery(detail) {
    if (panicView.kind === 'shown') return;
    panicView = { kind: 'shown' };
    stopWarming();
    clearFirstReads();
    clearOffline();
    delete document.documentElement.dataset.connect;
    for (const el of document.querySelectorAll('canvas[data-rune-canvas]')) {
      el.remove();
    }
    for (const id of ['#shell-skeleton', '#status', '#update', '#offline', '#stay', '#notice', '#connect']) {
      const el = document.querySelector(id);
      if (el) el.hidden = true;
    }
    const message = typeof detail?.message === 'string' && detail.message.trim()
      ? detail.message.trim().slice(0, 300)
      : 'An unexpected error interrupted this tab.';
    stage('panic', message);
    if (!isPlayground) unstarted('panic', message);

    const overlay = document.createElement('div');
    overlay.id = 'panic-recovery';
    overlay.setAttribute('role', 'alertdialog');
    overlay.setAttribute('aria-modal', 'true');
    overlay.style.cssText = 'position:fixed;inset:0;z-index:20;box-sizing:border-box;display:grid;place-items:center;padding:24px;background:var(--bg-deep);touch-action:manipulation;';

    const card = document.createElement('div');
    card.className = 'box';
    card.style.cssText = 'box-sizing:border-box;width:100%;max-width:380px;padding:18px;border-radius:10px;color:var(--fg);box-shadow:var(--shadow);';

    const heading = document.createElement('h2');
    heading.textContent = 'OpenCode ran into a problem';
    heading.style.cssText = 'margin:0 0 8px;font-size:14px;font-weight:600;color:var(--fg);';

    const body = document.createElement('p');
    body.textContent = 'Reload this tab to continue. Unsaved changes from the last few seconds may need to be re-entered.';
    body.style.cssText = 'margin:0 0 10px;font-size:13px;line-height:19px;color:var(--fg-muted);';

    const errText = document.createElement('pre');
    errText.textContent = message;
    errText.style.cssText = 'margin:0 0 14px;padding:8px 10px;font:11px/16px ui-monospace,monospace;white-space:pre-wrap;word-break:break-word;border:1px solid var(--border);border-radius:6px;background:var(--bg-deep);color:var(--fg-muted);max-height:120px;overflow:auto;';

    const actions = document.createElement('div');
    actions.style.cssText = 'display:flex;justify-content:flex-end;gap:8px;';

    const reloadBtn = document.createElement('button');
    reloadBtn.type = 'button';
    reloadBtn.textContent = 'Reload';
    reloadBtn.style.cssText = 'border-radius:6px;font-weight:500;';
    reloadBtn.onclick = () => location.reload();

    actions.append(reloadBtn);
    card.append(heading, body, errText, actions);
    overlay.append(card);
    document.body.append(overlay);
    reloadBtn.focus();
  }

  window.addEventListener('runepanic', (event) => {
    event.preventDefault();
    showPanicRecovery(event.detail);
  });
}