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

export function boundedBodyRef() { return boundedBody; }
