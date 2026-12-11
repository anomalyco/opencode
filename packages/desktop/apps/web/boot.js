// Every URL in the page is relative to the page, so it runs wherever it's mounted (`/rune/` behind
// a proxy that strips it). Redirect bare mount paths synchronously at top-of-module before kicking
// off any Wasm, module, locale, or API fetches on the doomed pre-redirect document.
const needsSlash = !/\/$|\.html$/.test(location.pathname);
if (needsSlash) location.replace(`${location.pathname}/${location.search}${location.hash}`);

// The page's messages: English is in the page (`scripts/web-page.mjs` writes it from the
// catalog), the user's language comes from its catalog beside the page, which the module reads
// a moment later too. Until it's here the page shows nothing that has words.
/* bounded-response-reader */
// When `scripts/web-page.mjs` runs, it injects `crates/ureq-web/src/body.js` above (`boundedBody`).
// Keep an inline fallback with identical limits and `{ status, headers, body }` shape so
// `startFirstReads()` still works if this script is loaded directly without that build step.
const readBoundedBody = typeof boundedBody === 'function' ? boundedBody : async function (response, url) {
  const path = new URL(url, location.href).pathname;
  const message = /\/api\/session\/[^/]+\/message(?:\/|$)/.test(path);
  const single = message && (/[?&]limit=1(?:&|$)/.test(url) || /\/api\/session\/[^/]+\/message\/[^/?]+$/.test(path));
  const office = path.includes('/api/fs/read/') && /\.(?:docx|xlsx|pptx)$/i.test(path);
  const limit = response.status >= 300 ? 65536 : single ? 64 << 20 : message ? 32 << 20 : office ? 64 << 20 : path.includes('/api/fs/read/') ? 16 << 20 : 64 << 20;
  const length = Number(response.headers.get('content-length'));
  const budget = response.status >= 300 ? limit : length > limit ? (message ? 8192 : 0) : limit + 1;
  const chunks = [];
  let size = 0;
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
      if (size === budget) await reader.cancel();
    } finally { reader.releaseLock(); }
  }
  const body = new Uint8Array(size);
  let pos = 0;
  for (const chunk of chunks) { body.set(chunk, pos); pos += chunk.length; }
  return { status: response.status, headers: [...response.headers], body };
};
const PAGE = JSON.parse(document.querySelector('#page')?.textContent ?? '{}');
const isPlayground = PAGE.playground === true;
let messages = PAGE.en ?? {};
const say = (key, vars = {}) => (messages[key] ?? PAGE.en?.[key] ?? key).replace(/\{\{(\w+)\}\}/g, (_, name) => vars[name] ?? '');
const status = document.querySelector('#status');
const skeleton = document.querySelector('#shell-skeleton');
const params = new URLSearchParams(location.search);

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

// Stamp saved scheme, sidebar state, and mobile titlebar placement synchronously before first
// paint so saved dark mode never flashes `#fafafa` and `#shell-skeleton` matches Frame 0 geometry.
function applyInitialAppearance() {
  const root = document.documentElement;
  const queryTheme = params.get('theme');
  let explicitScheme = queryTheme === 'light' || queryTheme === 'dark' ? queryTheme : null;
  let sidebarOpen = false;
  let sidebarWidth = null;
  let mobileTitlebar = 'top';

  const sidebarClosedArg = params.get('sidebar-closed');
  const sidebarForcedClosed = sidebarClosedArg !== null && sidebarClosedArg !== '0' && sidebarClosedArg !== 'false';
  const queryTabLayout = params.get('tab-layout');

  if (isPlayground) {
    // Default layout is Horizontal Top Tabs; only show the sidebar skeleton when explicitly asked.
    sidebarOpen = !sidebarForcedClosed && (queryTabLayout === 'vertical' || queryTabLayout === 'inbox');
  } else {
    const runeSettings = readStoredObject('opencode.global.dat:rune.settings');
    const settingsV3 = readStoredObject('opencode.global.dat:settings.v3');
    const layout = readStoredObject('opencode.global.dat:layout');

    if (!explicitScheme) {
      // `features/settings/src/lib.rs` saves `scheme` under `rune.settings.appearance`
      // (`"light" | "dark" | "system"`); fall back to `scheme` / `settings.v3` if present.
      const savedScheme = runeSettings?.appearance
        ?? runeSettings?.scheme
        ?? settingsV3?.appearance?.colorScheme
        ?? settingsV3?.appearance?.scheme;
      if (savedScheme === 'light' || savedScheme === 'dark') {
        explicitScheme = savedScheme;
      }
    }

    // Match `Settings::effective_tab_layout` (`features/settings/src/lib.rs:496`), excluding
    // `Organize::Consolidated` which is disabled on `wasm32` (`features/settings/src/prefs.rs:227`).
    // Default `TabLayout` is `Horizontal` (top tabs, no sidebar), so only open the sidebar
    // skeleton when a sidebar layout is explicitly active and not closed by flag or saved state.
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

    // `features/settings/src/stored.rs` stores `mobileTitlebarPosition` under
    // `settings.v3.general.mobileTitlebarPosition` (pre-split: `rune.settings.mobileTitlebarPosition`).
    const savedMobilePos = settingsV3?.general?.mobileTitlebarPosition ?? runeSettings?.mobileTitlebarPosition;
    if (savedMobilePos === 'bottom') {
      mobileTitlebar = 'bottom';
    }
  }

  const darkMedia = typeof matchMedia === 'function' ? matchMedia('(prefers-color-scheme: dark)') : null;
  const applyScheme = (scheme, overrideMeta) => {
    root.dataset.scheme = scheme;
    if (overrideMeta) {
      const color = scheme === 'dark' ? '#080808' : '#fafafa';
      for (const meta of document.querySelectorAll('meta[name="theme-color"]')) {
        meta.setAttribute('content', color);
      }
    }
  };

  if (explicitScheme) {
    applyScheme(explicitScheme, true);
  } else {
    applyScheme(darkMedia?.matches ? 'dark' : 'light', false);
    if (darkMedia?.addEventListener) {
      const onChange = e => applyScheme(e.matches ? 'dark' : 'light', false);
      darkMedia.addEventListener('change', onChange);
      stopSchemeWatch = () => {
        darkMedia.removeEventListener('change', onChange);
        stopSchemeWatch = null;
      };
    }
  }

  root.dataset.sidebar = sidebarOpen ? 'open' : 'closed';
  if (sidebarOpen && sidebarWidth !== null) root.style.setProperty('--sk-side-w', `${sidebarWidth}px`);
  root.dataset.mobileTitlebar = mobileTitlebar;
}
let stopSchemeWatch = null;
if (!needsSlash) applyInitialAppearance();

