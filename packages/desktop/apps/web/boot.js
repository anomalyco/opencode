import {
  applyInitialAppearance,
  createOfflineController,
  createStatusController,
  installPanicRecovery,
} from './boot-ui.js';
import { createSwController, isWasmMismatchError } from './boot-sw.js';
import {
  authOf,
  decodeAuthToken,
  extractHashAuth,
  hostOf,
  isBlockedHttp,
  isRetryableReason,
  isSameOrigin,
  normalizeServerBase,
  serverKey,
} from './boot-pairing.js';
import {
  DECLINED_KEY,
  NOTICE_KEY,
  SERVER_KEY,
  authHinted,
  clearPendingCandidate,
  createAuthRuntime,
  forgetRememberedServer,
  keep,
  promoteVerifiedToken,
  readJson,
  readKeptSync,
  remembered,
  revokeRejectedCredential,
  signInKind,
  writeJson,
} from './boot-auth.js';

// Every URL in the page is relative to the page, so it runs wherever it's mounted (`/rune/` behind
// a proxy that strips it). Redirect bare mount paths synchronously at top-of-module before kicking
// off any Wasm, module, locale, or API fetches on the doomed pre-redirect document.
const needsSlash = !/\/$|\.html$/.test(location.pathname);
if (needsSlash) location.replace(`${location.pathname}/${location.search}${location.hash}`);

const PAGE = JSON.parse(document.querySelector('#page')?.textContent ?? '{}');
const isPlayground = PAGE.playground === true;
let messages = PAGE.en ?? {};
const say = (key, vars = {}) => (messages[key] ?? PAGE.en?.[key] ?? key).replace(/\{\{(\w+)\}\}/g, (_, name) => vars[name] ?? '');
const statusEl = document.querySelector('#status');
const skeletonEl = document.querySelector('#shell-skeleton');
const params = new URLSearchParams(location.search);

if (!needsSlash) applyInitialAppearance(params, isPlayground);

// Check JSPI before fetching `app_bg.wasm` so unsupported browsers never waste bandwidth on a
// module they cannot run.
const hasJspi = typeof WebAssembly === 'object' && typeof WebAssembly.Suspending === 'function';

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

// Explicit locale catalog state machine:
// `idle | loading | fallback | retrying | loaded`.
let localeState = { kind: 'idle', id: initialLocale, promise: Promise.resolve() };
const isLocaleReady = () => localeState.kind === 'loaded' || localeState.kind === 'fallback' || localeState.kind === 'retrying';

const { setStatus, refreshStatus } = createStatusController({
  status: statusEl,
  skeleton: skeletonEl,
  say,
  isLocaleReady,
});

function stepLocale(state, event) {
  switch (event.type) {
    case 'start':
      if (state.kind !== 'idle') return { state, effects: [] };
      if (event.needsSlash) {
        return { state: { kind: 'loaded', id: state.id, promise: event.donePromise }, effects: [] };
      }
      if (state.id === 'en') {
        return {
          state: { kind: 'loaded', id: state.id, promise: event.donePromise },
          effects: [{ type: 'applyDocumentMeta', id: state.id }, { type: 'applyMessages' }, { type: 'refreshStatus' }],
        };
      }
      return {
        state: { kind: 'loading', id: state.id, promise: event.promise, resolve: event.resolve },
        effects: [{ type: 'applyDocumentMeta', id: state.id }, { type: 'fetchCatalog', id: state.id }],
      };
    case 'fetchSucceeded':
      if (state.kind !== 'loading' && state.kind !== 'retrying') return { state, effects: [] };
      return {
        state: { kind: 'loaded', id: state.id, promise: state.promise },
        effects: [
          { type: 'installCatalog', id: state.id, raw: event.raw, parsed: event.parsed },
          { type: 'applyMessages' },
          ...(state.kind === 'loading' ? [{ type: 'refreshStatus' }] : []),
          { type: 'resolveWaiter', resolve: state.resolve },
        ],
      };
    case 'fetchFailed':
      if (state.kind !== 'loading' && state.kind !== 'retrying') return { state, effects: [] };
      return {
        state: { kind: 'fallback', id: state.id, promise: state.promise },
        effects: [
          ...(state.kind === 'loading' ? [{ type: 'applyMessages' }, { type: 'refreshStatus' }] : []),
          { type: 'resolveWaiter', resolve: state.resolve },
        ],
      };
    case 'retry':
      if (state.kind !== 'fallback') return { state, effects: [] };
      return {
        state: { kind: 'retrying', id: state.id, promise: event.promise, resolve: event.resolve },
        effects: [{ type: 'fetchCatalog', id: state.id }],
      };
    default:
      return { state, effects: [] };
  }
}

function dispatchLocale(event) {
  const { state, effects } = stepLocale(localeState, event);
  localeState = state;
  for (const effect of effects) {
    if (effect.type === 'applyDocumentMeta') {
      const meta = (PAGE.locales ?? []).find(([k]) => k === effect.id);
      document.documentElement.lang = meta?.[1] ?? effect.id;
      document.documentElement.dir = meta?.[2] ? 'rtl' : 'ltr';
    } else if (effect.type === 'installCatalog') {
      window.opencodeInitialLocale = [effect.id, effect.raw];
      messages = effect.parsed;
    } else if (effect.type === 'applyMessages') {
      for (const el of document.querySelectorAll('[data-say]')) el.textContent = say(el.dataset.say);
    } else if (effect.type === 'refreshStatus') {
      refreshStatus();
    } else if (effect.type === 'resolveWaiter') {
      effect.resolve?.();
    } else if (effect.type === 'fetchCatalog') {
      fetch(`i18n/${effect.id}.json`, { credentials: 'omit' })
        .then(async response => {
          if (!response.ok) { dispatchLocale({ type: 'fetchFailed' }); return; }
          const raw = await response.text();
          const parsed = JSON.parse(raw);
          dispatchLocale({ type: 'fetchSucceeded', raw, parsed });
        })
        .catch(() => dispatchLocale({ type: 'fetchFailed' }));
    }
  }
}

let resolveInitialMessages = null;
const initialMessagesPromise = new Promise(resolve => { resolveInitialMessages = resolve; });
dispatchLocale({
  type: 'start',
  needsSlash,
  donePromise: Promise.resolve(),
  promise: initialMessagesPromise,
  resolve: resolveInitialMessages,
});
const messagesReady = localeState.promise;

if (!needsSlash) {
  setStatus(hasJspi ? { kind: 'loading' } : { kind: 'error', key: 'rune.web.needsJspi', text: say('rune.web.needsJspi') });
}

