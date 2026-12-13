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
const INDEX_KEY = new URL('./', scope);
const WASM_KEY = new URL('app_bg.wasm', scope);
const WASM_URL = new URL(`app_bg.wasm?v=${BUILD}`, scope);
// Percent-encode the scope pathname so `:` can never appear inside it and `/` can never collide
// with sibling mounts like `/:preview/`.
const PREFIX = `rune-v2:${encodeURIComponent(scope.pathname)}:`;
const CACHE = `${PREFIX}${BUILD}`;
// Pre-scoped legacy caches (`rune-v2-<12-hex-build>`) and prior Workbox precache caches cleaned
// up on upgrade so installed PWAs don't retain stale ~40 MiB caches indefinitely.
const LEGACY_CACHE = /^rune-v2-[0-9a-f]{12}$/;
const WORKBOX_LEGACY_CACHE = `workbox-precache-v2-${scope.href}`;
const EXPECTED_BUILD_MARKER = `"build":${JSON.stringify(BUILD)}`;
// Active window client IDs -> reported build ID (`CLIENT_BUILD` message), used to prune old
// build caches once no live window clients remain on an older build.
const clientBuilds = new Map();

const isVersionedAsset = path =>
  path === 'boot.js' || path === 'warm.js' || path === 'app.js' || path === 'app_bg.wasm' || path.startsWith('snippets/');

const assetFetchUrl = (path, bust) => {
  if (path === '') return new URL(bust ? `./?v=${BUILD}` : './', scope);
  return new URL(bust || isVersionedAsset(path) ? `${path}?v=${BUILD}` : path, scope);
};

const isLegacyCacheName = name =>
  LEGACY_CACHE.test(name) || name === WORKBOX_LEGACY_CACHE || name.startsWith(`${WORKBOX_LEGACY_CACHE}-`);

function cleanHtmlResponse(response, html) {
  const headers = new Headers(response.headers);
  headers.delete('content-encoding');
  headers.delete('content-length');
  if (!headers.has('content-type')) headers.set('content-type', 'text/html; charset=utf-8');
  return new Response(html, { status: response.status, statusText: response.statusText, headers });
}

function spaTargetUrl(url, path) {
  const target = new URL('./', scope);
  const nextParams = new URLSearchParams(url.search);
  const trimmed = path.replace(/^\/+|\/+$/g, '');
  const sessionMatch = trimmed.match(/(?:^|\/)session\/(ses_[A-Za-z0-9_-]+)(?:\/|$)/);
  if (sessionMatch && !nextParams.has('session')) {
    nextParams.set('session', sessionMatch[1]);
  } else if ((trimmed === 'settings' || trimmed.startsWith('settings/')) && !nextParams.has('settings')) {
    nextParams.set('settings', '');
  }
  const qs = nextParams.toString();
  target.search = qs ? `?${qs}` : '';
  target.hash = url.hash;
  return target;
}

