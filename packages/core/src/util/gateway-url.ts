/**
 * A gateway's URL as entered, for comparing and building request URLs: http(s) only, without its query, hash or
 * trailing slashes, and without `suffix`, the path its clients add to it.
 */
export function gatewayURL(input: unknown, suffix: string) {
  if (typeof input !== "string") return undefined
  const url = URL.parse(input.trim())
  if (!url || (url.protocol !== "http:" && url.protocol !== "https:")) return undefined
  const path = `${url.origin}${url.pathname}`.replace(/\/+$/, "")
  return path.endsWith(suffix) ? path.slice(0, -suffix.length) : path
}