function retryLocaleIfNeeded() {
  if (localeState.kind !== 'fallback') return;
  let resolveRetry = null;
  const retryPromise = new Promise(resolve => { resolveRetry = resolve; });
  dispatchLocale({ type: 'retry', promise: retryPromise, resolve: resolveRetry });
}

const stages = window.runeStages = [];
const stage = (name, value = '') => {
  const entry = { name, value: String(value).slice(0, 200), at: Math.round(performance.now()) };
  stages.push(entry);
  document.dispatchEvent(new CustomEvent('runestage', { detail: entry }));
};
if (!needsSlash && params.has('check')) import('./check.js').then(check => check.start({ say, ready: messagesReady })).catch(error => console.error(error));

// Strip `#pair=<code>`, `#token=<tok>`, `?password=`, and `?auth_token=` immediately before
// anything loads or `app.start()` runs so `browser_history.rs` never preserves secrets in the URL.
const hashAuth = !needsSlash
  ? extractHashAuth(location.hash)
  : { pairCode: null, hashToken: null, cleanHash: location.hash, stripped: false };
let pendingPairCode = hashAuth.pairCode;
const rawPassword = params.get('password');
const rawAuthToken = params.get('auth_token');
const hasUrlCredential = hashAuth.hashToken !== null || rawPassword !== null || rawAuthToken !== null;
const rawCredential = hashAuth.hashToken !== null
  ? hashAuth.hashToken
  : rawPassword !== null
    ? rawPassword
    : decodeAuthToken(rawAuthToken);
let password = rawCredential?.trim() || null;
if (!needsSlash && (rawPassword !== null || rawAuthToken !== null || hashAuth.stripped)) {
  params.delete('password');
  params.delete('auth_token');
  const q = params.toString();
  history.replaceState(null, '', location.pathname + (q ? `?${q}` : '') + hashAuth.cleanHash);
}

const wasmUrl = new URL(PAGE.build ? `app_bg.wasm?v=${PAGE.build}` : 'app_bg.wasm', import.meta.url);
// Keep browser default credentials mode ('same-origin') to match `<link rel="preload" crossorigin>`
// so the byte-0 Wasm preload is reused without a duplicate download.
const download = url => fetch(url);
const OFFLINE_RELOAD_KEY = 'opencode-rune.offline-module-reload';
let noFrameTimer = null;

function canReloadForPoisonedModule() {
  if (!navigator.onLine) return false;
  try { return !sessionStorage.getItem(OFFLINE_RELOAD_KEY); } catch { return false; }
}
function writePoisonedReloadGuard() {
  try { sessionStorage.setItem(OFFLINE_RELOAD_KEY, '1'); return true; } catch { return false; }
}
function performPoisonedModuleReload() {
  if (noFrameTimer !== null) { clearTimeout(noFrameTimer); noFrameTimer = null; }
  location.reload();
}
function clearOfflineReloadGuard() {
  try { sessionStorage.removeItem(OFFLINE_RELOAD_KEY); } catch {}
}