// Check JSPI before fetching `app_bg.wasm` so unsupported browsers never waste bandwidth on a
// module they cannot run.
const hasJspi = typeof WebAssembly === 'object' && typeof WebAssembly.Suspending === 'function';
// The browser's languages in order, as the app picks one when none is chosen: the full tag,
// then its language alone. `?language=<id>` or a saved choice in localStorage wins, so the
// catalog fetched here is the one the module's first frame needs (`opencodeInitialLocale`).
function localeId() {
  const tags = PAGE.locales ?? [];
  const known = id => typeof id === 'string' && (id === 'en' || tags.some(([k]) => k === id));
  const arg = params.get('language');
  if (known(arg)) return arg;
  if (!isPlayground) {
    try {
      const saved = JSON.parse(localStorage.getItem('opencode.global.dat:language') ?? 'null')?.locale;
      if (known(saved)) return saved;
    } catch {}
  }
  for (const wanted of navigator.languages ?? [navigator.language]) {
    const w = wanted.toLowerCase();
    const exact = tags.find(([, tag]) => tag.toLowerCase() === w);
    if (exact) return exact[0];
    if (w.startsWith('zh')) return /hant|-tw|-hk|-mo/.test(w) ? 'zht' : 'zh';
    const base = tags.find(([id, tag]) => tag.toLowerCase() === w.split('-')[0] || id === w.split('-')[0]);
    if (base) return base[0];
  }
  return 'en';
}
const initialLocale = needsSlash ? 'en' : localeId();
// Gate localized `#status` text until the chosen locale is ready so English users see "Loading…"
// immediately from `#page` while non-English users never get an English flash before `i18n` lands.
let localeReady = initialLocale === 'en';
// Explicit `#status` + `#shell-skeleton` display state:
// `{ kind: 'idle' } | { kind: 'loading' } | { kind: 'error', key?: string, text: string } | { kind: 'done' }`.
let statusView = { kind: 'idle' };
function setStatus(next) {
  statusView = next;
  if (next.kind === 'done') {
    stopSchemeWatch?.();
    skeleton?.remove();
    status?.remove();
    return;
  }
  if (skeleton) skeleton.hidden = next.kind !== 'loading';
  if (!status) return;
  status.dataset.kind = next.kind;
  if (next.kind === 'idle') { status.textContent = ''; return; }
  if (next.kind === 'loading') { status.textContent = localeReady ? say('rune.web.loading') : ''; return; }
  if (next.key) { status.textContent = localeReady ? say(next.key) : ''; return; }
  status.textContent = next.text;
}
if (!needsSlash) {
  setStatus(hasJspi ? { kind: 'loading' } : { kind: 'error', key: 'rune.web.needsJspi', text: say('rune.web.needsJspi') });
}
const messagesReady = (async () => {
  if (needsSlash) return;
  const id = initialLocale;
  const meta = (PAGE.locales ?? []).find(([k]) => k === id);
  document.documentElement.lang = meta?.[1] ?? id;
  document.documentElement.dir = meta?.[2] ? 'rtl' : 'ltr';
  if (id !== 'en') {
    try {
      const response = await fetch(`i18n/${id}.json`);
      if (response.ok) {
        const raw = await response.text();
        window.opencodeInitialLocale = [id, raw];
        messages = JSON.parse(raw);
      }
    } catch {}
  }
  localeReady = true;
  for (const el of document.querySelectorAll('[data-say]')) el.textContent = say(el.dataset.say);
  if (statusView.kind === 'loading' || (statusView.kind === 'error' && statusView.key)) setStatus(statusView);
})();
// How far the page got, for the phone check (`check.js`), which may load after the first ones:
// the sign-in form shown (and why), signed in (and how), the module compiled, an error. Kinds and
// counts only, never an address or a password.
const stages = window.runeStages = [];
const stage = (name, value = '') => {
  const entry = { name, value: String(value).slice(0, 200), at: Math.round(performance.now()) };
  stages.push(entry);
  document.dispatchEvent(new CustomEvent('runestage', { detail: entry }));
};
// `?check=1`: the phone check over the app (`check.js`), started before the app so it reports
// one that never draws too.
if (!needsSlash && params.has('check')) import('./check.js').then(check => check.start({ say, ready: messagesReady })).catch(error => console.error(error));
// A password never stays in the address: taken out before anything loads, and kept only in
// this page's memory (the app sends it as the Authorization header) unless the user asks to
// stay signed in.
// Matches `packages/app/src/runtime/server/api.ts:9-20` and
// `packages/server/src/middleware/authorization.ts:22-38`: `?auth_token=` is
// `base64("opencode:<password>")`, while `?password=` is raw plaintext.
// Unlike official `authFromToken`, fall back to `raw` when not valid UTF-8 `user:password`
// so legacy plaintext tokens still work without decoding alphanumeric strings into garbage.
function decodeAuthToken(raw) {
  if (raw === null) return null;
  try {
    const normalized = raw.trim().replace(/ /g, '+').replace(/-/g, '+').replace(/_/g, '/');
    const padded = normalized.padEnd(normalized.length + (4 - normalized.length % 4) % 4, '=');
    const bytes = Uint8Array.from(atob(padded), c => c.charCodeAt(0));
    const decoded = new TextDecoder('utf-8', { fatal: true }).decode(bytes);
    const colon = decoded.indexOf(':');
    return colon >= 0 ? decoded.slice(colon + 1) : raw;
  } catch {
    return raw;
  }
}
const rawPassword = params.get('password');
const rawAuthToken = params.get('auth_token');
const rawCredential = rawPassword !== null ? rawPassword : decodeAuthToken(rawAuthToken);
let password = rawCredential?.trim() || null;
if (!needsSlash && (rawPassword !== null || rawAuthToken !== null)) {
  params.delete('password');
  params.delete('auth_token');
  history.replaceState(null, '', location.pathname + (params.size ? `?${params}` : ''));
}
// The module, fetched and stream-compiled as the page starts so every supported browser
// (including Safari/WebKit) compiles Wasm in the background during `/api/info`, sign-in, i18n,
// and `app.js` loading, while keeping compiled code beside its HTTP cache copy. Nothing else
// reads or clones the fetch response (a clone kept ~58 MB alive until the next GC).
const wasmUrl = new URL('app_bg.wasm', import.meta.url);
const download = url => fetch(url);
const fetched = !needsSlash && hasJspi ? download(wasmUrl) : null;
const appModule = !needsSlash && hasJspi ? import('./app.js') : null;
appModule?.catch(() => {});
// Chromium compiles each function of the module the first time it runs, on the thread that runs
// it: about 7,000 before the first frame (180 ms of this page's thread) and 700 more under the
// first click and key. Workers given the same compiled module share its code with the page, so
// each calls a lane of those functions, in the order the page first runs them, while the page
// reads its storage and server: each compiles, then traps at once on a stack pointer near 0
// (`scripts/web-warm.mjs`, `warm.js`). Nothing they run reaches the page: their instances have
// memories of their own (8 MB each, gone when they finish) and imports that throw. A lane that
// stops answering is ended and goes on after the function it stopped in. Safari and Firefox
// compile ahead of a function's first run, and a module without the lanes (`rune.warm`) has none.
// Gate warming on `hardwareConcurrency >= 4` and scale workers down on low-core devices to avoid
// mobile CPU contention, and terminate every active worker when `app.start()` begins.
const cores = navigator.hardwareConcurrency ?? 2;
const warming = !needsSlash && hasJspi && !!navigator.userAgentData && !(navigator.deviceMemory < 4) && cores >= 4;
const warmWorkerCount = warming ? Math.min(3, Math.max(1, (cores >> 1) - 1)) : 0;
const warmer = warming ? new URL('warm.js', import.meta.url) : null;
const spawnWarmer = () => {
  if (!warmer) return null;
  try { return new Worker(warmer, { name: 'warm' }); } catch { return null; }
};
// Explicit warming lifecycle state:
// `{ kind: 'idle' } | { kind: 'active', workers: Set<Worker>, timers: Set<number> } | { kind: 'stopped' }`.
const initialLanes = warmWorkerCount > 0
  ? Array.from({ length: warmWorkerCount }, spawnWarmer).filter(Boolean)
  : [];
