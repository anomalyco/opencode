// Pure URL/hash/pairing parsers, shared bounded response reader, `GET /auth/connect/:code`
// (`Accept: application/json`) redemption, and the unified explicit connect/pairing state machine (`stepConnect`).

/* bounded-response-reader */
// When `scripts/web-page.mjs` runs, it injects `crates/ureq-web/src/body.js` above (`boundedBody`).
// Keep an inline fallback with identical limits and `{ status, headers, body, type, redirected,
// exceeded, limit, length }` shape so direct unbuilt loads work identically.
export const readBoundedBody = typeof boundedBody === 'function' ? boundedBody : async function (response, url, maxBytes) {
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

const REDEEM_TIMEOUT_MS = 10000;
const REDEEM_MAX_BYTES = 65536;
const VALID_PAIR_CODE = /^[A-Za-z0-9_-]+$/;

export const isRetryableHttpStatus = status => status === 408 || status === 429 || (status >= 500 && status < 600);
export const isRetryableReason = reason => reason === 'unreachable' || reason === 'retryable';

// `URL.parse` landed in Safari 18 / Chrome 126 / Firefox 126; guard with `new URL` so
// pre-17.4 iOS Safari reaches the localized `needsJspi` error instead of throwing `TypeError`.
export const parseUrl = (input, base) => {
  try { return base === undefined ? new URL(input) : new URL(input, base); } catch { return null; }
};
export const originOf = url => parseUrl(url)?.origin ?? '';
export const isSameOrigin = url => !!location.origin && location.origin !== 'null' && originOf(url) === location.origin;
export const loopback = host => ['localhost', '127.0.0.1', '[::1]'].includes(host);
export const basic = pw => `Basic ${btoa(String.fromCharCode(...new TextEncoder().encode(`opencode:${pw.trim()}`)))}`;
export const authOf = pw => pw?.trim() ? basic(pw) : '';
export const isBlockedHttp = base => location.protocol === 'https:' && /^http:\/\//i.test(base) && !loopback(parseUrl(base)?.hostname ?? '');
export const hostOf = at => (at ?? '').trim().replace(/^https?:\/\//, '').replace(/\/.*$/, '');
export const normalizeBase = at => (at ?? '').trim().replace(/\/+$/, '');
// Canonical server key including normalized path so distinct mounts on the same host (e.g. /one
// and /two) never collide in sessionStorage, localStorage, or auth hints.
export const serverKey = at => normalizeServerBase(at) ?? normalizeBase(at);
export function isRootServerKey(key) {
  const parsed = parseUrl(key);
  return !!parsed && (parsed.pathname === '' || parsed.pathname === '/');
}
export const tidy = pw => pw.replace(/\u2014/g, '--').replace(/[\u2010-\u2013\u2212]/g, '-').replace(/[\s\u00A0\u200B-\u200D\u2060\uFEFF]/g, '').replace(/^["'\u2018\u2019\u201C\u201D`]+|["'\u2018\u2019\u201C\u201D`]+$/g, '');

export function normalizeServerBase(raw) {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  if (!trimmed || /\s/.test(trimmed)) return null;
  const parsed = parseUrl(trimmed);
  if (!parsed || (parsed.protocol !== 'http:' && parsed.protocol !== 'https:')) return null;
  if (parsed.username || parsed.password || parsed.search || parsed.hash) return null;
  const path = parsed.pathname.replace(/\/+$/, '');
  return `${parsed.origin}${path}`;
}

// Matches `packages/app/src/runtime/server/api.ts:9-20` and
// `packages/server/src/middleware/authorization.ts:22-38`: `?auth_token=` is
// `base64("opencode:<password>")`, while `#token=` and `?password=` are raw plaintext tokens.
export function decodeAuthToken(raw) {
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

export function extractHashAuth(rawHash) {
  const body = rawHash.startsWith('#') ? rawHash.slice(1) : '';
  if (!body) return { pairCode: null, hashToken: null, cleanHash: rawHash, stripped: false };
  const hashParams = new URLSearchParams(body);
  if (!hashParams.has('pair') && !hashParams.has('token')) {
    return { pairCode: null, hashToken: null, cleanHash: rawHash, stripped: false };
  }
  const pairCode = hashParams.get('pair')?.trim() || null;
  const rawHashToken = hashParams.get('token');
  const hashToken = rawHashToken !== null ? (rawHashToken.trim() || null) : null;
  const keptParts = body.split('&').filter(part => {
    if (!part) return false;
    const eq = part.indexOf('=');
    const rawKey = eq >= 0 ? part.slice(0, eq) : part;
    let key = rawKey;
    try { key = decodeURIComponent(rawKey.replace(/\+/g, ' ')); } catch {}
    return key !== 'pair' && key !== 'token';
  });
  return { pairCode, hashToken, cleanHash: keptParts.length ? `#${keptParts.join('&')}` : '', stripped: true };
}

// Matches `crates/opencode-runtime/src/pairing.rs::pairing_link`: accepts `<server>/auth/connect/<code>`,
// `<server>/#pair=<code>`, and QR JSON `{"code":"...","urls":["..."]}`.
export function parsePairingInput(raw) {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (trimmed.startsWith('{')) {
    let parsed = null;
    try { parsed = JSON.parse(trimmed); } catch { return null; }
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return null;
    const code = typeof parsed.code === 'string' ? parsed.code.trim() : '';
    if (!VALID_PAIR_CODE.test(code) || !Array.isArray(parsed.urls)) return null;
    const urls = [];
    for (const item of parsed.urls) {
      const normalized = normalizeServerBase(item);
      if (!normalized) return null;
      if (!urls.includes(normalized)) urls.push(normalized);
    }
    return urls.length ? { urls, code } : null;
  }
  const u = parseUrl(trimmed);
  if (!u || (u.protocol !== 'http:' && u.protocol !== 'https:') || u.username || u.password) return null;
  const match = u.pathname.match(/^(.*)\/auth\/connect\/([^/]+)\/?$/);
  if (match) {
    const code = match[2];
    if (!VALID_PAIR_CODE.test(code)) return null;
    const prefix = match[1].replace(/\/+$/, '');
    return { urls: [`${u.origin}${prefix}`], code };
  }
  if (u.hash) {
    const embedded = extractHashAuth(u.hash);
    if (embedded.pairCode && VALID_PAIR_CODE.test(embedded.pairCode)) {
      const target = normalizeServerBase(u.searchParams.get('server') ?? u.origin);
      if (target) return { urls: [target], code: embedded.pairCode };
    }
  }
  return null;
}

const isBusyState = state => (
  state.kind === 'redeeming'
  || state.kind === 'verifyingCandidate'
  || state.kind === 'verifyingPassword'
  || state.kind === 'connected'
  || state.kind === 'signedOut'
);

const REDEEM_FAILURE_RANK = {
  unreachable: 1,
  insecure: 2,
  notServer: 3,
  retryable: 4,
  forbidden: 5,
  expired: 6,
};
function mergeRedeemFailure(prev, next) {
  if (!prev) return next;
  return (REDEEM_FAILURE_RANK[next] ?? 0) > (REDEEM_FAILURE_RANK[prev] ?? 0) ? next : prev;
}

// Unified explicit connect/candidate state machine shared by `#pair=<code>` links, explicit URL
// credentials (`#token=`/`?password=`/`?auth_token=`), reload resumption of outstanding pending
// candidates, and `#connect` form submissions.
// States: `idle | redeeming | verifyingCandidate | verifyingPassword | retryableCandidate | connected | signedOut`.
// Guarantees at most one active attempt at a time and zero side effects inside the transition.
export function stepConnect(state, event) {
  if (state.kind === 'signedOut') return { state, effects: [] };
  switch (event.type) {
    case 'signOut':
      return { state: { kind: 'signedOut' }, effects: [{ type: 'abortConnect' }, { type: 'clearFirstReads' }] };
    case 'submitLink': {
      if (isBusyState(state)) return { state, effects: [] };
      if (state.kind === 'retryableCandidate' && state.candidateKind === 'pair' && event.link.code === state.code) {
        return {
          state: { kind: 'verifyingCandidate', reqId: event.reqId, source: event.source, server: state.server, token: state.token, code: state.code, candidateKind: 'pair' },
          effects: [{ type: 'verifyCandidate', reqId: event.reqId, server: state.server, token: state.token, candidateKind: 'pair' }],
        };
      }
      if (event.cachedCandidate?.server && event.cachedCandidate?.token) {
        return {
          state: { kind: 'verifyingCandidate', reqId: event.reqId, source: event.source, server: event.cachedCandidate.server, token: event.cachedCandidate.token, code: event.link.code, candidateKind: 'pair' },
          effects: [
            { type: 'storeCandidate', server: event.cachedCandidate.server, token: event.cachedCandidate.token, code: event.link.code, candidateKind: 'pair' },
            { type: 'verifyCandidate', reqId: event.reqId, server: event.cachedCandidate.server, token: event.cachedCandidate.token, candidateKind: 'pair' },
          ],
        };
      }
      const targetBase = event.link.urls[0] ?? '';
      return {
        state: { kind: 'redeeming', reqId: event.reqId, source: event.source, link: event.link, urlIndex: 0, targetBase, bestFailure: null },
        effects: [{ type: 'redeemAttempt', reqId: event.reqId, urlIndex: 0, base: targetBase, code: event.link.code }],
      };
    }
    case 'submitUrlCandidate': {
      if (isBusyState(state)) return { state, effects: [] };
      // Persist the explicit URL candidate before probing so non-auth failures (redirect, HTML
      // maintenance page, malformed JSON, 503, timeout) remain retryable even after URL stripping.
      return {
        state: { kind: 'verifyingCandidate', reqId: event.reqId, source: 'url', server: event.server, token: event.token, code: null, candidateKind: 'url' },
        effects: [
          { type: 'storeCandidate', server: event.server, token: event.token, code: null, candidateKind: 'url' },
          { type: 'verifyCandidate', reqId: event.reqId, server: event.server, token: event.token, candidateKind: 'url' },
        ],
      };
    }
    case 'resumeCandidate': {
      if (isBusyState(state) || !event.server || !event.token) return { state, effects: [] };
      const candidateKind = event.candidateKind === 'url' ? 'url' : 'pair';
      return {
        state: { kind: 'verifyingCandidate', reqId: event.reqId, source: 'reload', server: event.server, token: event.token, code: event.code ?? null, candidateKind },
        effects: [
          { type: 'verifyCandidate', reqId: event.reqId, server: event.server, token: event.token, candidateKind },
        ],
      };
    }
    case 'retryVerify': {
      if (state.kind === 'retryableCandidate') {
        return {
          state: { kind: 'verifyingCandidate', reqId: event.reqId, source: event.source, server: state.server, token: state.token, code: state.code, candidateKind: state.candidateKind },
          effects: [{ type: 'verifyCandidate', reqId: event.reqId, server: state.server, token: state.token, candidateKind: state.candidateKind }],
        };
      }
      if (state.kind === 'idle' && event.server && event.token) {
        const candidateKind = event.candidateKind === 'url' ? 'url' : 'pair';
        return {
          state: { kind: 'verifyingCandidate', reqId: event.reqId, source: event.source, server: event.server, token: event.token, code: event.code ?? null, candidateKind },
          effects: [
            { type: 'storeCandidate', server: event.server, token: event.token, code: event.code ?? null, candidateKind },
            { type: 'verifyCandidate', reqId: event.reqId, server: event.server, token: event.token, candidateKind },
          ],
        };
      }
      return { state, effects: [] };
    }
    case 'submitPassword': {
      if (isBusyState(state)) return { state, effects: [] };
      return {
        state: { kind: 'verifyingPassword', reqId: event.reqId, source: 'form', server: event.server, typed: event.typed },
        effects: [{ type: 'verifyPassword', reqId: event.reqId, server: event.server, typed: event.typed }],
      };
    }
    case 'redeemSucceeded': {
      if (state.kind !== 'redeeming' || state.reqId !== event.reqId) return { state, effects: [] };
      if (event.urlIndex !== undefined && event.urlIndex !== state.urlIndex) return { state, effects: [] };
      // Keep the unverified candidate separate from the verified session slot until /api/info succeeds.
      return {
        state: { kind: 'verifyingCandidate', reqId: event.reqId, source: state.source, server: event.server, token: event.token, code: state.link.code, candidateKind: 'pair' },
        effects: [
          { type: 'storeCandidate', server: event.server, token: event.token, code: state.link.code, candidateKind: 'pair' },
          { type: 'verifyCandidate', reqId: event.reqId, server: event.server, token: event.token, candidateKind: 'pair' },
        ],
      };
    }
    case 'redeemFailed': {
      if (state.kind !== 'redeeming' || state.reqId !== event.reqId) return { state, effects: [] };
      if (event.urlIndex !== undefined && event.urlIndex !== state.urlIndex) return { state, effects: [] };
      if (event.reason === 'aborted') {
        return { state: { kind: 'idle' }, effects: [] };
      }
      if (event.reason === 'expired') {
        return {
          state: { kind: 'idle' },
          effects: [{ type: 'showError', source: state.source, server: state.targetBase, reason: 'expired', isPairing: true }],
        };
      }
      const bestFailure = mergeRedeemFailure(state.bestFailure, event.reason);
      const nextIndex = state.urlIndex + 1;
      if (nextIndex < state.link.urls.length) {
        const nextBase = state.link.urls[nextIndex];
        return {
          state: { ...state, urlIndex: nextIndex, targetBase: nextBase, bestFailure },
          effects: [{ type: 'redeemAttempt', reqId: state.reqId, urlIndex: nextIndex, base: nextBase, code: state.link.code }],
        };
      }
      // Redemption sent no existing stored token, so leave any stored sessions untouched.
      return {
        state: { kind: 'idle' },
        effects: [{ type: 'showError', source: state.source, server: state.link.urls[0] ?? state.targetBase, reason: bestFailure ?? event.reason, isPairing: true }],
      };
    }
    case 'candidateVerifySucceeded': {
      if (state.kind !== 'verifyingCandidate' || state.reqId !== event.reqId) return { state, effects: [] };
      const finalToken = event.token ?? state.token;
      const effects = [];
      if (authOf(finalToken) !== authOf(state.token)) effects.push({ type: 'clearFirstReads' });
      effects.push({ type: 'promoteToken', server: state.server, token: finalToken });
      effects.push({ type: 'connect', server: state.server, token: finalToken });
      return { state: { kind: 'connected', server: state.server, token: finalToken }, effects };
    }
    case 'candidateVerifyFailed': {
      if (state.kind !== 'verifyingCandidate' || state.reqId !== event.reqId) return { state, effects: [] };
      if (event.reason === 'aborted') {
        return { state: { kind: 'idle' }, effects: [{ type: 'clearFirstReads' }] };
      }
      // Revoke an unverified candidate ONLY on definitive credential refusal (401/403). For
      // non-auth failures (transient 408/429/5xx, network timeout, temporary redirect, HTML
      // maintenance page, malformed 200), keep the candidate bound to its server for retry.
      if (event.reason === 'password') {
        const effects = [{ type: 'clearFirstReads' }];
        if (state.candidateKind === 'url') {
          effects.push({ type: 'revokeRejectedToken', server: state.server, rejectedAuth: authOf(state.token) });
          effects.push({ type: 'reportRefused', server: state.server, typed: state.token, stageName: 'open', diagSource: 'address' });
        } else {
          effects.push({ type: 'revokeCandidate', server: state.server, rejectedAuth: authOf(state.token) });
        }
        effects.push({ type: 'showError', source: state.source, server: state.server, reason: event.reason, token: state.token, isPairing: state.candidateKind === 'pair' });
        return { state: { kind: 'idle' }, effects };
      }
      return {
        state: { kind: 'retryableCandidate', source: state.source, server: state.server, token: state.token, code: state.code, candidateKind: state.candidateKind, reason: event.reason },
        effects: [
          { type: 'clearFirstReads' },
          { type: 'showError', source: state.source, server: state.server, reason: event.reason, keepToken: true, isPairing: state.candidateKind === 'pair' },
        ],
      };
    }
    case 'passwordVerifySucceeded': {
      if (state.kind !== 'verifyingPassword' || state.reqId !== event.reqId) return { state, effects: [] };
      const effects = [];
      if (authOf(event.token) !== authOf(state.typed)) effects.push({ type: 'clearFirstReads' });
      if (event.token) effects.push({ type: 'promoteToken', server: state.server, token: event.token });
      else effects.push({ type: 'setAuthHint', server: state.server, required: false });
      effects.push({ type: 'retireCandidate', server: state.server });
      effects.push({ type: 'connect', server: state.server, token: event.token });
      return { state: { kind: 'connected', server: state.server, token: event.token }, effects };
    }
    case 'passwordVerifyFailed': {
      if (state.kind !== 'verifyingPassword' || state.reqId !== event.reqId) return { state, effects: [] };
      if (event.reason === 'aborted') {
        return { state: { kind: 'idle' }, effects: [{ type: 'clearFirstReads' }] };
      }
      const effects = [{ type: 'clearFirstReads' }];
      if (event.reason === 'password') {
        effects.push({ type: 'setAuthHint', server: state.server, required: true });
        effects.push({ type: 'revokeRejectedToken', server: state.server, rejectedAuth: authOf(state.typed) });
        if (state.typed) effects.push({ type: 'reportRefused', server: state.server, typed: state.typed, stageName: 'form', diagSource: 'form' });
      }
      effects.push({ type: 'showError', source: 'form', server: state.server, reason: event.reason, token: state.typed, isPairing: false });
      return { state: { kind: 'idle' }, effects };
    }
    case 'reset':
      return state.kind === 'connected' ? { state, effects: [] } : { state: { kind: 'idle' }, effects: [] };
    default:
      return { state, effects: [] };
  }
}

// Matches `packages/server/src/handlers/server.ts:46-61`: `GET /auth/connect/:code` with
// `Accept: application/json` redeems the code and returns `{ token }` with zero cookies.
export async function redeemPairingCode(base, code, signal = null) {
  const cleanBase = normalizeBase(base);
  const cleanCode = (code ?? '').trim();
  if (signal?.aborted) return { kind: 'aborted' };
  if (!cleanBase || !VALID_PAIR_CODE.test(cleanCode)) return { kind: 'notServer' };
  if (isBlockedHttp(cleanBase)) return { kind: 'insecure' };
  const controller = new AbortController();
  const onAbort = () => controller.abort();
  if (signal) signal.addEventListener('abort', onAbort, { once: true });
  const timer = setTimeout(() => controller.abort(), REDEEM_TIMEOUT_MS);
  try {
    const redeemUrl = `${cleanBase}/auth/connect/${encodeURIComponent(cleanCode)}`;
    const response = await fetch(redeemUrl, {
      method: 'GET',
      headers: { Accept: 'application/json' },
      credentials: 'omit',
      cache: 'no-store',
      redirect: 'manual',
      signal: controller.signal,
    });
    if (signal?.aborted) {
      response.body?.cancel().catch(() => {});
      return { kind: 'aborted' };
    }
    if (response.type === 'opaqueredirect' || (response.status >= 300 && response.status < 400)) return { kind: 'notServer' };
    if (response.status === 401 || response.status === 410) return { kind: 'expired' };
    if (response.status === 403) return { kind: 'forbidden' };
    if (isRetryableHttpStatus(response.status)) return { kind: 'retryable' };
    if (!response.ok) return { kind: 'notServer' };
    const contentType = response.headers.get('content-type') ?? '';
    if (contentType && !/\bjson\b/i.test(contentType)) return { kind: 'notServer' };
    const done = await readBoundedBody(response, redeemUrl, REDEEM_MAX_BYTES);
    if (signal?.aborted) return { kind: 'aborted' };
    if (done.exceeded) return { kind: 'notServer' };
    let body = null;
    try { body = JSON.parse(new TextDecoder().decode(done.body)); } catch {}
    const token = (typeof body?.token === 'string' ? body.token : typeof body?.data?.token === 'string' ? body.data.token : '').trim();
    if (!token) return { kind: 'notServer' };
    return { kind: 'ok', server: cleanBase, token };
  } catch {
    return signal?.aborted ? { kind: 'aborted' } : { kind: 'unreachable' };
  } finally {
    clearTimeout(timer);
    if (signal) signal.removeEventListener('abort', onAbort);
  }
}

export async function redeemPairingLink(link, signal = null) {
  let bestFailure = null;
  for (const base of link.urls) {
    if (signal?.aborted) return { kind: 'aborted' };
    const res = await redeemPairingCode(base, link.code, signal);
    if (res.kind === 'ok' || res.kind === 'aborted' || res.kind === 'expired') return res;
    bestFailure = mergeRedeemFailure(bestFailure, res.kind);
  }
  return { kind: bestFailure ?? 'unreachable' };
}