// Explicit Wasm load & offline recovery state machine:
// `idle | retryingOffline | loading | loadingRetry | ready | failed(cause) | failedRetry(cause) | requestingPoisonedReload | reloading`.
let wasmLoadSeq = 0;
let wasmState = { kind: 'idle', appModule: null };
const isLoadingWasm = state => state.kind === 'loading' || state.kind === 'loadingRetry';
const isFailedWasm = state => state.kind === 'failed' || state.kind === 'failedRetry';
function classifyWasmFailure({ stage: failStage, failedOnline, online, isMismatch }) {
  const offline = !online || !failedOnline;
  if (failStage === 'module' && offline) return 'offlinePoisoned';
  if (offline) return 'offline';
  if (isMismatch) return 'wasmMismatch';
  return 'fatal';
}
function unpackWasmFailure(caught) {
  if (caught && typeof caught === 'object' && 'error' in caught && 'stage' in caught) {
    return { error: caught.error, stage: caught.stage, failedOnline: !!caught.online };
  }
  return { error: caught, stage: 'init', failedOnline: navigator.onLine };
}
function stepWasmLoad(state, event) {
  switch (event.type) {
    case 'startEager': {
      if (state.kind !== 'idle') return { state, effects: [] };
      const next = {
        kind: 'loading',
        attemptId: event.attemptId,
        appModule: state.appModule ?? null,
        moduleStatus: 'pending',
        compiled: null,
        ready: null,
      };
      return { state: next, effects: [{ type: 'startLoad', attemptId: event.attemptId, appModule: next.appModule }] };
    }
    case 'ensureBootLoad': {
      if (isLoadingWasm(state) || state.kind === 'ready' || state.kind === 'reloading' || state.kind === 'requestingPoisonedReload') {
        return { state, effects: [] };
      }
      if (isFailedWasm(state)) {
        if (state.cause === 'offlinePoisoned' && event.online && event.canReloadPoisoned) {
          return {
            state: {
              kind: 'requestingPoisonedReload',
              origin: 'ensureBoot',
              attemptId: event.attemptId,
              appModule: state.appModule ?? null,
              error: state.error,
              failedKind: state.kind,
            },
            effects: [{ type: 'writePoisonedReloadGuard' }],
          };
        }
        if (state.cause === 'wasmMismatch') {
          return {
            state,
            effects: [event.online && !event.isPlayground
              ? { type: 'recoverWasmMismatch', error: state.error }
              : { type: 'showFatalError', error: state.error }],
          };
        }
        if (event.online) {
          const next = {
            kind: 'loadingRetry',
            attemptId: event.attemptId,
            appModule: state.appModule ?? null,
            moduleStatus: 'pending',
            compiled: null,
            ready: null,
          };
          return { state: next, effects: [{ type: 'startLoad', attemptId: event.attemptId, appModule: next.appModule }] };
        }
        return { state, effects: [{ type: 'showOffline', error: state.error }] };
      }
      const next = {
        kind: state.kind === 'retryingOffline' ? 'loadingRetry' : 'loading',
        attemptId: event.attemptId,
        appModule: state.appModule ?? null,
        moduleStatus: 'pending',
        compiled: null,
        ready: null,
      };
      return { state: next, effects: [{ type: 'startLoad', attemptId: event.attemptId, appModule: next.appModule }] };
    }
    case 'attachPromises': {
      if (!isLoadingWasm(state) || state.attemptId !== event.attemptId) return { state, effects: [] };
      return { state: { ...state, compiled: event.compiled, ready: event.ready }, effects: [] };
    }
    case 'loadSettledOk': {
      if (!isLoadingWasm(state) || state.attemptId !== event.attemptId) return { state, effects: [] };
      return {
        state: { kind: 'ready', attemptId: state.attemptId, appModule: event.appModule, compiled: state.compiled, ready: state.ready },
        effects: [{ type: 'clearOfflineReloadGuard' }],
      };
    }
    case 'loadSettledErr': {
      if (!isLoadingWasm(state) || state.attemptId !== event.attemptId) return { state, effects: [] };
      const effectiveStage = state.moduleStatus === 'offlineFailed' ? 'module' : event.stage;
      const cause = classifyWasmFailure({ ...event, stage: effectiveStage });
      const kind = state.kind === 'loadingRetry' ? 'failedRetry' : 'failed';
      return {
        state: { kind, attemptId: state.attemptId, appModule: state.appModule ?? null, error: event.error, cause },
        effects: [],
      };
    }
    case 'moduleImportFailed': {
      if (isLoadingWasm(state) && state.attemptId === event.attemptId && !event.online) {
        return { state: { ...state, moduleStatus: 'offlineFailed' }, effects: [] };
      }
      if (isFailedWasm(state) && state.attemptId === event.attemptId && state.cause === 'offline' && !event.online) {
        return { state: { ...state, cause: 'offlinePoisoned' }, effects: [] };
      }
      return { state, effects: [] };
    }
    case 'bootLoadFailed': {
      if (state.kind === 'reloading' || state.kind === 'requestingPoisonedReload') return { state, effects: [] };
      if ('attemptId' in state && state.attemptId !== event.attemptId) {
        return { state, effects: [] };
      }
      const isRetry = state.kind === 'loadingRetry' || state.kind === 'failedRetry';
      const effectiveStage = isLoadingWasm(state) && state.moduleStatus === 'offlineFailed' ? 'module' : event.stage;
      const cause = isFailedWasm(state)
        ? (!event.online && state.cause === 'fatal' ? 'offline' : state.cause)
        : classifyWasmFailure({ ...event, stage: effectiveStage });
      const appModule = state.appModule ?? null;
      const nextFailedKind = isRetry ? 'failedRetry' : 'failed';
      if (cause === 'offlinePoisoned' && event.online && event.canReloadPoisoned) {
        return {
          state: {
            kind: 'requestingPoisonedReload',
            origin: 'bootFailed',
            attemptId: event.attemptId,
            appModule,
            error: event.error,
            failedKind: nextFailedKind,
          },
          effects: [{ type: 'writePoisonedReloadGuard' }],
        };
      }
      if ((cause === 'offline' || cause === 'offlinePoisoned') && event.online && !isRetry) {
        return {
          state: { kind: 'retryingOffline', appModule },
          effects: [{ type: 'retryOfflineBoot' }],
        };
      }
      if (cause === 'offline' || cause === 'offlinePoisoned') {
        return {
          state: { kind: nextFailedKind, attemptId: event.attemptId, appModule, error: event.error, cause },
          effects: [{ type: 'showOffline', error: event.error }],
        };
      }
      if (cause === 'wasmMismatch' && event.online && !event.isPlayground) {
        return {
          state: { kind: nextFailedKind, attemptId: event.attemptId, appModule, error: event.error, cause },
          effects: [{ type: 'recoverWasmMismatch', error: event.error }],
        };
      }
      return {
        state: { kind: nextFailedKind, attemptId: event.attemptId, appModule, error: event.error, cause },
        effects: [{ type: 'showFatalError', error: event.error }],
      };
    }
    case 'retryFromOffline': {
      if (isFailedWasm(state) && state.cause === 'offlinePoisoned' && event.online && event.canReloadPoisoned) {
        return {
          state: {
            kind: 'requestingPoisonedReload',
            origin: 'retryFromOffline',
            attemptId: state.attemptId,
            appModule: state.appModule ?? null,
            error: state.error,
            failedKind: state.kind,
          },
          effects: [{ type: 'writePoisonedReloadGuard' }],
        };
      }
      return {
        state: { kind: 'idle', appModule: state.appModule ?? null },
        effects: [{ type: 'retryBoot' }],
      };
    }
    case 'poisonedReloadGuardResult': {
      if (state.kind !== 'requestingPoisonedReload') return { state, effects: [] };
      if (event.written) {
        return { state: { kind: 'reloading' }, effects: [{ type: 'reloadForPoisonedModule' }] };
      }
      // Guard write failed (for example sessionStorage quota); never enter reloading.
      // Continue a bounded load retry or restore an actionable offline error state.
      if (state.origin === 'ensureBoot') {
        const next = {
          kind: 'loadingRetry',
          attemptId: state.attemptId,
          appModule: state.appModule ?? null,
          moduleStatus: 'pending',
          compiled: null,
          ready: null,
        };
        return { state: next, effects: [{ type: 'startLoad', attemptId: state.attemptId, appModule: next.appModule }] };
      }
      if (state.origin === 'bootFailed') {
        if (state.failedKind === 'failed') {
          return {
            state: { kind: 'retryingOffline', appModule: state.appModule ?? null },
            effects: [{ type: 'retryOfflineBoot' }],
          };
        }
        return {
          state: { kind: 'failedRetry', attemptId: state.attemptId, appModule: state.appModule ?? null, error: state.error, cause: 'offlinePoisoned' },
          effects: [{ type: 'showOffline', error: state.error }],
        };
      }
      return {
        state: { kind: 'idle', appModule: state.appModule ?? null },
        effects: [{ type: 'retryBoot' }],
      };
    }
    default:
      return { state, effects: [] };
  }
}

function startWasmPromises(attemptId, cachedAppModule) {
  const fetched = download(wasmUrl);
  const appModule = cachedAppModule
    ? Promise.resolve(cachedAppModule)
    : import('./app.js').catch(error => {
        throw { stage: 'module', online: navigator.onLine, error };
      });
  appModule.catch(() => {
    dispatchWasmLoad({ type: 'moduleImportFailed', attemptId, online: navigator.onLine });
  });
  const compiled = (typeof WebAssembly.compileStreaming === 'function'
    ? WebAssembly.compileStreaming(fetched).catch(error => {
        if (!navigator.onLine) throw { stage: 'wasm', online: false, error };
        return download(wasmUrl);
      })
    : fetched
  ).catch(error => {
    if (error && typeof error === 'object' && 'stage' in error) throw error;
    throw { stage: 'wasm', online: navigator.onLine, error };
  });
  const ready = Promise.all([appModule, compiled])
    .then(async ([app, mod]) => {
      const wasm = await app.default({ module_or_path: mod });
      globalThis.__runeWasm = wasm;
      return { app, wasm };
    })
    .catch(caught => {
      if (caught && typeof caught === 'object' && 'stage' in caught) throw caught;
      throw { stage: 'init', online: navigator.onLine, error: caught };
    });
  ready.then(
    ({ app }) => {
      dispatchWasmLoad({ type: 'loadSettledOk', attemptId, appModule: app });
    },
    (caught) => {
      const failure = unpackWasmFailure(caught);
      dispatchWasmLoad({
        type: 'loadSettledErr',
        attemptId,
        error: failure.error,
        stage: failure.stage,
        failedOnline: failure.failedOnline,
        online: navigator.onLine,
        isMismatch: isWasmMismatchError(failure.error),
      });
    },
  );
  return { attemptId, compiled, ready };
}

