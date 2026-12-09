import { sameMediaFile } from "../components/markdown-image"
import type { MediaStrip } from "./experiment"

type Named = {
  readonly name?: string | null
  readonly callID: string
  readonly index: number
  readonly uri: string
  readonly mime?: string
}

/** A tool call's images without those a reply of the turn shows instead, which `named` lists. */
export function shownToolImages<T extends Named>(images: readonly T[], named: readonly string[]) {
  if (named.length === 0) return images

  return images.filter((image) => !image.name || !named.some((file) => sameMediaFile(file, image.name ?? "")))
}

/** Whether two lists hold the same images, to the fields a tile shows, so an update that changed none changes nothing. */
export function sameToolImages(a: readonly Named[], b: readonly Named[]) {
  return (
    a.length === b.length &&
    a.every((image, index) => {
      const other = b[index]

      return (
        !!other &&
        image.callID === other.callID &&
        image.index === other.index &&
        image.uri === other.uri &&
        image.name === other.name &&
        image.mime === other.mime
      )
    })
  )
}

/**
 * How large a tool image's tile stands: every tile large, or only those a reply of the turn names (`promoted`), which
 * are the results where the rest are checks. Undefined keeps the small tile.
 */
export function toolImageSize(name: string | null | undefined, strip: MediaStrip, promoted: readonly string[]) {
  if (strip === "large") return "large"

  if (strip === "named" && name && promoted.some((other) => sameMediaFile(other, name))) return "named"
}
