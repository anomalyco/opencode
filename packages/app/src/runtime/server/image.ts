import { getDirectory, getFilename, isMachinePath } from "@opencode/util/path"
import type { OpenCodeClient } from "@opencode/client/promise"
import { Predicate } from "effect"

const imageTypes = new Map([
  ["png", "image/png"],
  ["jpeg", "image/jpeg"],
  ["jpg", "image/jpeg"],
  ["gif", "image/gif"],
  ["webp", "image/webp"],
  ["svg", "image/svg+xml"],
  ["avif", "image/avif"],
  ["bmp", "image/bmp"],
  ["ico", "image/x-icon"],
])

const mediaTypes = new Map([
  ["mp4", "video/mp4"],
  ["m4v", "video/mp4"],
  ["mov", "video/quicktime"],
  ["webm", "video/webm"],
  ["ogv", "video/ogg"],
  ["mp3", "audio/mpeg"],
  ["wav", "audio/wav"],
  ["ogg", "audio/ogg"],
  ["opus", "audio/ogg"],
  ["m4a", "audio/mp4"],
  ["aac", "audio/aac"],
  ["flac", "audio/flac"],
])

/**
 * Reads a local image a message names, or with `media` also a video or audio file. With `lookup`, a path that has no
 * file is also looked for in the places agents commonly mean. With `missingIsEmpty`, a file found nowhere reads as
 * nothing rather than failing, so it is not read again and again.
 */
export async function readLocalImage(
  api: Pick<OpenCodeClient, "file" | "experimental">,
  directory: string,
  path: string,
  signal: AbortSignal,
  options?: { readonly lookup?: boolean; readonly missingIsEmpty?: boolean; readonly media?: boolean },
): Promise<Blob | undefined> {
  const drive = /^[a-z]:[\\/]/i.test(path)
  const machine = isMachinePath(path)

  if (/^[\\/]{2}/.test(path) || (!drive && !machine && /^[a-z][a-z\d+.-]*:/i.test(path))) return
  const extension = path.match(/\.([^./]+)$/)?.[1]?.toLowerCase() ?? ""
  const type = imageTypes.get(extension) ?? (options?.media ? mediaTypes.get(extension) : undefined)

  if (!type) return

  // A file found nowhere is no failure then: there is nothing to read again.
  const orMissing = <T>(reading: Promise<T>) =>
    reading.catch((error) =>
      options?.missingIsEmpty && Predicate.isTagged(error, "FileNotFoundError") ? undefined : Promise.reject(error),
    )

  if (machine) {
    const bytes = await orMissing(api.experimental.machine.file.read({ path }, { signal }))

    return bytes ? new Blob([new Uint8Array(bytes)], { type }) : undefined
  }

  const read = (request: ReturnType<typeof readTargets>[number]) => api.file.read(request, { signal })
  const [written, ...fallbacks] = readTargets(directory, path, !!options?.lookup)

  // A fallback runs only once the one before it failed. When none has the file, the path as written decides the error.
  const first = read(written)

  const bytes = await orMissing(
    fallbacks.reduce((result, request) => result.catch(() => read(request)), first).catch(() => first),
  )

  if (!bytes) return

  return new Blob([new Uint8Array(bytes)], { type })
}

/**
 * Where to look for a path, in order: as written, then the stitched forms agents get wrong. An absolute path may be
 * rooted at the project (`/out/a.png`), and either kind may repeat the project folder (`project/out/a.png`) or name it
 * in another checkout (`/workspace/project/out/a.png`).
 */
function readTargets(directory: string, path: string, lookup: boolean) {
  // As before the lookup: a drive or a leading `/` makes a path absolute, and `\\out\\a.png` is the project's.
  const absolute = /^[a-z]:[\\/]/i.test(path) || path.startsWith("/")

  // Without the lookup a path is read as written: absolute files from their parent, the rest from the project.
  if (!lookup)
    return [
      absolute
        ? { path: getFilename(path), location: { directory: getDirectory(path) } }
        : { path, location: { directory } },
    ]

  // The server does not report a home folder; the project's own path names it.
  const home = directory.replace(/\\/g, "/").match(/^(?:[a-z]:)?\/(?:Users|home)\/[^/]+/i)?.[0]
  const written = home && /^~[\\/]/.test(path) ? home + path.slice(1) : path
  const rooted = /^(?:[a-z]:)?[\\/]/i.test(written)

  const parts = written
    .replace(/^[a-z]:/i, "")
    .split(/[\\/]/)
    .filter((part) => part && part !== ".")

  const project = parts.slice(0, -1).lastIndexOf(getFilename(directory))

  const targets = [
    // Scope absolute files to their parent, including files outside the project.
    rooted
      ? { path: getFilename(written), location: { directory: getDirectory(written) } }
      : { path: written, location: { directory } },
    ...(rooted ? [{ path: parts.join("/"), location: { directory } }] : []),
    ...(project === -1 ? [] : [{ path: parts.slice(project + 1).join("/"), location: { directory } }]),
  ]

  // Two places that name one file are read once: a path inside the project is both as written and under the project.
  const file = (target: (typeof targets)[number]) =>
    `${target.location.directory.replace(/\\/g, "/").replace(/\/$/, "")}/${target.path}`

  return targets.filter((target, index) => targets.findIndex((other) => file(other) === file(target)) === index)
}
