export function getFilename(path: string | undefined) {
  if (!path) return ""
  const trimmed = path.replace(/[/\\]+$/, "")
  const index = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"))
  return trimmed.slice(index + 1)
}

export function getDirectory(path: string | undefined) {
  if (!path) return ""
  const trimmed = path.replace(/[/\\]+$/, "")
  const parts = trimmed.split(/[/\\]/)
  return parts.slice(0, parts.length - 1).join("/") + "/"
}

export function getFilenameTruncated(path: string | undefined, maxLength = 20) {
  const filename = getFilename(path)
  if (filename.length <= maxLength) return filename
  const lastDot = filename.lastIndexOf(".")
  const extension = lastDot <= 0 ? "" : filename.slice(lastDot)
  const available = maxLength - extension.length - 1
  if (available <= 0) return filename.slice(0, maxLength - 1) + "…"
  return filename.slice(0, available) + "…" + extension
}

export function truncateMiddle(text: string, maxLength = 20) {
  if (maxLength <= 0) return ""
  if (text.length <= maxLength) return text
  const available = maxLength - 1
  const start = Math.ceil(available / 2)
  const end = Math.floor(available / 2)
  if (end <= 0) return text.slice(0, start) + "…"
  return text.slice(0, start) + "…" + text.slice(-end)
}

const isDrive = (value: string) => {
  if (value.length !== 2) return false
  const code = value.charCodeAt(0)
  return value[1] === ":" && ((code >= 65 && code <= 90) || (code >= 97 && code <= 122))
}

const trimTrailingSlashes = (value: string) => {
  for (let i = value.length - 1; i >= 0; i--) {
    if (value[i] !== "/") return value.slice(0, i + 1)
  }
  return ""
}

const isWindowsPath = (value: string) => value[1] === ":" || value.startsWith("\\\\")

/** A comparable form of a directory path: forward slashes for Windows paths, no trailing slash except on roots. */
export function comparablePath(path: string) {
  const value = isWindowsPath(path) ? path.replaceAll("\\", "/") : path
  const trimmed = trimTrailingSlashes(value)
  if (!trimmed && value.startsWith("/")) return "/"
  if (isDrive(trimmed)) return `${trimmed}/`
  return trimmed
}

/** Like `comparablePath`, plus case-insensitive normalization for Windows drive and UNC paths. */
export function comparablePathKey(path: string) {
  const key = comparablePath(path)
  return /^[a-z]:\//i.test(key) || key.startsWith("//") ? key.toLowerCase() : key
}

/** `child` is `parent` or inside it. Windows drive and UNC paths compare case-insensitively. */
export function containsDirectory(parent: string, child: string) {
  const root = comparablePathKey(parent)
  const target = comparablePathKey(child)
  return target === root || target.startsWith(root.endsWith("/") ? root : `${root}/`)
}

export function sameDirectory(a: string, b: string) {
  return containsDirectory(a, b) && containsDirectory(b, a)
}

/**
 * `child` relative to `parent` with `/` separators ("" when they are the same directory), or undefined when
 * `child` is outside `parent`. Segments are compared after `comparablePath` normalization instead of
 * `path.relative`, so a POSIX-style root git may report under Cygwin/MSYS (`/home/user/probe`) still matches
 * the same directory spelled as a Windows drive path (`D:/home/user/probe`), and Windows drive paths compare
 * case-insensitively. A drive present on only one side is ignored; two different drives never match.
 */
export function subpath(parent: string, child: string) {
  const root = comparablePath(parent)
  const target = comparablePath(child)
  const fold = (value: string) => /^[a-z]:\//i.test(value) || value.startsWith("//")
  const foldCase = fold(root) || fold(target)
  const segments = (value: string) => [
    ...(value.startsWith("//") ? ["//"] : []),
    ...value.split("/").filter((part) => part !== "" && part !== "."),
  ]
  const same = (a: string, b: string) => (foldCase ? a.toLowerCase() === b.toLowerCase() : a === b)
  const rootParts = segments(root)
  const targetParts = segments(target)
  const rootDrive = rootParts[0] !== undefined && isDrive(rootParts[0]) ? rootParts[0] : undefined
  const targetDrive = targetParts[0] !== undefined && isDrive(targetParts[0]) ? targetParts[0] : undefined
  if (rootDrive && targetDrive && !same(rootDrive, targetDrive)) return undefined
  const rootSegments = rootDrive && !targetDrive ? rootParts.slice(1) : rootParts
  const targetSegments = targetDrive && !rootDrive ? targetParts.slice(1) : targetParts
  if (targetSegments.length < rootSegments.length) return undefined
  if (rootSegments.some((part, index) => !same(part, targetSegments[index]))) return undefined
  return targetSegments.slice(rootSegments.length).join("/")
}