let warmState = initialLanes.length > 0
  ? { kind: 'active', workers: new Set(initialLanes), timers: new Set() }
  : { kind: 'idle' };
function stopWarming() {
  if (warmState.kind !== 'active') {
    warmState = { kind: 'stopped' };
    return;
  }
  const { workers, timers } = warmState;
  warmState = { kind: 'stopped' };
  for (const timer of timers) clearInterval(timer);
  timers.clear();
  for (const worker of workers) {
    worker.onmessage = null;
    worker.onerror = null;
    worker.terminate();
  }
  workers.clear();
}
// Enable `WebAssembly.compileStreaming` on all browsers (not only Chromium's warming path);
// if streaming compilation fails (e.g. an old server's MIME type), fall back to a fresh
// `Response` for `wasm-bindgen`'s own loader.
const module = !fetched
  ? null
  : typeof WebAssembly.compileStreaming === 'function'
    ? WebAssembly.compileStreaming(fetched).catch(() => download(wasmUrl))
    : fetched;
module?.catch(() => {});
// Overlap `WebAssembly.instantiate` (`app.default`) with `/api/info` (`knockAny`) and `i18n`
// loading as soon as `app.js` and `module` resolve. `app.start(...)` still runs only inside
// `boot()` after `knockAny()` succeeds with valid auth.
const wasmReady = appModule && module
  ? Promise.all([appModule, module]).then(async ([app, compiled]) => {
      const wasm = await app.default({ module_or_path: compiled });
      globalThis.__runeWasm = wasm;
      return { app, wasm };
    })
  : null;