function dispatchWasmLoad(event) {
  const { state, effects } = stepWasmLoad(wasmState, event);
  wasmState = state;
  const out = [];
  for (const effect of effects) {
    if (effect.type === 'startLoad') {
      const { compiled, ready } = startWasmPromises(effect.attemptId, effect.appModule);
      dispatchWasmLoad({ type: 'attachPromises', attemptId: effect.attemptId, compiled, ready });
      out.push(effect);
    } else if (effect.type === 'writePoisonedReloadGuard') {
      const written = writePoisonedReloadGuard();
      out.push(...dispatchWasmLoad({ type: 'poisonedReloadGuardResult', written }));
    } else if (effect.type === 'clearOfflineReloadGuard') {
      clearOfflineReloadGuard();
      out.push(effect);
    } else if (effect.type === 'reloadForPoisonedModule') {
      performPoisonedModuleReload();
      out.push(effect);
    } else {
      out.push(effect);
    }
  }
  return out;
}
if (!needsSlash && hasJspi) {
  dispatchWasmLoad({ type: 'startEager', attemptId: ++wasmLoadSeq });
}

const cores = navigator.hardwareConcurrency ?? 2;
const warming = !needsSlash && hasJspi && !!navigator.userAgentData && !(navigator.deviceMemory < 4) && cores >= 4;
const warmWorkerCount = warming ? Math.min(3, Math.max(1, (cores >> 1) - 1)) : 0;
const warmer = warming ? new URL('warm.js', import.meta.url) : null;
const spawnWarmer = () => { if (!warmer) return null; try { return new Worker(warmer, { name: 'warm' }); } catch { return null; } };
const initialLanes = warmWorkerCount > 0 ? Array.from({ length: warmWorkerCount }, spawnWarmer).filter(Boolean) : [];
let warmState = initialLanes.length > 0 ? { kind: 'active', workers: new Set(initialLanes), timers: new Set() } : { kind: 'idle' };