const MACHINE_NAME = /^[a-z][a-z0-9-]{1,62}$/
const WORKSPACE_ID = /^wrk_[A-Za-z0-9_-]+$/

/**
 * Splits a machine path, `gpu:/work/a.png`, `gpu:~/a.png` or `win:C:\a.png`, or a workspace one, `wrk_…:/a.png`, into
 * its machine and path, as the server's `EnvironmentPath.parse` reads it. A Windows drive (`C:\a`), a URL, `local:` or a
 * relative rest is not one, nor a rest that starts with two slashes or backslashes, a network share or device path the
 * server refuses. `test/fixtures/machine-paths.json` holds the cases every client checks against.
 */
export function parseMachinePath(text: string) {
  const colon = text.indexOf(":")
  if (colon <= 1) return
  const machine = text.slice(0, colon)
  const path = text.slice(colon + 1)
  if (machine === "local" || /^[\\/]{2}/.test(path)) return
  // As the server roots them: a workspace takes `/`, `~` and `~/`; a machine also a drive and `~\`, on Windows.
  if (
    WORKSPACE_ID.test(machine)
      ? !/^(?:\/|~(?:$|\/))/.test(path)
      : !MACHINE_NAME.test(machine) || !/^(?:\/|~(?:$|[\\/])|[A-Za-z]:[\\/])/.test(path)
  )
    return
  return { machine, path }
}

export function isMachinePath(text: string) {
  return parseMachinePath(text) !== undefined
}

/** The server URL that reads a machine file, or lists a machine directory, with Windows separators as `/`. */
export function machineFileURL(server: string, text: string, action: "read" | "list" = "read") {
  const parsed = parseMachinePath(text)
  if (!parsed) return
  // Only drive and `~\` paths are Windows ones: a POSIX name may hold a `\`.
  const path = /^(?:[A-Za-z]:|~\\)/.test(parsed.path) ? parsed.path.replaceAll("\\", "/") : parsed.path
  const query = new URLSearchParams({ path: `${parsed.machine}:${path}` })
  return `${server.replace(/\/+$/, "")}/api/experimental/machine/file/${action}?${query}`
}

export function encodeFilePath(filepath: string): string {
  // Normalize Windows paths: convert backslashes to forward slashes
  const normalized = filepath.replace(/\\/g, "/")

  // Handle Windows absolute paths (D:/path -> /D:/path for proper file:// URLs)
  const rooted = /^[A-Za-z]:/.test(normalized) ? "/" + normalized : normalized

  // Encode each path segment (preserving forward slashes as path separators)
  // Keep the colon in Windows drive letters (`/C:/...`) so downstream file URL parsers
  // can reliably detect drives.
  return rooted
    .split("/")
    .map((segment, index) => {
      if (index === 1 && /^[A-Za-z]:$/.test(segment)) return segment
      return encodeURIComponent(segment)
    })
    .join("/")
}

const MAX_LINE_NUMBER = 1_000_000

const lineHashPattern = /^#L(\d+)(?:C\d+)?(?:-L?(\d+)(?:C\d+)?)?$/i

const lineHashSuffixPattern = /^(.*?)#L(\d+)(?:C\d+)?(?:-L?(\d+)(?:C\d+)?)?$/i

const lineColonSuffixPattern = /^(.*?):(\d+)(?::\d+)?(?:-(\d+)(?::\d+)?)?:?$/

function toLineRange(first: number, second: number) {
  if (
    !Number.isSafeInteger(first) ||
    !Number.isSafeInteger(second) ||
    first < 1 ||
    second < 1 ||
    first > MAX_LINE_NUMBER ||
    second > MAX_LINE_NUMBER
  ) {
    return undefined
  }

  return {
    start: Math.min(first, second),
    end: Math.max(first, second),
  }
}

export function isLineRangeHash(hash: string) {
  return lineHashPattern.test(hash)
}

export function parsePathLineSuffix(input: string) {
  const hashMatch = input.match(lineHashSuffixPattern)

  if (hashMatch) {
    const first = Number(hashMatch[2])
    const second = hashMatch[3] ? Number(hashMatch[3]) : first

    return {
      path: hashMatch[1] ?? "",
      selection: toLineRange(first, second),
    }
  }

  const colonMatch = input.match(lineColonSuffixPattern)

  if (colonMatch && !/^[a-z]:?$/i.test(colonMatch[1] ?? "")) {
    const first = Number(colonMatch[2])
    const second = colonMatch[3] ? Number(colonMatch[3]) : first

    return {
      path: colonMatch[1] ?? "",
      selection: toLineRange(first, second),
    }
  }

  return { path: input, selection: undefined }
}
