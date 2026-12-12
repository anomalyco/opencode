/**
 * The element id a URL fragment names (`location.hash`, a link's `hash`), without its `#`. A fragment
 * that isn't valid percent-encoding (`#100%`) names its raw text instead of throwing, so an address
 * nothing on the page matches never stops the page's script.
 */
export function fragmentId(hash: string) {
  const raw = hash.startsWith("#") ? hash.slice(1) : hash
  try {
    return decodeURIComponent(raw)
  } catch {
    return raw
  }
}
