import { createHash } from "node:crypto"
import { chmod, lstat, mkdir, open, readFile, rename, rm } from "node:fs/promises"
import path from "node:path"

/**
 * Copies an executable embedded in the release binary into `<root>/<version>-<sha16>/<name>`, in directories only the
 * current user can write, and returns its path. A copy already there is checked against `sha256` before reuse.
 */
export async function install(input: {
  readonly root: string
  readonly name: string
  readonly version: string
  readonly sha256: string
  readonly read: () => Promise<Uint8Array>
  /** Reinstall a cached copy that fails validation instead of failing. */
  readonly replaceInvalid?: boolean
}) {
  await privateDirectory(input.root, input.name)
  const directory = path.join(input.root, `${input.version}-${input.sha256.slice(0, 16)}`)
  await privateDirectory(directory, input.name)
  // Windows only launches executables with their extension.
  const destination = path.join(directory, process.platform === "win32" ? `${input.name}.exe` : input.name)
  const present = validateIfPresent(destination, input.sha256, input.name)
  if (await (input.replaceInvalid ? present.catch(() => false) : present)) return destination

  const bytes = await input.read()
  if (sha256(bytes) !== input.sha256) throw new Error(`Embedded ${input.name} checksum mismatch`)
  return write({ directory, destination, name: input.name, bytes, sha256: input.sha256 })
}

/** Writes `bytes` to `destination` through a temporary file and a rename, so no one runs a partly written copy. */
export async function write(input: {
  readonly directory: string
  readonly destination: string
  readonly name: string
  readonly bytes: Uint8Array
  readonly sha256: string
}) {
  const temporary = path.join(input.directory, `${input.name}.${process.pid}.${crypto.randomUUID()}.tmp`)
  try {
    const file = await open(temporary, "wx", 0o700)
    try {
      await file.writeFile(input.bytes)
      await file.sync()
    } finally {
      await file.close()
    }
    await chmod(temporary, 0o755)
    await rename(temporary, input.destination).catch(async (error) => {
      if (!(await validateIfPresent(input.destination, input.sha256, input.name))) throw error
    })
  } finally {
    await rm(temporary, { force: true })
  }
  return validate(input.destination, input.sha256, input.name)
}

export async function privateDirectory(directory: string, name: string) {
  await mkdir(directory, { recursive: true, mode: 0o700 })
  const info = await lstat(directory)
  if (!info.isDirectory() || info.isSymbolicLink()) throw new Error(`Unsafe ${name} directory: ${directory}`)
  const uid = typeof process.getuid === "function" ? process.getuid() : undefined
  if (uid !== undefined && info.uid !== uid) throw new Error(`${name} directory is owned by another user: ${directory}`)
  await chmod(directory, 0o700)
}

export function sha256(bytes: Uint8Array) {
  return createHash("sha256").update(bytes).digest("hex")
}

async function validateIfPresent(file: string, expected: string, name: string) {
  try {
    await validate(file, expected, name)
    return true
  } catch (error) {
    if (isMissing(error)) return false
    throw error
  }
}

async function validate(file: string, expected: string, name: string) {
  const info = await lstat(file)
  if (!info.isFile() || info.isSymbolicLink()) throw new Error(`Unsafe ${name} executable: ${file}`)
  const uid = typeof process.getuid === "function" ? process.getuid() : undefined
  if (uid !== undefined && info.uid !== uid) throw new Error(`${name} executable is owned by another user: ${file}`)
  if (sha256(await readFile(file)) !== expected) throw new Error(`Cached ${name} checksum mismatch: ${file}`)
  await chmod(file, 0o755)
  return file
}

function isMissing(error: unknown): error is NodeJS.ErrnoException {
  return error instanceof Error && "code" in error && error.code === "ENOENT"
}