// Attach a rejection handler now so early failures (e.g. while `#connect` is open) never raise
// `unhandledrejection`; `boot()` still awaits `wasmReady` and reports any error cleanly.
wasmReady?.catch(() => {});
if (warmState.kind === 'active' && module) {
  const laneCount = initialLanes.length;
  module.then((compiled) => {
    if (warmState.kind !== 'active') return;
    if (!(compiled instanceof WebAssembly.Module) || !WebAssembly.Module.customSections(compiled, 'rune.warm').length) {
      stopWarming();
      return;
    }
    const run = (worker, lane, after = -1) => {
      if (warmState.kind !== 'active') {
        worker.terminate();
        return;
      }
      const state = warmState;
      let at = after;
      let heard = performance.now();
      const finish = () => {
        clearInterval(watch);
        state.timers.delete(watch);
        worker.onmessage = null;
        worker.onerror = null;
        worker.terminate();
        state.workers.delete(worker);
        if (warmState === state && state.workers.size === 0) {
          warmState = { kind: 'stopped' };
        }
      };
      const watch = setInterval(() => {
        if (warmState !== state) {
          clearInterval(watch);
          return;
        }
        if (performance.now() - heard < 1000) return;
        clearInterval(watch);
        state.timers.delete(watch);
        worker.onmessage = null;
        worker.onerror = null;
        worker.terminate();
        state.workers.delete(worker);
        const next = spawnWarmer();
        if (next && warmState === state) {
          state.workers.add(next);
          run(next, lane, at + 32);
        } else if (next) {
          next.terminate();
        } else if (warmState === state && state.workers.size === 0) {
          warmState = { kind: 'stopped' };
        }
      }, 250);
      state.timers.add(watch);
      worker.onmessage = ({ data }) => {
        if (warmState !== state) { finish(); return; }
        heard = performance.now();
        if (data >= 0) { at = data; return; }
        finish();
      };
      worker.onerror = () => finish();
      worker.postMessage({ module: compiled, lane, count: laneCount, after });
    };
    initialLanes.forEach((worker, lane) => run(worker, lane));
  }, () => stopWarming());
}
const originOf = url => URL.parse(url)?.origin ?? '';
const isSameOrigin = url => !!location.origin && location.origin !== 'null' && originOf(url) === location.origin;
const loopback = host => ['localhost', '127.0.0.1', '[::1]'].includes(host);
const basic = pw => `Basic ${btoa(String.fromCharCode(...new TextEncoder().encode(`opencode:${pw.trim()}`)))}`;
const authOf = pw => pw?.trim() ? basic(pw) : '';
const isBlockedHttp = base => location.protocol === 'https:' && /^http:\/\//i.test(base) && !loopback(URL.parse(base)?.hostname ?? '');
// Explicit state for pre-started API reads handed off via `window.opencodeStarted`:
// `{ kind: 'idle' } | { kind: 'active', base, auth, controller, map }`.
let firstReads = { kind: 'idle' };
function clearFirstReads() {
  if (firstReads.kind === 'active') {
    firstReads.controller.abort();
    firstReads = { kind: 'idle' };
  }
  delete window.opencodeStarted;
}
// Drop our module reference once Wasm adopts `window.opencodeStarted` so prefetched response
// buffers (up to 32 MiB) can be garbage-collected instead of pinned for the tab's lifetime.
function releaseFirstReads() {
  firstReads = { kind: 'idle' };
}
// The app's first reads (`boot.rs`'s FIRST_READS; keep the session list path in sync with
// `opencode_kit::client::SESSION_INDEX_PATH`, and the `?session=` page size in sync with
// `session_pages::LATEST` in `crates/opencode-runtime/src/machines/pages.rs` and `newest_page`
// in `apps/desktop/src/workspace/lifecycle/launch/boot.rs`). Fired speculatively alongside
// `knockAny()` when the target server is known and reused in `boot()` if auth matches, or
// aborted and discarded cleanly on 401/error.
function startFirstReads(targetServer = server ?? params.get('server'), targetPassword = password) {
  const base = (targetServer ?? '').trim().replace(/\/+$/, '');
  if (!base || isBlockedHttp(base)) return;
  const auth = authOf(targetPassword);
  if (firstReads.kind === 'active' && firstReads.base === base && firstReads.auth === auth && window.opencodeStarted === firstReads.map) {
    return;
  }
  clearFirstReads();
  const controller = new AbortController();
  const fetchCredentials = isSameOrigin(base) ? 'include' : 'same-origin';
  const paths = ['/api/project', '/api/session?parentID=null&archived=false&order=desc&limit=500', '/api/model', '/api/agent', '/api/provider', '/api/session/active', '/api/config'];
  const rawSid = (params.get('session')?.trim() ?? '').replace(/^@session:/, '');
  const sessionPath = /^ses_[A-Za-z0-9_-]+$/.test(rawSid) ? `/api/session/${encodeURIComponent(rawSid)}/message?limit=12&order=desc` : null;
  if (sessionPath) paths.push(sessionPath);
  const map = new Map();
  for (const path of paths) {
    const url = base + path;
    const headers = auth ? { Authorization: auth } : {};
    // Match `Server::read_message_page(..., explicit_open = true)` (`crates/opencode-kit/src/client/http.rs`).
    if (path === sessionPath) headers['X-OpenCode-Capabilities'] = 'experimental-media-uri';
    // Read whole as it comes: `done` holds the answer once it's in, so the app takes it at once
    // (`ureq_web::Started`), usually before its first frame.
    const entry = { auth, done: undefined };
    entry.promise = fetch(url, { headers, credentials: fetchCredentials, signal: controller.signal }).then(async (r) => {
      // Only discard 401/403 while `map` is still speculative (`window.opencodeStarted === map`).
      // Once Wasm has adopted `map`, preserve `{ status, headers, body }` so `ureq_web` observes
      // the real HTTP status instead of turning it into a transient `CONN_FAILED`.
      if ((r.status === 401 || r.status === 403) && window.opencodeStarted === map) {
        map.delete(url);
        throw new Error(`http status: ${r.status}`);
      }
      entry.done = await readBoundedBody(r, url);
      return entry.done;
    });
    // Seen here so one nobody takes up isn't an unhandled rejection; drop failed speculative
    // entries only while `map` is still un-adopted so Wasm re-fetches cleanly.
    entry.promise.catch(() => {
      if (window.opencodeStarted === map) map.delete(url);
    });
    map.set(url, entry);
  }
  firstReads = { kind: 'active', base, auth, controller, map };
  window.opencodeStarted = map;
}
// True once we know this page is hosted directly by an OpenCode server (same-origin `/api/info`
// answered as OpenCode, or auth-challenged), rather than the dev static harness (`web-serve.ts`).
let hostedByServer = false;
// A page that doesn't start says so to its server's log (`POST diag`, `web-serve.ts`): an error
// on the way, or no first frame 45 s after it began, with the words it shows. No address or
// password, as `report`'s. Suppressed quietly when hosted by an OpenCode server or once `diag`
// answers 404/405.
let diagSupported = true;
function postDiag(payload) {
  if (!diagSupported || hostedByServer) return Promise.resolve(false);
  return fetch('diag', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    keepalive: true,
    body: JSON.stringify(payload),
  }).then(response => {
    if (response.status === 404 || response.status === 405) {
      diagSupported = false;
      return false;
    }
    return response.ok;
  }).catch(() => false);
}
const unstarted = (stage, words) => postDiag({ stage, source: String(words ?? '').slice(0, 300), ua: navigator.userAgent, standalone: matchMedia('(display-mode: standalone)').matches || navigator.standalone === true });
async function boot() {
  stage(isPlayground ? 'playground' : 'signedin', isPlayground ? 'preview' : signIn);
  setStatus({ kind: 'loading' });
  let drawn = false;
  document.addEventListener('runepresent', () => { drawn = true; }, { once: true });
  if (!isPlayground) {
    setTimeout(() => { if (!drawn) unstarted('no-frame-45s', status?.textContent ?? ''); }, 45000);
    // Only a head start: reuses an in-flight speculative batch for the same `(server, auth)` or
    // starts one now before messages finish loading.
    try { startFirstReads(); } catch {}
  }
  try {
    // The app's work waits on the network on fibers (JS Promise Integration).
    if (!hasJspi) {
      await messagesReady;
      throw new Error(say('rune.web.needsJspi'));
    }
    // Await the already-running `app.js` + `WebAssembly.instantiate` promise (started at top of
    // module in parallel with `/api/info`), then await `messagesReady` right before `app.start()`
    // reads `window.opencodeInitialLocale` and localized prompts render.
    const { app } = await (wasmReady ?? (async () => {
      const loaded = await (appModule ?? import('./app.js'));
      const wasm = await loaded.default({ module_or_path: module });
      globalThis.__runeWasm = wasm;
      return { app: loaded, wasm };
    })());
    stage('compiled');
    await messagesReady;
    // Terminate any remaining warming workers before Frame 0 begins so background V8 workers
    // never compete with `app.start()` for CPU or linear memory.
    stopWarming();
    // `#shell-skeleton` + "Loading…" stay until the first frame is on screen, then vanish
    // atomically. Then the page offers to stay signed in, once, if this open came with a password;
    // then the preview notice, until its OK is pressed once (suppressed when hosted directly by
    // an OpenCode server).
    const offer = !isPlayground && signIn === 'offer' && !readJson(DECLINED_KEY, []).includes(server) ? { server, password } : null;
    document.addEventListener('runepresent', () => {
      stopWarming();
      setStatus({ kind: 'done' });
      if (isPlayground) {
        document.querySelector('#connect')?.remove();
        document.querySelector('#stay')?.remove();
        document.querySelector('#notice')?.remove();
        return;
      }
      const notice = () => {
        const box = document.querySelector('#notice');
        if (!box) return;
        if (hostedByServer) { box.remove(); return; }
        try { if (localStorage.getItem(NOTICE_KEY)) { box.remove(); return; } } catch {}
        box.style.display = 'block';
        box.querySelector('button').onclick = () => {
          box.remove();
          try { localStorage.setItem(NOTICE_KEY, '1'); } catch {}
        };
      };
      // The page's files on the device, once the first frame is up (`sw.js`).
      navigator.serviceWorker?.register('sw.js', { scope: './' }).catch(() => {});
      if (!offer) { notice(); return; }
      const box = document.querySelector('#stay');
      document.querySelector('#stay-body').textContent = say('rune.web.stay.body', { server: offer.server });
      box.style.display = 'block';
      document.querySelector('#stay-yes').onclick = async () => {
        box.remove();
        await keep(offer.server, offer.password);
        notice();
      };
      document.querySelector('#stay-no').onclick = () => {
        box.remove();
        writeJson(DECLINED_KEY, [...readJson(DECLINED_KEY, []), offer.server]);
        notice();
      };
    }, { once: true });
    app.start(isPlayground ? undefined : (password ?? undefined));
    releaseFirstReads();
    password = null;
  } catch (error) {
    stopWarming();
    clearFirstReads();
    const text = error instanceof Error ? error.message : String(error);
    setStatus({ kind: 'error', text });
    if (!isPlayground) unstarted('start-error', text);
    stage('error', text);
    console.error(error);
  }
}
// The last server this page connected to: its URL only, never the password. An app on a
// phone's Home Screen opens at the manifest's start (no `?server=`), with storage of its own:
// iOS copies a tab's cookies, and nothing else, into one added from it, so the URL is in a
// cookie of the page's folder too.
const SERVER_KEY = 'opencode-rune.server';
const SERVER_COOKIE = 'opencode-rune-server';
const NOTICE_KEY = 'opencode-rune.notice-seen';
// Stay signed in, only when the user says so: the password for a server, on this device, in
// this page's storage and in a cookie of the page's folder, because iOS copies a tab's cookies,
// and nothing else, into a Home Screen app added from it, which then opens signed in. The cookie
// is renewed on each open (Safari keeps a script's cookie for 7 days). Sign out (Settings ›
// Server) and a password the server turns down remove it. Where the browser has a password
// store a page can offer to (`PasswordCredential`: Chrome, Edge, Android) it's offered there
// too, so its own autofill has it, but never relied on: `store()` resolves whether or not the
// user saved it, and a silent `get()` answers nothing without the browser's auto sign-in.
const SIGNIN_KEY = 'opencode-rune.signin';
const DECLINED_KEY = 'opencode-rune.signin-declined';
const AUTH_HINT_KEY = 'opencode-rune.auth-origins';
const MAX_AUTH_HINTS = 32;
const COOKIE = 'opencode-rune-signin';
const folder = location.pathname.replace(/[^/]*$/, '');
const credentials = 'PasswordCredential' in window && !!navigator.credentials;
const readJson = (key, fallback) => { try { return JSON.parse(localStorage.getItem(key) ?? 'null') ?? fallback; } catch { return fallback; } };
const writeJson = (key, value) => { try { localStorage.setItem(key, JSON.stringify(value)); } catch {} };
const authOriginKey = at => originOf(at) || (at ?? '').trim().replace(/\/+$/, '');
function readHintList(getStore) {
  try {
    const list = JSON.parse(getStore().getItem(AUTH_HINT_KEY) ?? 'null');
    return Array.isArray(list) ? list.filter(v => typeof v === 'string' && v.length > 0) : [];
  } catch {
    return [];
  }
}
function writeHintList(getStore, list) {
  try {
    const store = getStore();
    if (list.length) store.setItem(AUTH_HINT_KEY, JSON.stringify(list.slice(-MAX_AUTH_HINTS)));
    else store.removeItem(AUTH_HINT_KEY);
  } catch {}
}
function authHinted(at) {
  const key = authOriginKey(at);
  if (!key) return false;
  return readHintList(() => sessionStorage).includes(key) || readHintList(() => localStorage).includes(key);
}
function setAuthHint(at, required) {
  const key = authOriginKey(at);
  if (!key) return;
  for (const getStore of [() => sessionStorage, () => localStorage]) {
    const list = readHintList(getStore).filter(v => v !== key);
    if (required) list.push(key);
    writeHintList(getStore, list);
  }
}
function readCookie(name) {
  const found = document.cookie.match(new RegExp(`(?:^|; )${name}=([^;]*)`));
  return found ? decodeURIComponent(found[1]) : null;
}
// `null` removes it.
function writeCookie(name, value) {
  const secure = location.protocol === 'https:' ? '; Secure' : '';
  document.cookie = `${name}=${value === null ? '' : encodeURIComponent(value)}; Path=${folder}; Max-Age=${value === null ? 0 : 34560000}; SameSite=Strict${secure}`;
}
function cookieKept() {
  try { return JSON.parse(readCookie(COOKIE) ?? '{}') ?? {}; } catch { return {}; }
}
const setCookie = kept => writeCookie(COOKIE, Object.keys(kept).length ? JSON.stringify(kept) : null);
async function keptPassword(server, { allowSilent = false } = {}) {
  const page = readJson(SIGNIN_KEY, {});
  // A Home Screen app's first open: nothing in its own storage, the cookie copied from Safari.
  const kept = (page[server] ?? cookieKept()[server] ?? null)?.trim() || null;
  if (kept) {
    writeJson(SIGNIN_KEY, { ...page, [server]: kept });
    setCookie({ ...cookieKept(), [server]: kept });
    return kept;
  }
  // Skip `navigator.credentials.get()` IPC (`15-80 ms` on Chromium/Android) on the initial
  // unauthenticated probe unless storage indicates this origin previously required auth, or the
  // caller is immediately handling a `401`/`403` challenge (`allowSilent`).
  if (!credentials || (!allowSilent && !authHinted(server))) return null;
  const found = await navigator.credentials.get({ password: true, mediation: 'silent' }).catch(() => null);
  return found?.id === 'opencode' && found.name === server ? (found.password?.trim() || null) : null;
}
async function keep(server, pw) {
  writeJson(SIGNIN_KEY, { ...readJson(SIGNIN_KEY, {}), [server]: pw });
  setCookie({ ...cookieKept(), [server]: pw });
  setAuthHint(server, true);
  if (credentials) await navigator.credentials.store(new PasswordCredential({ id: 'opencode', password: pw, name: server })).catch(() => {});
}
async function forget(server) {
  const page = readJson(SIGNIN_KEY, {});
  delete page[server];
  writeJson(SIGNIN_KEY, page);
  const cookie = cookieKept();
  delete cookie[server];
  setCookie(cookie);
  setAuthHint(server, false);
  if (credentials) await navigator.credentials.preventSilentAccess().catch(() => {});
}
const remembered = () => { try { return localStorage.getItem(SERVER_KEY) ?? readCookie(SERVER_COOKIE); } catch { return readCookie(SERVER_COOKIE); } };
const hostOf = at => at.trim().replace(/^https?:\/\//, '').replace(/\/.*$/, '');
// What the server says to this credential: 'ok' (an OpenCode server's `/api/info`: 200 JSON with
// its version), 'password' (401/403: it wants one, or another), 'notServer' (the address answers,
// but not as an OpenCode server), 'insecure' (this page is on https and the server's address is
// http, which the browser won't let a page call) or 'unreachable'. What the last answer looked
// like stays for `report`.
let lastKnock = null;
async function knock(server, pw) {
  const base = server.trim().replace(/\/+$/, '');
  lastKnock = { status: 0, challenge: false, bodyTag: '' };
  if (isBlockedHttp(base)) return 'insecure';
  try {
    const response = await fetch(`${base}/api/info`, {
      headers: pw?.trim() ? { Authorization: basic(pw) } : {},
      credentials: isSameOrigin(base) ? 'include' : 'same-origin',
      cache: 'no-store',
    });
    lastKnock = { status: response.status, challenge: response.headers.has('www-authenticate'), bodyTag: '' };
    if (response.status === 401 || response.status === 403) {
      lastKnock.bodyTag = await response.json().then(b => String(b?._tag ?? ''), () => 'not-json');
      return 'password';
    }
    // Official `packages/server/src/process.ts:223-226, 244-258` returns 503 while starting or
    // stopping (and proxies return 502/504 during restarts): treat as unreachable so `open()`
    // proceeds into the app's retry loop instead of rejecting as `'notServer'`.
    if (response.status === 502 || response.status === 503 || response.status === 504) return 'unreachable';
    if (!response.ok) return 'notServer';
    const contentType = response.headers.get('content-type') ?? '';
    if (contentType && !/\bjson\b/i.test(contentType)) return 'notServer';
    const info = await response.json().catch(() => null);
    return info && typeof info === 'object' && !Array.isArray(info) && typeof info.version === 'string' && info.version.length > 0 ? 'ok' : 'notServer';
  } catch {
    return 'unreachable';
  }
}
// Why the form asks again, for an answer that isn't 'ok' or 'password'.
const problem = answer => say({ unreachable: 'rune.web.connect.unreachable', notServer: 'rune.web.connect.notServer', insecure: 'rune.web.connect.insecure' }[answer]);
// A pasted password often comes with quotes, spaces, a line break or invisible characters
// around or inside it, or with its hyphens turned into dashes by the app it was copied from: the
// password as given is tried first, then without them. A server that turns both down but
// answers with no password at all (the browser's own sign-in to it, or the server's session
// cookie) is used as it is.
const tidy = pw => pw.replace(/\u2014/g, '--').replace(/[\u2010-\u2013\u2212]/g, '-').replace(/[\s\u00A0\u200B-\u200D\u2060\uFEFF]/g, '').replace(/^["'\u2018\u2019\u201C\u201D`]+|["'\u2018\u2019\u201C\u201D`]+$/g, '');
async function knockAny(server, pw) {
  const first = await knock(server, pw);
  if (first !== 'password' || !pw) return { answer: first, pw };
  if (tidy(pw) !== pw.trim() && await knock(server, tidy(pw)) === 'ok') return { answer: 'ok', pw: tidy(pw) };
  const seen = lastKnock;
  if (await knock(server, null) === 'ok') return { answer: 'ok', pw: null };
  lastKnock = seen;
  return { answer: first, pw };
}
async function knockWithStoredAuth(at, { recoverOnUnreachable = false } = {}) {
  const fromUrl = password?.trim() || null;
  const triedSilent = !fromUrl && credentials && authHinted(at);
  let kept = fromUrl ? null : await keptPassword(at);
  let given = fromUrl ?? kept;
  try { startFirstReads(at, given); } catch {}
  let result = await knockAny(at, given);
  // If we fast-pathed past `credentials.get()` IPC and the server challenged (`401`/`403`),
  // record the auth hint and try silent browser credentials once before showing `#connect`.
  if (result.answer === 'password' && !given) {
    setAuthHint(at, true);
    if (credentials && !triedSilent) {
      clearFirstReads();
      const silent = await keptPassword(at, { allowSilent: true });
      if (silent) {
        kept = silent;
        given = silent;
        try { startFirstReads(at, given); } catch {}
        result = await knockAny(at, given);
      }
    }
  } else if (result.answer === 'password') {
    setAuthHint(at, true);
  } else if (result.answer === 'ok' && !result.pw?.trim()) {
    setAuthHint(at, false);
  } else if (recoverOnUnreachable && result.answer === 'unreachable' && !given && credentials && !triedSilent) {
    // Transient `503`/`502`/`504` (server restarting) or brief disconnect before Wasm starts:
    // check the browser password store once so Wasm's reconnect loop keeps any saved credential.
    const silent = await keptPassword(at, { allowSilent: true });
    if (silent) {
      kept = silent;
      result = { answer: result.answer, pw: silent };
    }
  }
  const nextPassword = result.pw?.trim() || null;
  if (result.answer !== 'ok' || authOf(nextPassword) !== authOf(given)) clearFirstReads();
  return { result, given, kept, nextPassword };
}
// Which server turned the password down, and how long the password it was sent was, so a wrong
// server or a partial paste shows.
const refused = (server, pw) => say('rune.web.connect.refused', { host: hostOf(server), count: String([...pw.trim()].length) });
// What a refused sign-in looked like, for the page's server log (`POST diag`, `web-serve.ts`):
// never the password, nor anything made from it but its length.
async function report(stage, server, pw, source) {
  if (!diagSupported || hostedByServer) return;
  const seen = lastKnock ?? {};
  const bare = await knock(server, null);
  const body = { stage, source, host: hostOf(server), status: seen.status ?? 0, bodyTag: seen.bodyTag ?? '', challenge: !!seen.challenge, length: [...(pw ?? '').trim()].length, tidied: !!pw && tidy(pw) !== pw.trim(), bare, ua: navigator.userAgent, standalone: matchMedia('(display-mode: standalone)').matches || navigator.standalone === true };
  postDiag(body);
}
// How this open signed in: 'offer' (with a password typed or in the address: the page offers to
// keep it), 'kept' (with the one kept on the device) or 'none'.
let signIn = 'none';
let server = isPlayground ? null : (params.get('server') ?? remembered());
// Settings › Server › Sign out (the app calls it): the kept password goes, and the page asks again.
window.opencodeSignOut = async () => {
  if (server) await forget(server);
  location.replace(server ? `${folder}?server=${encodeURIComponent(server)}` : folder);
};
// Remembered only once it answered, so a mistyped address never becomes the next start.
function connect(next, answered) {
  server = next;
  if (isSameOrigin(next)) hostedByServer = true;
  params.set('server', next);
  history.replaceState(null, '', `${location.pathname}?${params}`);
  if (answered) {
    try { localStorage.setItem(SERVER_KEY, next); } catch {}
    writeCookie(SERVER_COOKIE, next);
  }
  boot();
}
// When neither `?server=` nor a saved server is present, probe `location.origin` with cookie
// credentials (`opencode serve` / `opencode pair` after `/auth/connect/<code>`). If it answers
// 200 JSON as an OpenCode server, auto-connect seamlessly; otherwise fall back to the form.
async function probeSameOrigin() {
  const origin = location.origin;
  if (!origin || origin === 'null') {
    ask(null, null, 'no server');
    return;
  }
  const { result, given, kept, nextPassword } = await knockWithStoredAuth(origin);
  if (result.answer === 'ok') {
    hostedByServer = true;
    password = nextPassword;
    signIn = kept && password === kept ? 'kept' : password ? 'offer' : 'none';
    connect(origin, true);
    return;
  }
  if (result.answer === 'password') {
    hostedByServer = true;
    if (given) report('open', origin, given, kept ? 'kept' : 'address');
    if (kept) await forget(origin);
    ask(origin, given ? () => refused(origin, given) : () => say('rune.web.connect.needsPassword'), given ? (kept ? 'kept password refused' : 'password in the address refused') : 'needs a password');
    return;
  }
  ask(null, null, 'no server');
}
// Asks for a server URL and password (offering the page's origin when not on loopback), and
// starts without reloading so the password never enters an address. A server that wants a
// password and has none is asked for one here, before the app starts.
// `error` says why it asks: a function of the page's messages, which may not be in yet.
async function ask(at, error, why) {
  await messagesReady;
  setStatus({ kind: 'idle' });
  document.documentElement.dataset.connect = '1';
  const form = document.querySelector('#connect');
  const url = document.querySelector('#server');
  const field = document.querySelector('#password');
  const message = document.querySelector('#connect-error');
  const local = ['localhost', '127.0.0.1', '[::1]'].includes(location.hostname);
  url.value = at ?? (local ? '' : location.origin);
  const useOrigin = document.querySelector('#use-origin');
  useOrigin.onclick = () => {
    url.value = location.origin;
    useOrigin.hidden = true;
    form.requestSubmit();
  };
  // An http address of this page's own host, which an https page can't call: its https
  // address is one tap away.
  const offerOrigin = address => {
    const same = location.protocol === 'https:' && /^http:\/\//i.test(address ?? '') && URL.parse(address)?.hostname === location.hostname;
    useOrigin.hidden = !same;
    if (same) useOrigin.textContent = say('rune.web.connect.useOrigin', { origin: location.origin });
  };
  offerOrigin(at);
  message.textContent = error ? error() : '';
  message.style.display = error ? 'block' : 'none';
  form.style.display = 'block';
  stage('form', why);
  (url.value ? field : url).focus();
  let submitSeq = 0;
  let connected = false;
  form.onsubmit = async event => {
    event.preventDefault();
    if (connected) return;
    const seq = ++submitSeq;
    const next = url.value.trim();
    const typed = field.value.trim() || null;
    try { startFirstReads(next, typed); } catch {}
    const result = await knockAny(next, typed);
    if (connected || seq !== submitSeq) return;
    const nextPassword = result.pw?.trim() || null;
    if (result.answer !== 'ok' || authOf(nextPassword) !== authOf(typed)) clearFirstReads();
    if (isSameOrigin(next) && (result.answer === 'ok' || result.answer === 'password')) hostedByServer = true;
    if (result.answer !== 'ok') {
      if (result.answer === 'password') setAuthHint(next, true);
      if (result.answer === 'password' && typed) report('form', next, typed, 'form');
      stage('form', `refused: ${result.answer}${typed ? `, ${typed.length} characters` : ''}`);
      message.textContent = result.answer !== 'password' ? problem(result.answer) : typed ? refused(next, typed) : say('rune.web.connect.needsPassword');
      message.style.display = 'block';
      offerOrigin(next);
      (result.answer === 'password' ? field : url).focus();
      return;
    }
    setAuthHint(next, !!nextPassword);
    connected = true;
    password = nextPassword;
    signIn = password ? 'offer' : 'none';
    form.remove();
    delete document.documentElement.dataset.connect;
    window.scrollTo(0, 0);
    connect(next, true);
  };
}
// An address that came with its password, a server with none, or one whose password is kept
// here starts at once; one that turns the credential down asks for its password first (and a
// kept one it turned down is forgotten). A server that doesn't answer starts too: the app says
// it can't reach it, and keeps trying.
async function open(at) {
  const { result, given, kept, nextPassword } = await knockWithStoredAuth(at, { recoverOnUnreachable: true });
  if (isSameOrigin(at) && (result.answer === 'ok' || result.answer === 'password')) hostedByServer = true;
  if (result.answer === 'password') {
    if (given) report('open', at, given, kept ? 'kept' : 'address');
    if (kept) await forget(at);
    ask(at, given ? () => refused(at, given) : () => say('rune.web.connect.needsPassword'), given ? (kept ? 'kept password refused' : 'password in the address refused') : 'needs a password');
    return;
  }
  // An address that isn't an OpenCode server, or that this page may not call, never starts the app.
  if (result.answer === 'notServer' || result.answer === 'insecure') {
    ask(at, () => problem(result.answer), result.answer);
    return;
  }
  password = nextPassword;
  signIn = kept && password === kept ? 'kept' : password ? 'offer' : 'none';
  connect(at, result.answer === 'ok');
}
if (!needsSlash) {
  if (!hasJspi) {
    messagesReady.then(() => {
      const text = say('rune.web.needsJspi');
      setStatus({ kind: 'error', key: 'rune.web.needsJspi', text });
      if (!isPlayground) unstarted('start-error', text);
      stage('error', text);
    });
  } else if (isPlayground) {
    boot();
  } else if (server) {
    open(server);
  } else {
    probeSameOrigin();
  }
}
