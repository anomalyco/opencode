import type { HttpMiddleware } from "./route/executor.js"

// Runtime-only state of a `Media.Asset`, kept off the asset so it stays plain data: what a `url` source downloads
// with, and the payload forms read so far. Every protocol lowering re-reads the same payload, so they are cached. The
// cache is check-then-set (concurrent first reads of a `url` source may both download) and never shows in `source`.
export interface AssetState {
  readonly headers?: Record<string, string>
  readonly middleware?: HttpMiddleware
  bytes?: Uint8Array
  base64?: string
}

export const assetState = new WeakMap<object, AssetState>()

export const stateOf = (asset: object): AssetState => {
  const found = assetState.get(asset)
  if (found !== undefined) return found
  const created: AssetState = {}
  assetState.set(asset, created)
  return created
}
