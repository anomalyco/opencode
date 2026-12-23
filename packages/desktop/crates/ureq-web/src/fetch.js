// Fetch-bridge helpers kept out of `body.js` (which `scripts/web-page.mjs` inlines into the
// render-blocking `boot.js` module). Takes `reader` (`boundedBody`) as an argument instead of a
// relative `import` because `scripts/web-page.mjs` stamps `?v=<build>` only on `./snippets/...js`
// imports inside `app.js`, not on relative imports inside `snippets/**/*.js`.
function decodeHeaders(encoded) {
  const headers = new Headers();
  let i = 0;
  const next = () => {
    const sep = encoded.indexOf(':', i);
    const raw = sep > i ? encoded.slice(i, sep) : '';
    const len = /^\d+$/.test(raw) ? Number(raw) : -1;
    const start = sep + 1;
    if (!Number.isSafeInteger(len) || len < 0 || start + len > encoded.length) {
      throw new TypeError('invalid encoded headers');
    }
    i = start + len;
    return encoded.slice(start, i);
  };
  while (i < encoded.length) headers.append(next(), next());
  return headers;
}

// `flags` matches `lib.rs`: bit 0 = manual redirect, bit 1 = omit credentials,
// bits 2..3 = cache mode (0 = omit/default, 1 = no-store, 2 = no-cache).
function openFetch(method, url, headers, body, signal, flags) {
  const init = {
    method,
    credentials: (flags & 2) ? 'omit' : 'same-origin',
  };
  if (flags & 1) init.redirect = 'manual';
  const cache = (flags >> 2) & 3;
  if (cache === 1) init.cache = 'no-store';
  else if (cache === 2) init.cache = 'no-cache';
  else if (cache !== 0) throw new TypeError('invalid cache mode');
  if (signal) init.signal = signal;
  if (headers) init.headers = decodeHeaders(headers);
  if (body != null) init.body = body;
  return fetch(new Request(url, init));
}

function readAhead(reader, promise, url, maxBytes) {
  const entry = {done: undefined};
  entry.promise = promise.then(r => reader(r, url, maxBytes)).then(done => (entry.done = done));
  entry.promise.catch(() => {});
  return entry;
}

export function fetchBounded(reader, method, url, headers, body, signal, flags, maxBytes) {
  return openFetch(method, url, headers, body, signal, flags).then(r => reader(r, url, maxBytes));
}

export function startFetch(reader, url, headers, signal, flags, maxBytes) {
  return readAhead(reader, openFetch('GET', url, headers, undefined, signal, flags), url, maxBytes);
}
