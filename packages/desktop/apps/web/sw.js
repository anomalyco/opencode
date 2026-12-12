// The page's own files, kept on the device: a second open takes the shell and the module from
// here instead of the network, and an open with no network still starts the app, which then says
// it can't reach the server. Only this build's files under the page's folder are answered; the
// server's API (on the same origin when the page is mounted beside it) always goes to the network.
// `scripts/web-page.mjs` writes the build's id and its file list in place of the two names below.
const BUILD = '__BUILD__';
// Fetched when the worker installs: what the first frame needs.
const SHELL = __SHELL__;
// Kept the first time the page asks for one: fonts, icons, catalogs, dictionaries, sounds,
// lazy math/syntax/mermaid/themes/about assets, diagnostic check (`check.js`), and Wasm.
const LATER = /^(?:(?:fonts|i18n|spell|sounds|icons|snippets)\/|math\/.*\.deflate$|assets\/anomaly-brush\.svg\.body$|themes\.json$|THIRD_PARTY_NOTICES\.md$|check\.js$|highlights\.wasm$|mermaid\.wasm$|spell\.wasm$|app_bg\.wasm$)/;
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
        const response = await fetch(url, { cache: 'no-cache' });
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
    // Activate immediately only on first install (no active worker controlling open tabs);
    // upgrades stay waiting until the user approves reload via `SKIP_WAITING` so an active
    // session never mixes an older Wasm module with newer lazy assets.
    if (!self.registration.active) {
      await self.skipWaiting();
    }
  })());
});

self.addEventListener('message', event => {
  if (event.data?.type !== 'SKIP_WAITING') return;
  const wait = self.skipWaiting();
  if (typeof event.waitUntil === 'function') event.waitUntil(wait);
});

self.addEventListener('activate', event => {
  event.waitUntil((async () => {
    for (const name of await caches.keys()) {
      if ((name.startsWith(PREFIX) && name !== CACHE) || LEGACY_CACHE.test(name)) {
        await caches.delete(name);
      }
    }
    await self.clients.claim();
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
  // Serve `app_bg.wasm` (both `app_bg.wasm?v=${BUILD}` and bare `app_bg.wasm`) from this active
  // worker's `BUILD`-scoped cache so JS and Wasm always stay atomically paired across deploys
  // online and offline. On an unexpected cache miss, fetch `WASM_URL` through normal HTTP cache.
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
