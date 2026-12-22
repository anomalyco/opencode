// The same reader serves a GET started by the page and one started by a Rune task. Stop
// reading before allocating wasm memory. Only a bounded prefix goes to Rust on refusal.
// Note: `scripts/web-page.mjs` inlines this file into `boot.js` by stripping `export ` only from
// `(async )?function` declarations, so keep every export a function and avoid `export const`.
export async function boundedBody(response, url, maxBytes) {
  if (response.type === 'opaqueredirect') {
    return {status: 302, headers: [], body: new Uint8Array(0), type: 'opaqueredirect', redirected: true, exceeded: false, limit: 0, length: null};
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
        const {done, value} = await reader.read();
        if (done) break;
        if (value.length === 0) continue;
        const n = Math.min(budget - size, value.length);
        chunks.push(n === value.length ? value : value.slice(0, n));
        size += n;
      }
      if (size === budget) {
        if (response.status < 300 && !declaredOver && size > limit) {
          truncated = true;
        }
        await reader.cancel();
      }
    } finally { reader.releaseLock(); }
  }
  const exceeded = response.status < 300 && (declaredOver || truncated || size > limit);
  let body;
  if (chunks.length === 1) {
    body = chunks[0];
  } else {
    body = new Uint8Array(size);
    let pos = 0;
    for (const chunk of chunks) { body.set(chunk, pos); pos += chunk.length; }
  }
  return {
    status: response.status,
    headers: [...response.headers],
    body,
    type: response.type ?? 'default',
    redirected: !!response.redirected,
    exceeded,
    limit,
    length,
  };
}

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

export function readAhead(promise, url, maxBytes) {
  const entry = {done: undefined};
  entry.promise = promise.then(r => boundedBody(r, url, maxBytes)).then(done => (entry.done = done));
  entry.promise.catch(() => {});
  return entry;
}

export function fetchBounded(method, url, headers, body, signal, flags, maxBytes) {
  return openFetch(method, url, headers, body, signal, flags).then(r => boundedBody(r, url, maxBytes));
}

export function startFetch(url, headers, signal, flags, maxBytes) {
  return readAhead(openFetch('GET', url, headers, undefined, signal, flags), url, maxBytes);
}
