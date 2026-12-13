// The page's own files, kept on the device: a second open takes the shell and the module from
// here instead of the network, and an open with no network still starts the app, which then says
// it can't reach the server. Only this build's files under the page's folder are answered; the
// server's API (on the same origin when the page is mounted beside it) always goes to the network.
// `scripts/web-page.mjs` writes the build's id and its file list in place of the two names below.
const BUILD = '__BUILD__';
// Fetched when the worker installs: what the first frame needs.
const SHELL = __SHELL__;
// Kept the first time the page asks for one: fonts, icons, catalogs, dictionaries, sounds,
// lazy math/syntax/mermaid/themes/about assets, and Wasm.
const LATER = /^(?:(?:fonts|i18n|spell|sounds|icons|snippets)\/|math\/.*\.deflate$|assets\/anomaly-brush\.svg\.body$|themes\.json$|THIRD_PARTY_NOTICES\.md$|highlights\.wasm$|mermaid\.wasm$|spell\.wasm$|app_bg\.wasm$)/;
const scope = new URL(self.registration.scope);
const WASM_KEY = new URL('app_bg.wasm', scope);
const WASM_URL = new URL(`app_bg.wasm?v=${BUILD}`, scope);
// Percent-encode the scope pathname so `:` can never appear inside it and `/` can never collide
// with sibling mounts like `/:preview/`.
const PREFIX = `rune-v2:${encodeURIComponent(scope.pathname)}:`;
const CACHE = `${PREFIX}${BUILD}`;
// Pre-scoped legacy caches (`rune-v2-<12-hex-build>`) cleaned up on upgrade so iOS PWAs don't
// retain stale ~40 MiB caches indefinitely.
const LEGACY_CACHE = /^rune-v2-[0-9a-f]{12}$/;
// Active window client IDs -> reported build ID (`CLIENT_BUILD` message), used to prune old
// build caches once no live window clients remain on an older build.
const clientBuilds = new Map();

async function pruneOldBuildCaches() {
  const windows = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
  const liveIds = new Set(windows.map(w => w.id));
  for (const id of [...clientBuilds.keys()]) {
    if (!liveIds.has(id)) clientBuilds.delete(id);
  }
  const activeOtherBuilds = new Set();
  for (const [id, build] of clientBuilds) {
    if (liveIds.has(id) && build && build !== BUILD) {
      activeOtherBuilds.add(`${PREFIX}${build}`);
    }
  }
  // If multiple window clients exist and none have reported yet (during initial activate), wait
  // to prune the single most recent prior cache until tabs report their active build.
  const keepRecentPrior = windows.length > 1 && clientBuilds.size < windows.length;
  const priorBuilds = [];
  for (const name of await caches.keys()) {
    if (LEGACY_CACHE.test(name)) {
      await caches.delete(name);
    } else if (name.startsWith(PREFIX) && name !== CACHE) {
      priorBuilds.push(name);
    }
  }
  const latestPrior = keepRecentPrior ? priorBuilds[priorBuilds.length - 1] : null;
  for (const name of priorBuilds) {
    if (activeOtherBuilds.has(name) || name === latestPrior) continue;
    await caches.delete(name);
  }
}

