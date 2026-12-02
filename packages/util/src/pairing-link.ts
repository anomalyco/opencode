import { base64ToBytes, bytesToBase64 } from "./base64.js"

// Pairing QR codes open this page. opencode.ai serves an apple-app-site-association file that lets the OpenCode iOS
// app claim it, so any camera app opens the code in the app. The single-use code, reachable server addresses, and
// optional server name ride in the fragment as base64url JSON, which a browser never sends to a server.
const PAGE = "https://opencode.ai/pair"
const PAGE_ORIGIN = "https://opencode.ai"

// The longest link a pairing QR code carries: QR version 11 at the lowest error correction, 61 modules wide, which
// a phone reads from a terminal and which fits beside the TUI's links. Usually four or five addresses.
const QR_LINK_BYTES = 321

const UNLIKELY = 5
const IPV4_LOOPBACK = /^127(?:\.(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)){3}$/

export type PairPageInput = {
  readonly code: string
  readonly urls: readonly string[]
  readonly name?: string
}

/** The https link a pairing QR code carries. */
export function pairPageLink(input: PairPageInput) {
  const name = input.name?.trim()
  const payload = name ? { code: input.code, urls: input.urls, name } : { code: input.code, urls: input.urls }
  const json = new TextEncoder().encode(JSON.stringify(payload))
  const base64url = bytesToBase64(json).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "")

  return `${PAGE}#${base64url}`
}

/**
 * The link for a pairing QR code: the reachable addresses that fit, in their original order, or undefined when there
 * are none or not even one fits. A machine with many network interfaces (container bridges, for instance) lists more
 * addresses than a scannable code holds, so the remote access address and the likeliest networks go in first.
 */
export function pairingQRLink(input: PairPageInput) {
  const all = reachableURLs(input.urls)
  // Likely container bridges and link-local addresses only go in when nothing likelier does.
  const likely = all.filter((url) => rank(url) < UNLIKELY)
  const reachable = likely.length ? likely : all
  const withName = fitQRLink(input.code, reachable, input.name)
  if (withName !== undefined || !input.name?.trim()) return withName
  return fitQRLink(input.code, reachable, undefined)
}

function fitQRLink(code: string, reachable: readonly string[], name: string | undefined) {
  const kept = new Set<string>()
  const link = () => pairPageLink({ code, urls: reachable.filter((url) => kept.has(url)), name })

  for (const url of reachable.toSorted((a, b) => rank(a) - rank(b))) {
    kept.add(url)
    // The link is ASCII, so its length is its size in bytes.
    if (link().length > QR_LINK_BYTES) kept.delete(url)
  }

  return kept.size ? link() : undefined
}

// Lower first: the remote access address works anywhere, a tailnet address off the local network, and 172.16.0.0/12
// is where Docker and most container runtimes put their bridges.
function rank(value: string) {
  const url = parse(value)
  if (!url) return UNLIKELY
  if (url.protocol === "https:") return 0
  const octets = /^(\d+)\.(\d+)\.\d+\.\d+$/.exec(url.hostname)?.slice(1).map(Number)
  if (octets?.[0] === 100 && octets[1] >= 64 && octets[1] < 128) return 1
  if (octets?.[0] === 192 && octets[1] === 168) return 2
  if (octets?.[0] === 10) return 3
  if (octets?.[0] === 172 && octets[1] >= 16 && octets[1] < 32) return UNLIKELY
  if (octets?.[0] === 169 && octets[1] === 254) return UNLIKELY
  if (/^\[fe[89ab]/i.test(url.hostname)) return UNLIKELY
  return 4
}

/** Whether a URL hostname addresses only the machine itself or an unspecified bind address. */
export function isLoopbackHost(hostname: string) {
  const normalized = hostname.toLowerCase().replace(/\.$/, "")
  return (
    normalized === "" ||
    normalized === "localhost" ||
    normalized.endsWith(".localhost") ||
    normalized === "::1" ||
    normalized === "[::1]" ||
    normalized === "0.0.0.0" ||
    normalized === "::" ||
    normalized === "[::]" ||
    normalized.startsWith("[::ffff:7f") ||
    normalized.startsWith("::ffff:7f") ||
    normalized.startsWith("[::ffff:127.") ||
    normalized.startsWith("::ffff:127.") ||
    IPV4_LOOPBACK.test(normalized)
  )
}

/**
 * The server origins another device can reach: HTTP(S) without credentials, query or fragment, normalized to origin
 * and deduplicated. Loopback addresses are useless to the device scanning the code.
 */
export function reachableURLs(urls: readonly string[]) {
  const seen = new Set<string>()
  const result: string[] = []

  for (const value of urls) {
    const url = parse(value)
    if (!url || (url.protocol !== "http:" && url.protocol !== "https:")) continue
    if (url.username || url.password || url.port === "0" || url.href.includes("?") || url.href.includes("#")) continue
    if (isLoopbackHost(url.hostname)) continue
    if (seen.has(url.origin)) continue
    seen.add(url.origin)
    result.push(url.origin)
  }

  return result
}

/** The {"code","urls","name"?} JSON a pair page link carries, unvalidated, or undefined for any other text. */
export function pairPagePayload(value: string) {
  const trimmed = value.trim()
  if (/^https:\/\/opencode\.ai:/i.test(trimmed) || trimmed.split("#", 1)[0]?.includes("?")) return
  const url = parse(trimmed)

  if (!url || url.origin !== PAGE_ORIGIN || (url.pathname !== "/pair" && url.pathname !== "/pair/")) return
  if (url.username || url.password || url.port || url.search) return
  const fragment = url.hash.slice(1)

  if (!/^[A-Za-z0-9_-]+={0,2}$/.test(fragment)) return
  const base64 = fragment.replace(/=+$/, "").replaceAll("-", "+").replaceAll("_", "/")

  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(
      base64ToBytes(base64 + "=".repeat((4 - (base64.length % 4)) % 4)),
    )
  } catch {
    return
  }
}

// URL.parse is missing from Safari before 18.
function parse(value: string) {
  try {
    return new URL(value)
  } catch {
    return
  }
}
