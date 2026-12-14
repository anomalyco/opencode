import { $ } from "bun"
import { createHash } from "node:crypto"
import { mkdir, readFile, rm } from "node:fs/promises"
import path from "node:path"
import { extraction, PLATFORM, VERSION } from "../../core/src/ripgrep/release"

// ripgrep is dual-licensed under the Unlicense and MIT, so the release executables can carry it unmodified.
export async function resolveRipgrep(target: { readonly os: string; readonly arch: string; readonly abi?: "musl" }) {
  // x64 Linux has only a musl build, which also runs on glibc; arm64 has one of each.
  const musl = target.os === "linux" && target.arch === "arm64" && target.abi === "musl"
  const config = PLATFORM[`${target.arch}-${target.os}${musl ? "-musl" : ""}` as keyof typeof PLATFORM]
  if (!config) return undefined

  const signedRoot = process.env.OPENCODE_SIGNED_HELPERS_DIR
  if (signedRoot && target.os === "win32") {
    const signed = path.resolve(signedRoot, "ripgrep", `win32-${target.arch}`, "rg.exe")
    if (!(await Bun.file(signed).exists())) {
      throw new Error(`Missing signed ripgrep helper for win32-${target.arch}: ${signed}`)
    }
    return withHash(signed)
  }

  const directory = path.resolve(import.meta.dirname, "..", ".cache", "ripgrep", `${VERSION}-${config.platform}`)
  const executable = path.join(
    directory,
    `ripgrep-${VERSION}-${config.platform}`,
    target.os === "win32" ? "rg.exe" : "rg",
  )
  if (await Bun.file(executable).exists()) return withHash(executable)

  const filename = `ripgrep-${VERSION}-${config.platform}.${config.extension}`
  const response = await fetch(`https://github.com/BurntSushi/ripgrep/releases/download/${VERSION}/${filename}`)
  if (!response.ok) throw new Error(`Failed to download ${filename}: ${response.status}`)
  const bytes = new Uint8Array(await response.arrayBuffer())
  if (createHash("sha256").update(bytes).digest("hex") !== config.sha256)
    throw new Error(`Checksum mismatch for ${filename}`)

  await rm(directory, { recursive: true, force: true })
  await mkdir(directory, { recursive: true })
  const archive = path.join(directory, filename)
  await Bun.write(archive, bytes)
  const command = extraction(archive, directory, config.extension)
  await $`${command.command} ${command.args}`.cwd(directory)
  await rm(archive)
  if (!(await Bun.file(executable).exists())) throw new Error(`${filename} did not contain ${executable}`)
  return withHash(executable)
}

async function withHash(file: string) {
  return {
    path: file,
    sha256: createHash("sha256")
      .update(await readFile(file))
      .digest("hex"),
  }
}