async function fetchVerifiedIndex(isUpgrade) {
  const read = async (bust, cacheMode) => {
    const response = await fetch(assetFetchUrl('', bust), { cache: cacheMode, credentials: 'omit' });
    if (!response.ok) throw new Error(`install fetch failed (${response.status}): index`);
    const html = await response.clone().text();
    return { response, html };
  };
  let { response, html } = await read(isUpgrade, isUpgrade ? 'reload' : 'no-cache');
  if (!html.includes(EXPECTED_BUILD_MARKER)) {
    ({ response, html } = await read(true, 'reload'));
    if (!html.includes(EXPECTED_BUILD_MARKER)) {
      throw new Error(`install HTML build mismatch: expected ${BUILD}`);
    }
  }
  return response.redirected ? cleanHtmlResponse(response, html) : response;
}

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
    if (isLegacyCacheName(name)) {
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
    const isUpgrade = !!self.registration.active;
    const fetchOpts = { cache: isUpgrade ? 'reload' : 'no-cache', credentials: 'omit' };
    // Cache `SHELL` (using `?v=${BUILD}` + `cache: 'reload'` on upgrades so URL-keyed proxies
    // never mix old JS with new Wasm, and verifying `index.html` embeds `BUILD`) AND
    // `app_bg.wasm?v=${BUILD}` atomically in this `BUILD`-scoped cache. On first install,
    // `fetch(WASM_URL)` reuses the byte-0 `<link rel="preload">` HTTP cache with zero double
    // download; on upgrades, `cache: 'reload'` guarantees fresh bytes. Any failure aborts
    // installation so `activate` never deletes the last working build.
    await Promise.all([
      ...[...new Set(SHELL)].map(async path => {
        if (path === '') {
          if (await cache.match(INDEX_KEY)) return;
          const response = await fetchVerifiedIndex(isUpgrade);
          await cache.put(INDEX_KEY, response);
          return;
        }
        const key = new URL(path, scope);
        if (await cache.match(key)) return;
        const response = await fetch(assetFetchUrl(path, isUpgrade), fetchOpts);
        if (!response.ok) throw new Error(`install fetch failed (${response.status}): ${path}`);
        await cache.put(key, response);
      }),
      (async () => {
        if (await cache.match(WASM_KEY)) return;
        const response = isUpgrade
          ? await fetch(WASM_URL, { cache: 'reload', credentials: 'omit' })
          : await fetch(WASM_URL);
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
    // upgrades stay waiting until the user approves reload via `SKIP_WAITING` from the in-app
    // Update ready toast or titlebar pill so open tabs never mix old Wasm with new lazy assets.
    if (!self.registration.active) {
      await self.skipWaiting();
    }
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
  const isIndex = (request.mode === 'navigate' && path === '') || path === 'index.html';
  const isAsset = !isIndex && (SHELL.includes(path) || LATER.test(path));
  const isSpaNavigate =
    request.mode === 'navigate' &&
    !isIndex &&
    !isAsset &&
    path !== 'api' &&
    !path.startsWith('api/') &&
    !path.startsWith('auth/') &&
    path !== 'openapi.json' &&
    path !== 'sw.js' &&
    path !== 'LICENSE' &&
    !path.startsWith('_assets/');

  if (isSpaNavigate) {
    const target = spaTargetUrl(url, path);
    event.respondWith((async () => {
      try {
        const response = await fetch(request);
        const ct = (response.headers.get('content-type') ?? '').toLowerCase();
        if (ct.includes('text/html')) {
          const html = await response.clone().text();
          if (html.includes('<script id="page"')) {
            return Response.redirect(target.href, 302);
          }
        }
        if (response.status === 404 && !/\.[a-z0-9]{1,12}$/i.test(path)) {
          return Response.redirect(target.href, 302);
        }
        return response;
      } catch {
        return Response.redirect(target.href, 302);
      }
    })());
    return;
  }

  if (!isIndex && !isAsset) return;
  // Pin every asset strictly to this active worker's `BUILD`-scoped cache: never serve `BUILD`'s
  // bytes for another build's `?v=` request so JS/Wasm stay atomically paired across updates.
  const key = isIndex ? INDEX_KEY : path === 'app_bg.wasm' ? WASM_KEY : new URL(path, scope);
  const requestedBuild = url.searchParams.get('v');
  if (isAsset && requestedBuild && requestedBuild !== BUILD) {
    event.respondWith((async () => {
      const otherCacheName = `${PREFIX}${requestedBuild}`;
      if (await caches.has(otherCacheName)) {
        const otherCache = await caches.open(otherCacheName);
        const kept = await otherCache.match(key);
        if (kept) return kept;
      }
      return fetch(request, { cache: 'no-cache', credentials: 'omit' });
    })());
    return;
  }

  const cachePromise = caches.open(CACHE);
  let writePromise = Promise.resolve();
  const responsePromise = (async () => {
    const cache = await cachePromise;
    const kept = await cache.match(key);
    if (kept) return kept;
    const fetchTarget = isIndex
      ? assetFetchUrl('', true)
      : path === 'app_bg.wasm'
        ? WASM_URL
        : isVersionedAsset(path)
          ? assetFetchUrl(path, true)
          : request;
    const response = await fetch(fetchTarget, { cache: 'no-cache', credentials: 'omit' });
    if (response.ok) {
      if (isIndex) {
        const html = await response.clone().text();
        const result = response.redirected ? cleanHtmlResponse(response, html) : response;
        if (html.includes(EXPECTED_BUILD_MARKER)) {
          const copy = result.clone();
          writePromise = cache.put(INDEX_KEY, copy).catch(() => {});
        }
        return result;
      }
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