function stopWarming() {
  if (warmState.kind !== 'active') { warmState = { kind: 'stopped' }; return; }
  const { workers, timers } = warmState;
  warmState = { kind: 'stopped' };
  for (const timer of timers) clearInterval(timer);
  timers.clear();
  for (const worker of workers) { worker.onmessage = null; worker.onerror = null; worker.terminate(); }
  workers.clear();
}
if (warmState.kind === 'active' && isLoadingWasm(wasmState) && wasmState.compiled) {
  const laneCount = initialLanes.length;
  wasmState.compiled.then((compiled) => {
    if (warmState.kind !== 'active') return;
    if (!(compiled instanceof WebAssembly.Module) || !WebAssembly.Module.customSections(compiled, 'rune.warm').length) {
      stopWarming();
      return;
    }
    const run = (worker, lane, after = -1) => {
      if (warmState.kind !== 'active') { worker.terminate(); return; }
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
        if (warmState === state && state.workers.size === 0) warmState = { kind: 'stopped' };
      };
      const watch = setInterval(() => {
        if (warmState !== state) { clearInterval(watch); return; }
        if (performance.now() - heard < 1000) return;
        clearInterval(watch);
        state.timers.delete(watch);
        worker.onmessage = null;
        worker.onerror = null;
        worker.terminate();
        state.workers.delete(worker);
        const next = spawnWarmer();
        if (next && warmState === state) { state.workers.add(next); run(next, lane, at + 32); }
        else if (next) next.terminate();
        else if (warmState === state && state.workers.size === 0) warmState = { kind: 'stopped' };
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

let hostedByServer = false;
let diagSupported = true;
function postDiag(payload) {
  if (!diagSupported || hostedByServer) return Promise.resolve(false);
  return fetch('diag', {
    method: 'POST',
    credentials: 'omit',
    headers: { 'content-type': 'application/json' },
    keepalive: true,
    body: JSON.stringify(payload),
  }).then(response => {
    if (response.status === 404 || response.status === 405) { diagSupported = false; return false; }
    return response.ok;
  }).catch(() => false);
}
const unstarted = (stageName, words) => postDiag({ stage: stageName, source: String(words ?? '').slice(0, 300), ua: navigator.userAgent, standalone: matchMedia('(display-mode: standalone)').matches || navigator.standalone === true });

const sw = createSwController({ needsSlash, isPlayground, build: PAGE.build, stage });
const offlineBox = document.querySelector('#offline');
const offline = createOfflineController({
  offlineBox,
  offlineRetryBtn: document.querySelector('#offline-retry'),
  setStatus,
  onRetry: () => {
    const effects = dispatchWasmLoad({ type: 'retryFromOffline', online: navigator.onLine, canReloadPoisoned: canReloadForPoisonedModule() });
    if (effects.some(e => e.type === 'reloadForPoisonedModule')) return;
    retryLocaleIfNeeded();
    boot();
  },
});

const OPTIMISTIC_SKIP_KEY = 'opencode-rune.optimistic-skip';
const OPTIMISTIC_REJECT_KEY = 'opencode-rune.optimistic-reject';
function canWriteOptimisticSkip() {
  try {
    if (sessionStorage.getItem(OPTIMISTIC_SKIP_KEY) === '1') return false;
    const probeKey = `${OPTIMISTIC_SKIP_KEY}.probe`;
    sessionStorage.setItem(probeKey, '1');
    const ok = sessionStorage.getItem(probeKey) === '1';
    sessionStorage.removeItem(probeKey);
    return ok;
  } catch { return false; }
}
function markOptimisticSkip(rejection = null) {
  try {
    sessionStorage.setItem(OPTIMISTIC_SKIP_KEY, '1');
    if (rejection) sessionStorage.setItem(OPTIMISTIC_REJECT_KEY, JSON.stringify(rejection));
    else sessionStorage.removeItem(OPTIMISTIC_REJECT_KEY);
    return sessionStorage.getItem(OPTIMISTIC_SKIP_KEY) === '1';
  } catch { return false; }
}
function clearOptimisticSkip() {
  try { sessionStorage.removeItem(OPTIMISTIC_SKIP_KEY); sessionStorage.removeItem(OPTIMISTIC_REJECT_KEY); } catch {}
}
function takeOptimisticRejection() {
  try {
    const raw = sessionStorage.getItem(OPTIMISTIC_REJECT_KEY);
    if (!raw) return null;
    sessionStorage.removeItem(OPTIMISTIC_REJECT_KEY);
    const parsed = JSON.parse(raw);
    return parsed && typeof parsed === 'object' && typeof parsed.at === 'string' && typeof parsed.kind === 'string' ? parsed : null;
  } catch { return null; }
}
const hasCachedProfileState = () => {
  try {
    return localStorage.getItem('opencode.global.dat:rune.settings') !== null
      || localStorage.getItem('opencode.global.dat:settings.v3') !== null
      || localStorage.getItem('opencode.global.dat:layout') !== null;
  } catch { return false; }
};

// Explicit boot/verification phase state machine (single source of truth; attempt identity and
// cancellation live directly inside the active state):
// `idle | probing | optimisticPending | optimisticRunning | readyVerified | readyUnverified | rejected | signedOut`.
let bootPhase = { kind: 'idle' };
let bootSeq = 0;
let verifySeq = 0;

function isActiveVerification(state, verifyId) {
  return (state.kind === 'probing' || state.kind === 'optimisticPending' || state.kind === 'optimisticRunning')
    && state.verifyId === verifyId;
}

function stepBootPhase(state, event) {
  if (state.kind === 'signedOut') {
    const effects = event.controller ? [{ type: 'abort', controller: event.controller }] : [];
    return { state, effects, action: 'signedOut' };
  }
  const abortPrevious = () => (state.controller ? [{ type: 'abort', controller: state.controller }] : []);
  switch (event.type) {
    case 'signOut':
      return { state: { kind: 'signedOut' }, effects: abortPrevious(), action: 'signedOut' };
    case 'beginProbe':
      return {
        state: { kind: 'probing', verifyId: event.verifyId, server: serverKey(event.server), controller: event.controller },
        effects: abortPrevious(),
        action: 'none',
      };
    case 'beginOptimistic':
      return {
        state: {
          kind: 'optimisticPending',
          verifyId: event.verifyId,
          at: event.at,
          server: serverKey(event.at),
          given: event.given,
          authHeader: authOf(event.given),
          restoreUrl: event.restoreUrl,
          controller: event.controller,
        },
        effects: abortPrevious(),
        action: 'none',
      };
    case 'prepareConnect':
      return {
        state: {
          kind: event.verified ? 'readyVerified' : 'readyUnverified',
          server: serverKey(event.server),
          authHeader: event.authHeader ?? '',
        },
        effects: abortPrevious(),
        action: 'none',
      };
    case 'startApp':
      if (state.kind === 'rejected') return { state, effects: [], action: 'abortBoot' };
      if (state.kind === 'optimisticPending') {
        return { state: { ...state, kind: 'optimisticRunning' }, effects: [], action: 'startOptimisticApp' };
      }
      if (state.kind === 'readyVerified') return { state, effects: [], action: 'startVerifiedApp' };
      if (state.kind === 'readyUnverified') return { state, effects: [], action: 'startUnverifiedApp' };
      if (state.kind === 'idle') return { state, effects: [], action: 'startPlaygroundApp' };
      return { state, effects: [], action: 'abortBoot' };
    case 'verifyOk':
      if (!isActiveVerification(state, event.verifyId)) return { state, effects: [], action: 'ignore' };
      return {
        state: { kind: 'readyVerified', server: serverKey(event.server ?? state.server), authHeader: event.authHeader ?? state.authHeader ?? '' },
        effects: [{ type: 'clearSkip' }],
        action: 'verified',
      };
    case 'verifyUnreachable':
      if (!isActiveVerification(state, event.verifyId)) return { state, effects: [], action: 'ignore' };
      return {
        state: { kind: 'readyUnverified', server: state.server, authHeader: authOf(event.given) },
        effects: [],
        action: 'unverified',
      };
    case 'probeFinished':
      if (state.kind === 'probing' && state.verifyId === event.verifyId) {
        return { state: { kind: 'idle' }, effects: [], action: 'none' };
      }
      return { state, effects: [], action: 'none' };
    case 'probeRejected':
      if (state.kind === 'rejected') return { state, effects: [], action: 'ignore' };
      if ((state.kind === 'probing' || state.kind === 'optimisticPending' || state.kind === 'optimisticRunning') && state.verifyId !== event.verifyId) {
        return { state, effects: [], action: 'ignore' };
      }
      return state.kind === 'optimisticRunning'
        ? { state: { kind: 'rejected', server: state.server, authHeader: state.authHeader, source: 'probe' }, effects: [], action: 'reloadForAuth' }
        : { state: { kind: 'rejected', server: state.server ?? '', authHeader: state.authHeader ?? '', source: 'probe' }, effects: [], action: 'abortBoot' };
    case 'runtimeAuthRejected': {
      const matches = (
        state.kind === 'optimisticPending'
        || state.kind === 'optimisticRunning'
        || state.kind === 'readyVerified'
        || state.kind === 'readyUnverified'
      ) && state.server === serverKey(event.server) && state.authHeader === event.authHeader;
      if (!matches) return { state, effects: [], action: 'ignore' };
      const effects = abortPrevious();
      if (state.kind === 'optimisticPending' || state.kind === 'optimisticRunning') {
        effects.push({ type: 'markSkip' });
      }
      return {
        state: { kind: 'rejected', server: state.server, authHeader: state.authHeader, source: 'runtime' },
        effects,
        action: 'rejected',
      };
    }
    default:
      return { state, effects: [], action: 'none' };
  }
}

function dispatchBootPhase(event) {
  const { state, effects, action } = stepBootPhase(bootPhase, event);
  bootPhase = state;
  for (const effect of effects) {
    if (effect.type === 'abort') effect.controller.abort();
    else if (effect.type === 'clearSkip') clearOptimisticSkip();
    else if (effect.type === 'markSkip') markOptimisticSkip();
  }
  return action;
}

let signIn = 'none';
const queryServer = params.get('server');
const rememberedServer = isPlayground ? null : remembered();
let server = isPlayground ? null : (queryServer ?? rememberedServer);

const getBootTarget = () => (
  bootPhase.kind === 'probing'
  || bootPhase.kind === 'optimisticPending'
  || bootPhase.kind === 'optimisticRunning'
  || bootPhase.kind === 'readyVerified'
  || bootPhase.kind === 'readyUnverified'
    ? (bootPhase.server || null)
    : null
);

const auth = createAuthRuntime({
  params,
  say,
  messagesReady,
  setStatus,
  stage,
  postDiag,
  getServer: () => server,
  setServer: v => { server = v; },
  getBootTarget,
  getPassword: () => password,
  setHostedByServer: v => { hostedByServer = v; },
  isHostedByServer: () => hostedByServer,
  onConnect: (next, tok, nextSignIn, answered) => {
    password = tok;
    signIn = nextSignIn;
    connect(next, answered);
  },
  onAuthRejected: (rejectedServer, rejectedAuthHeader) => {
    verifySeq += 1;
    dispatchBootPhase({ type: 'runtimeAuthRejected', server: rejectedServer, authHeader: rejectedAuthHeader });
  },
  onSignOut: () => {
    bootSeq += 1;
    verifySeq += 1;
    dispatchBootPhase({ type: 'signOut' });
  },
});

installPanicRecovery({
  isPlayground,
  stopWarming,
  clearFirstReads: auth.clearFirstReads,
  clearOffline: () => offline.dispatch({ type: 'clear' }),
  stage,
  unstarted,
});

async function boot() {
  if (bootPhase.kind === 'signedOut') return;
  const seq = ++bootSeq;
  stage(isPlayground ? 'playground' : 'signedin', isPlayground ? 'preview' : signIn);
  setStatus({ kind: 'loading' });
  const clearNoFrameTimer = () => {
    if (noFrameTimer !== null) { clearTimeout(noFrameTimer); noFrameTimer = null; }
  };
  const abortPendingBoot = () => {
    document.removeEventListener('runepresent', clearNoFrameTimer);
    clearNoFrameTimer();
  };
  document.addEventListener('runepresent', clearNoFrameTimer, { once: true });
  clearNoFrameTimer();
  if (!isPlayground) {
    noFrameTimer = setTimeout(() => { noFrameTimer = null; unstarted('no-frame-45s', statusEl?.textContent ?? ''); }, 45000);
    if (bootPhase.kind === 'optimisticPending') { try { auth.startFirstReads(bootPhase.at, bootPhase.given); } catch {} }
    else if (bootPhase.kind === 'readyVerified') { try { auth.startFirstReads(); } catch {} }
    else auth.clearFirstReads();
  }
  const failBootWithError = (error) => {
    abortPendingBoot();
    stopWarming();
    auth.clearFirstReads();
    const text = error instanceof Error ? error.message : String(error);
    offline.dispatch({ type: 'clear' });
    setStatus({ kind: 'error', text });
    if (!isPlayground) { sw.ensureServiceWorkerWatched({ update: true }); unstarted('start-error', text); }
    stage('error', text);
    console.error(error);
  };
  const applyWasmBootEffects = async (effects) => {
    for (const effect of effects) {
      if (effect.type === 'reloadForPoisonedModule') { abortPendingBoot(); return true; }
      if (effect.type === 'retryOfflineBoot') { abortPendingBoot(); retryLocaleIfNeeded(); boot(); return true; }
      if (effect.type === 'showOffline') {
        abortPendingBoot();
        stopWarming();
        auth.clearFirstReads();
        offline.dispatch({ type: 'fail', onOnline: () => offline.dispatch({ type: 'retry' }) });
        stage('offline', effect.error instanceof Error ? effect.error.message : String(effect.error));
        return true;
      }
      if (effect.type === 'recoverWasmMismatch') {
        if (await sw.recoverFromWasmMismatch(effect.error)) { abortPendingBoot(); return true; }
        if (seq !== bootSeq || bootPhase.kind === 'rejected' || bootPhase.kind === 'signedOut') { abortPendingBoot(); return true; }
        failBootWithError(effect.error);
        return true;
      }
      if (effect.type === 'showFatalError') {
        failBootWithError(effect.error);
        return true;
      }
    }
    return false;
  };
  if (!hasJspi) {
    await messagesReady;
    if (seq !== bootSeq || bootPhase.kind === 'rejected' || bootPhase.kind === 'signedOut') { abortPendingBoot(); return; }
    failBootWithError(new Error(say('rune.web.needsJspi')));
    return;
  }
  const loadEffects = dispatchWasmLoad({
    type: 'ensureBootLoad',
    attemptId: ++wasmLoadSeq,
    online: navigator.onLine,
    canReloadPoisoned: canReloadForPoisonedModule(),
    isPlayground,
  });
  if (wasmState.kind === 'reloading') { abortPendingBoot(); return; }
  if (await applyWasmBootEffects(loadEffects)) return;
  if (!isLoadingWasm(wasmState) && wasmState.kind !== 'ready') { abortPendingBoot(); return; }
  const loadAttempt = { attemptId: wasmState.attemptId, ready: wasmState.ready };
  let app = null;
  try {
    ({ app } = await loadAttempt.ready);
  } catch (caught) {
    abortPendingBoot();
    if (seq !== bootSeq || bootPhase.kind === 'rejected' || bootPhase.kind === 'signedOut') return;
    const failure = unpackWasmFailure(caught);
    const effects = dispatchWasmLoad({
      type: 'bootLoadFailed',
      attemptId: loadAttempt.attemptId,
      error: failure.error,
      stage: failure.stage,
      failedOnline: failure.failedOnline,
      online: navigator.onLine,
      isMismatch: isWasmMismatchError(failure.error),
      canReloadPoisoned: canReloadForPoisonedModule(),
      isPlayground,
    });
    if (await applyWasmBootEffects(effects)) return;
    failBootWithError(failure.error);
    return;
  }
  if (seq !== bootSeq || bootPhase.kind === 'rejected' || bootPhase.kind === 'signedOut') { abortPendingBoot(); return; }
  try {
    stage('compiled');
    await localeState.promise;
    if (seq !== bootSeq || bootPhase.kind === 'rejected' || bootPhase.kind === 'signedOut') { abortPendingBoot(); return; }
    const startAction = dispatchBootPhase({ type: 'startApp' });
    if (startAction === 'abortBoot' || startAction === 'signedOut') { abortPendingBoot(); return; }
    const optimisticAt = startAction === 'startOptimisticApp' ? bootPhase.at : null;
    const startPassword = startAction === 'startOptimisticApp' ? bootPhase.given : password;
    if (startAction === 'startOptimisticApp') {
      server = bootPhase.at;
      params.set('server', bootPhase.at);
      history.replaceState(null, '', `${location.pathname}?${params}${location.hash}`);
    }
    stopWarming();
    const declined = readJson(DECLINED_KEY, []).map(serverKey);
    const offer = !isPlayground && startAction === 'startVerifiedApp' && signIn === 'offer' && !declined.includes(serverKey(server)) ? { server: serverKey(server), password } : null;
    document.addEventListener('runepresent', () => {
      if (noFrameTimer !== null) { clearTimeout(noFrameTimer); noFrameTimer = null; }
      stopWarming();
      sw.clearWasmMismatchReloadGuard();
      if (bootPhase.kind === 'readyVerified' || bootPhase.kind === 'idle') clearOptimisticSkip();
      offline.dispatch({ type: 'clear' });
      offlineBox?.remove();
      setStatus({ kind: 'done' });
      if (isPlayground) {
        document.querySelector('#connect')?.remove();
        document.querySelector('#stay')?.remove();
        document.querySelector('#notice')?.remove();
        sw.updateBar?.remove();
        return;
      }
      const notice = () => {
        const box = document.querySelector('#notice');
        if (!box) return;
        if (hostedByServer || (optimisticAt && isSameOrigin(optimisticAt))) { box.remove(); return; }
        try { if (localStorage.getItem(NOTICE_KEY)) { box.remove(); return; } } catch {}
        box.style.display = 'block';
        box.querySelector('button').onclick = () => {
          box.remove();
          try { localStorage.setItem(NOTICE_KEY, '1'); } catch {}
        };
      };
      navigator.serviceWorker?.register('sw.js', { scope: './' })
        .then(sw.watchServiceWorkerRegistration)
        .catch(() => {});
      if (!offer || bootPhase.kind === 'rejected' || bootPhase.kind === 'signedOut') { notice(); return; }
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
    if (!isPlayground) auth.setActiveSession(server, startPassword);
    app.start(isPlayground ? undefined : (startPassword ?? undefined));
    auth.releaseFirstReads();
    password = null;
  } catch (caught) {
    abortPendingBoot();
    if (seq !== bootSeq || bootPhase.kind === 'rejected' || bootPhase.kind === 'signedOut') return;
    failBootWithError(caught);
  }
}

function connect(next, answered) {
  if (bootPhase.kind === 'signedOut') return;
  const canonical = serverKey(next);
  verifySeq += 1;
  const action = dispatchBootPhase({ type: 'prepareConnect', server: canonical, authHeader: authOf(password), verified: !!answered });
  if (action === 'signedOut') return;
  server = canonical;
  if (isSameOrigin(canonical)) hostedByServer = true;
  params.set('server', canonical);
  history.replaceState(null, '', `${location.pathname}?${params}${location.hash}`);
  if (answered) {
    clearPendingCandidate(canonical);
    try { localStorage.setItem(SERVER_KEY, canonical); } catch {}
  } else {
    auth.clearFirstReads();
  }
  boot();
}

async function probeSameOrigin({ fallback = true } = {}) {
  if (bootPhase.kind === 'signedOut') return false;
  const origin = location.origin;
  if (!origin || origin === 'null') { if (fallback) auth.ask(null, null, 'no server'); return false; }
  const verifyId = ++verifySeq;
  const controller = new AbortController();
  if (dispatchBootPhase({ type: 'beginProbe', verifyId, server: origin, controller }) === 'signedOut') return false;
  const { result, given, kept, fromSilent, nextPassword } = await auth.knockWithStoredAuth(origin, { signal: controller.signal });
  if (!isActiveVerification(bootPhase, verifyId) || result.answer === 'aborted') return false;
  if (result.answer === 'ok') {
    hostedByServer = true;
    password = nextPassword;
    if (password) promoteVerifiedToken(origin, password);
    signIn = signInKind(origin, password, { fromSilent });
    connect(origin, true);
    return true;
  }
  if (result.answer === 'password') {
    dispatchBootPhase({ type: 'probeRejected', verifyId });
    hostedByServer = true;
    server = serverKey(origin);
    if (given) auth.report('open', origin, given, kept ? 'kept' : 'address');
    await revokeRejectedCredential(origin, authOf(given));
    auth.ask(origin, given ? () => auth.refused(origin, given) : () => say('rune.web.connect.needsPassword'), given ? (kept ? 'kept password refused' : 'password in the address refused') : 'needs a password');
    return true;
  }
  dispatchBootPhase({ type: 'probeFinished', verifyId });
  if (fallback) auth.ask(null, null, 'no server');
  return false;
}

function canOptimisticBoot(at, { keptSync }) {
  const key = serverKey(at);
  return !isPlayground && !!key && !isBlockedHttp(key) && key === serverKey(remembered())
    && hasCachedProfileState() && (keptSync !== null || !authHinted(key)) && canWriteOptimisticSkip();
}
function reloadWithOptimisticFallback(restoreUrl, rejection = null) {
  if (bootPhase.kind === 'signedOut') return false;
  if (!markOptimisticSkip(rejection)) return false;
  if (restoreUrl) history.replaceState(null, '', restoreUrl);
  location.reload();
  return true;
}

async function open(at, { fromRemembered = false } = {}) {
  if (bootPhase.kind === 'signedOut') return;
  const canonical = serverKey(at);
  const verifyId = ++verifySeq;
  const verifyController = new AbortController();
  const keptSync = readKeptSync(canonical);
  const optimistic = canOptimisticBoot(canonical, { keptSync });
  const optimisticGiven = keptSync;
  const restoreUrl = `${location.pathname}${location.search}${location.hash}`;
  if (optimistic) {
    if (dispatchBootPhase({ type: 'beginOptimistic', verifyId, at: canonical, given: optimisticGiven, restoreUrl, controller: verifyController }) === 'signedOut') return;
    boot();
  } else {
    if (dispatchBootPhase({ type: 'beginProbe', verifyId, server: canonical, controller: verifyController }) === 'signedOut') return;
  }
  const { result, given, kept, fromSilent, nextPassword } = await auth.knockWithStoredAuth(canonical, { recoverOnUnreachable: true, signal: verifyController.signal });
  if (!isActiveVerification(bootPhase, verifyId) || result.answer === 'aborted') return;
  if (isSameOrigin(canonical) && (result.answer === 'ok' || result.answer === 'password')) hostedByServer = true;
  if (result.answer === 'password') {
    const action = dispatchBootPhase({ type: 'probeRejected', verifyId });
    if (action === 'ignore' || action === 'signedOut') return;
    if (given) auth.report('open', canonical, given, kept ? 'kept' : 'address');
    await revokeRejectedCredential(canonical, authOf(given));
    const why = given ? (kept ? 'kept password refused' : 'password in the address refused') : 'needs a password';
    if (action === 'reloadForAuth') {
      const rejection = { kind: 'password', at: canonical, why, refusedCount: given ? [...given.trim()].length : null };
      if (reloadWithOptimisticFallback(restoreUrl, rejection)) return;
    }
    auth.ask(canonical, given ? () => auth.refused(canonical, given) : () => say('rune.web.connect.needsPassword'), why);
    return;
  }
  if (result.answer === 'notServer' || result.answer === 'insecure') {
    const action = dispatchBootPhase({ type: 'probeRejected', verifyId });
    if (action === 'ignore' || action === 'signedOut') return;
    forgetRememberedServer(canonical);
    if (action === 'reloadForAuth') {
      const rejection = { kind: result.answer, at: canonical, why: result.answer };
      if (reloadWithOptimisticFallback(restoreUrl, rejection)) return;
    }
    auth.ask(canonical, () => auth.problem(result.answer), result.answer);
    return;
  }
  if (fromRemembered && isRetryableReason(result.answer) && !isSameOrigin(canonical)) {
    if (optimistic && bootPhase.kind === 'optimisticRunning') {
      const origin = location.origin;
      if (origin && origin !== 'null') {
        const probe = await auth.knockWithStoredAuth(origin, { signal: verifyController.signal });
        if (!isActiveVerification(bootPhase, verifyId) || probe.result.answer === 'aborted') return;
        if (probe.result.answer === 'ok') {
          try { localStorage.setItem(SERVER_KEY, origin); } catch {}
          if (probe.nextPassword) promoteVerifiedToken(origin, probe.nextPassword);
          const nextParams = new URLSearchParams(params);
          nextParams.set('server', origin);
          if (reloadWithOptimisticFallback(`${location.pathname}?${nextParams}${location.hash}`)) return;
        }
        if (probe.result.answer === 'password') {
          if (probe.given) auth.report('open', origin, probe.given, probe.kept ? 'kept' : 'address');
          await revokeRejectedCredential(origin, authOf(probe.given));
          forgetRememberedServer(canonical);
          const why = probe.given ? (probe.kept ? 'kept password refused' : 'password in the address refused') : 'needs a password';
          const rejection = { kind: 'password', at: origin, why, refusedCount: probe.given ? [...probe.given.trim()].length : null };
          if (reloadWithOptimisticFallback(restoreUrl, rejection)) return;
        }
      }
    } else {
      if (optimistic) dispatchBootPhase({ type: 'probeRejected', verifyId });
      if (await probeSameOrigin({ fallback: false })) return;
      if (bootPhase.kind === 'signedOut' || (bootPhase.kind === 'rejected' && bootPhase.source === 'runtime')) return;
      if (optimistic) {
        password = nextPassword;
        signIn = 'none';
        connect(canonical, false);
        return;
      }
    }
  }
  const verified = result.answer === 'ok';
  if (optimistic) {
    if (!isActiveVerification(bootPhase, verifyId)) return;
    const authChanged = authOf(nextPassword) !== authOf(optimisticGiven);
    if (authChanged && bootPhase.kind === 'optimisticRunning') {
      if (kept && !nextPassword) await revokeRejectedCredential(canonical, authOf(kept));
      if (nextPassword && verified) promoteVerifiedToken(canonical, nextPassword);
      if (reloadWithOptimisticFallback(restoreUrl)) return;
    }
    password = nextPassword;
    if (password && verified) promoteVerifiedToken(canonical, password);
    signIn = verified ? signInKind(canonical, password, { fromSilent }) : 'none';
    if (verified) {
      clearPendingCandidate(canonical);
      try { localStorage.setItem(SERVER_KEY, canonical); } catch {}
      if (authChanged) { try { auth.startFirstReads(canonical, nextPassword); } catch {} }
    }
    if (bootPhase.kind === 'optimisticPending') {
      server = canonical;
      params.set('server', canonical);
      history.replaceState(null, '', `${location.pathname}?${params}${location.hash}`);
    }
    if (verified) {
      dispatchBootPhase({ type: 'verifyOk', verifyId, server: canonical, authHeader: authOf(nextPassword) });
    } else {
      dispatchBootPhase({ type: 'verifyUnreachable', verifyId, given: nextPassword });
    }
    return;
  }
  password = nextPassword;
  if (password && verified) promoteVerifiedToken(canonical, password);
  signIn = verified ? signInKind(canonical, password, { fromSilent }) : 'none';
  connect(canonical, verified);
}

function showOptimisticRejection(rejection) {
  if (rejection.kind === 'password') {
    const err = typeof rejection.refusedCount === 'number'
      ? () => say('rune.web.connect.refused', { host: hostOf(rejection.at), count: String(rejection.refusedCount) })
      : () => say('rune.web.connect.needsPassword');
    auth.ask(rejection.at, err, rejection.why || 'needs a password');
    return;
  }
  auth.ask(rejection.at, () => auth.problem(rejection.kind), rejection.why || rejection.kind);
}

// Explicit target resolution for URL/fragment credentials: binds strictly to a validated `?server=`
// or, when absent, `location.origin` — never `remembered()` or a cross-origin fallback.
const resolveExplicitTarget = () => (
  queryServer
    ? normalizeServerBase(queryServer)
    : (location.origin && location.origin !== 'null' ? location.origin : null)
);

if (!needsSlash) {
  const optimisticRejection = !isPlayground ? takeOptimisticRejection() : null;
  if (!hasJspi) {
    messagesReady.then(() => {
      const text = say('rune.web.needsJspi');
      setStatus({ kind: 'error', key: 'rune.web.needsJspi', text });
      if (!isPlayground) unstarted('start-error', text);
      stage('error', text);
    });
  } else if (isPlayground) {
    boot();
  } else if (pendingPairCode) {
    const pairCode = pendingPairCode;
    pendingPairCode = null;
    auth.redeemHashPair(resolveExplicitTarget(), pairCode);
  } else if (hasUrlCredential) {
    const tokenTarget = resolveExplicitTarget();
    const urlToken = password;
    password = null;
    if (!tokenTarget) {
      auth.ask(null, queryServer ? () => auth.problem('notServer') : null, 'credential link missing server');
    } else if (urlToken) {
      auth.verifyUrlCandidate(tokenTarget, urlToken);
    } else {
      open(tokenTarget, { fromRemembered: false });
    }
  } else if (auth.resumePendingCandidate(queryServer)) {
    // Resumed an outstanding unverified pairing or URL candidate through `stepConnect`.
  } else if (optimisticRejection) {
    showOptimisticRejection(optimisticRejection);
  } else if (queryServer) {
    open(queryServer, { fromRemembered: false });
  } else if (rememberedServer) {
    open(rememberedServer, { fromRemembered: true });
  } else {
    probeSameOrigin();
  }
}