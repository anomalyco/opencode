import { createHash } from "node:crypto"
import { readFile } from "node:fs/promises"
import { createRequire } from "node:module"
import path from "node:path"

export type OpencodePtyAsset = {
  readonly source: string
  readonly version: string
  readonly sha256: string
}

type Target = {
  readonly platform: string
  readonly arch: string
  readonly libc?: "glibc" | "musl"
}

const cli = createRequire(path.resolve(import.meta.dirname, "../package.json"))
const core = createRequire(path.resolve(import.meta.dirname, "../../core/package.json"))
const pty = createRequire(core.resolve("@opencode/pty/package.json"))

// On glibc Linux, plain `bun install` skips `@opencode/pty`'s `libc: "musl"` optionalDependencies, so
// `pty.resolve` only sees `-gnu`. Fall back to `packages/cli`, which lists the Linux musl packages in
// `devDependencies` (linked in `packages/cli/node_modules`, not inside `@opencode/pty`'s isolated `.bun` dir).
function resolvePackage(specifier: string) {
  try {
    return pty.resolve(specifier)
  } catch {
    return cli.resolve(specifier)
  }
}

export async function resolveOpencodePty(target: Target): Promise<OpencodePtyAsset | undefined> {
  if (target.platform !== "darwin" && target.platform !== "linux" && target.platform !== "win32") return undefined
  if (target.arch !== "arm64" && target.arch !== "x64") return undefined

  // Linux builds default to the static musl helper so glibc builds work on older glibc and non-FHS systems like NixOS.
  const suffix = [target.platform, target.arch, target.platform === "linux" ? (target.libc ?? "musl") : undefined]
    .filter(Boolean)
    .map((value) => (value === "glibc" ? "gnu" : value))
    .join("-")
  const name = `@opencode/pty-${suffix}`
  const local = process.env.OPENCODE_PTY_BIN
  if (local && (target.platform !== process.platform || target.arch !== process.arch))
    throw new Error("OPENCODE_PTY_BIN can only be embedded in a build for the current platform and architecture")
  const signedRoot = process.env.OPENCODE_SIGNED_HELPERS_DIR
  const signed =
    !local && signedRoot && target.platform === "win32"
      ? path.resolve(signedRoot, "opencode-pty", `win32-${target.arch}`, "opencode-pty.exe")
      : undefined
  if (signed && !(await Bun.file(signed).exists())) {
    throw new Error(`Missing signed opencode-pty helper for win32-${target.arch}: ${signed}`)
  }
  const source = local
    ? path.resolve(local)
    : (signed ?? resolvePackage(`${name}/bin/${target.platform === "win32" ? "opencode-pty.exe" : "opencode-pty"}`))
  const manifest: unknown = local
    ? { version: "local" }
    : JSON.parse(await readFile(resolvePackage(`${name}/package.json`), "utf8"))
  if (!manifest || typeof manifest !== "object" || !("version" in manifest) || typeof manifest.version !== "string")
    throw new Error(`Invalid package metadata for ${name}`)

  return {
    source,
    version: manifest.version,
    sha256: createHash("sha256")
      .update(await readFile(source))
      .digest("hex"),
  }
}