self.addEventListener('install', event => {
  event.waitUntil((async () => {
    const cache = await caches.open(CACHE);
    // Cache the lightweight `SHELL` (revalidating with `no-cache`) AND `app_bg.wasm?v=${BUILD}`
    // atomically in this `BUILD`-scoped cache. Fetch `app_bg.wasm?v=${BUILD}` through the normal
    // HTTP cache (NOT `no-cache`) so first install reuses the byte-0 `<link rel="preload">` entry
    // with zero double download, while throwing on failure so `activate` never deletes the last
    // working build before its replacement is complete.
    await Promise.all([
      ...[...new Set(SHELL)].map(async path => {
        const url = new URL(path, scope);
        if (await cache.match(url)) return;
        const response = await fetch(url, { cache: 'no-cache', credentials: 'omit' });
        if (!response.ok) throw new Error(`install fetch failed (${response.status}): ${path}`);
        await cache.put(url, response);
      }),
      (async () => {
        if (await cache.match(WASM_KEY)) return;
        const response = await fetch(WASM_URL);
        if (!response.ok) throw new Error(`install fetch failed (${response.status}): app_bg.wasm`);
        await cache.put(WASM_KEY, response);
      })(),
    ]);
    // Seed the eager WOFF2 faces for offline opens from the browser's HTTP cache
    // (`only-if-cached` never touches the network, so it avoids duplicate wire downloads after Frame 1).
    // Each entry catches independently so a single miss never blocks the others.
    await Promise.all([
      'fonts/InterVariable.woff2',
      'fonts/OpenMono-Regular.woff2',
      'fonts/OpenMono-Bold.woff2',
    ].map(async path => {
      const url = new URL(path, scope);
      if (await cache.match(url)) return;
      const cached = await fetch(url, { cache: 'only-if-cached', mode: 'same-origin' }).catch(() => null);
      if (cached?.ok) await cache.put(url, cached).catch(() => {});
    }));
    // Activate once the atomic `BUILD`-scoped cache is complete so reloads and new tabs pick up
    // upgrades without an HTML update banner; existing controlled tabs stay on their loaded build
    // because `activate` claims only uncontrolled windows and `pruneOldBuildCaches` retains prior
    // build caches reported via `CLIENT_BUILD`.
    await self.skipWaiting();
  })());
});

self.addEventListener('message', event => {
  const type = event.data?.type;
  if (type === 'SKIP_WAITING') {
    const wait = self.skipWaiting();
    if (typeof event.waitUntil === 'function') event.waitUntil(wait);
  } else if (type === 'CLIENT_BUILD' && event.source?.id) {
    if (typeof event.data.build === 'string' && event.data.build) {
      clientBuilds.set(event.source.id, event.data.build);
    }
    const wait = pruneOldBuildCaches();
    if (typeof event.waitUntil === 'function') event.waitUntil(wait);
  }
});

self.addEventListener('activate', event => {
  event.waitUntil((async () => {
    await pruneOldBuildCaches();
    // Claim only on fresh install when no controlled tabs exist; upgrades take effect cleanly on
    // the next navigation/reload without swapping the active worker under an already-running tab.
    const controlled = await self.clients.matchAll({ type: 'window', includeUncontrolled: false });
    if (controlled.length === 0) await self.clients.claim();
  })());
});

self.addEventListener('fetch', event => {
  const request = event.request;
  if (request.method !== 'GET') return;
  const url = new URL(request.url);
  if (url.origin !== scope.origin || !url.pathname.startsWith(scope.pathname)) return;
  const path = url.pathname.slice(scope.pathname.length);
  // The page itself, whatever its query (`?server=…&session=…`): the folder's index.
  const page = request.mode === 'navigate' && (path === '' || path === 'index.html');
  if (!page && !SHELL.includes(path) && !LATER.test(path)) return;
  // Pin every asset strictly to this active worker's `BUILD`-scoped cache: never fall back to a
  // different build's Wasm or generated modules so JS/Wasm stay atomically paired.
  const key = page ? new URL('./', scope) : path === 'app_bg.wasm' ? WASM_KEY : new URL(path, scope);
  const cachePromise = caches.open(CACHE);
  let writePromise = Promise.resolve();
  const responsePromise = (async () => {
    const cache = await cachePromise;
    const kept = await cache.match(key);
    if (kept) return kept;
    const response = await fetch(path === 'app_bg.wasm' ? WASM_URL : page ? key : request);
    if (response.ok) {
      const copy = response.clone();
      writePromise = cache.put(key, copy).catch(() => {});
    }
    return response;
  })();
  // Register both `respondWith` and `waitUntil` synchronously during dispatch (WebKit throws
  // `InvalidStateError` if `waitUntil` is invoked after an `await`).
  event.respondWith(responsePromise);
  event.waitUntil(responsePromise.then(() => writePromise, () => {}));
});
