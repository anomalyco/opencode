import { isMachinePath, parseMachinePath } from "@opencode/util/path"

export function stripFileProtocol(input: string) {
  if (!input.startsWith("file://")) return input

  return input.slice("file://".length)
}

export function stripQueryAndHash(input: string) {
  const hashIndex = input.indexOf("#")
  const queryIndex = input.indexOf("?")

  if (hashIndex !== -1 && queryIndex !== -1) {
    return input.slice(0, Math.min(hashIndex, queryIndex))
  }

  if (hashIndex !== -1) return input.slice(0, hashIndex)

  if (queryIndex !== -1) return input.slice(0, queryIndex)

  return input
}

export function unquoteGitPath(input: string) {
  if (!input.startsWith('"')) return input

  if (!input.endsWith('"')) return input
  const body = input.slice(1, -1)
  const bytes: number[] = []

  for (let i = 0; i < body.length; i++) {
    const char = body[i]!

    if (char !== "\\") {
      bytes.push(char.charCodeAt(0))
      continue
    }

    const next = body[i + 1]

    if (!next) {
      bytes.push("\\".charCodeAt(0))
      continue
    }

    if (next >= "0" && next <= "7") {
      const chunk = body.slice(i + 1, i + 4)
      const match = chunk.match(/^[0-7]{1,3}/)

      if (!match) {
        bytes.push(next.charCodeAt(0))
        i++
        continue
      }

      bytes.push(parseInt(match[0], 8))
      i += match[0].length
      continue
    }

    const escaped =
      next === "n"
        ? "\n"
        : next === "r"
          ? "\r"
          : next === "t"
            ? "\t"
            : next === "b"
              ? "\b"
              : next === "f"
                ? "\f"
                : next === "v"
                  ? "\v"
                  : next === "\\" || next === '"'
                    ? next
                    : undefined

    bytes.push((escaped ?? next).charCodeAt(0))
    i++
  }

  return new TextDecoder().decode(new Uint8Array(bytes))
}

export function decodeFilePath(input: string) {
  try {
    return decodeURIComponent(input)
  } catch {
    return input
  }
}

export function splitMachineFile(input: string) {
  const parsed = parseMachinePath(input)

  if (!parsed) return undefined
  const windows = /^(?:[A-Za-z]:|~\\)/.test(parsed.path)
  const trimmed = windows ? parsed.path.replace(/[\\/]+$/, "") : parsed.path.replace(/\/+$/, "")
  const separator = windows ? Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\")) : trimmed.lastIndexOf("/")

  if (separator === -1) return undefined
  const parent = trimmed.slice(0, separator + 1)

  return {
    directory: `${parsed.machine}:${windows ? parent.replaceAll("\\", "/") : parent}`,
    name: trimmed.slice(separator + 1),
    windows,
  }
}

export function machineFileMatches(entryPath: string, target: { readonly name: string; readonly windows: boolean }) {
  const parsed = parseMachinePath(entryPath)

  if (!parsed) return false
  const slash = parsed.path.lastIndexOf("/")
  const entryName = slash === -1 ? parsed.path : parsed.path.slice(slash + 1)

  if (target.windows || /^[A-Za-z]:/.test(parsed.path)) return entryName.toLowerCase() === target.name.toLowerCase()

  return entryName === target.name
}

export function createPathHelpers(scope: () => string, home: () => string = () => "") {
  const normalize = (input: string) => {
    if (isMachinePath(input)) return input

    const root = scope()

    // file:///C:/dir becomes /C:/dir once the protocol is gone; restore the drive form.
    let path = unquoteGitPath(decodeFilePath(stripQueryAndHash(stripFileProtocol(input)))).replace(
      /^[/\\]([A-Za-z]:)/,
      "$1",
    )

    // `~` names the server's home folder, as it does in the paths agents write.
    if (home() && /^~(?:[/\\]|$)/.test(path)) path = home().replace(/[/\\]+$/, "") + path.slice(1)

    // Separator-agnostic prefix stripping for Cygwin/native Windows compatibility
    // Only case-insensitive on Windows (drive letter or UNC paths)
    const windows = /^[A-Za-z]:/.test(root) || root.startsWith("\\\\")
    const canonRoot = windows ? root.replace(/\\/g, "/").toLowerCase() : root.replace(/\\/g, "/")
    const canonPath = windows ? path.replace(/\\/g, "/").toLowerCase() : path.replace(/\\/g, "/")

    if (
      canonPath.startsWith(canonRoot) &&
      (canonRoot.endsWith("/") || canonPath === canonRoot || canonPath[canonRoot.length] === "/")
    ) {
      // Slice from original path to preserve native separators, then drop the separator itself.
      path = path.slice(root.length).replace(/^[/\\]/, "")
    }

    if (path.startsWith("./") || path.startsWith(".\\")) {
      path = path.slice(2)
    }

    // An absolute path that is not under the root stays absolute; it is a file outside the workspace.
    return path
  }

  /** Whether a normalized path points outside the workspace root, including a file on a paired machine. */
  const absolute = (path: string) =>
    path.startsWith("skill://") ||
    /^[A-Za-z]:[/\\]/.test(path) ||
    path.startsWith("/") ||
    path.startsWith("\\\\") ||
    isMachinePath(path)

  const normalizeDir = (input: string) => {
    const path = normalize(input)
    const root = scope()
    const windows = /^[A-Za-z]:/.test(root) || root.startsWith("\\\\")

    return (windows ? path.replace(/\\/g, "/") : path).replace(/\/+$/, "")
  }

  return {
    normalize,
    absolute,
    normalizeDir,
  }
}
