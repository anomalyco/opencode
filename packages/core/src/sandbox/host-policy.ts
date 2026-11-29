export * as SandboxHostPolicy from "./host-policy.js"

import fs from "node:fs/promises"
import path from "node:path"
import type { SandboxPolicy } from "./policy.js"

export type Host = { directory: string; scratch: string; home: string; config: string; data: string; state: string }

export async function roots(values: readonly string[]) {
  return [
    ...new Set(
      await Promise.all(
        values.map(async (value) => {
          if (!path.isAbsolute(value) || value.includes("\0"))
            throw new Error(`Sandbox root must be absolute: ${value}`)
          return fs.realpath(value)
        }),
      ),
    ),
  ].sort()
}

export async function policy(
  host: Host,
  options: SandboxPolicy.Options,
  runtimeRoots: readonly string[],
  databasePath?: string,
): Promise<SandboxPolicy.Policy> {
  const directory = await fs.realpath(host.directory)
  if (directory === path.parse(directory).root || directory === (await fs.realpath(host.home)))
    throw new Error("Select a project directory; the filesystem root and home directory cannot be sandbox workspaces.")
  // Host settings pass canonical paths. Refuse changed aliases after Location eviction,
  // rather than resolving a pinned grant to a different directory.
  await Promise.all(
    [...(options.readableRoots ?? []), ...(options.writableRoots ?? [])].map(async (value) => {
      if ((await fs.realpath(value)) !== value) throw new Error(`Configured sandbox root changed: ${value}`)
    }),
  )
  const writableRoots = await roots([directory, host.scratch, ...(options.writableRoots ?? [])])
  const readableRoots = [...new Set([...runtimeRoots, ...(await roots(options.readableRoots ?? []))])].sort()
  const hostPaths = await roots([host.config, host.data, host.state])
  if (writableRoots.some((root) => hostPaths.some((value) => contains(root, value))))
    throw new Error("Writable sandbox roots must not contain OpenCode's configuration or state directories.")
  const scratch = await fs.realpath(host.scratch)
  const databaseTarget = databasePath ? await canonicalPath(databasePath) : undefined
  const databasePaths = databasePath
    ? [...new Set([databasePath, databaseTarget!])].flatMap((file) => [
        file,
        `${file}-wal`,
        `${file}-shm`,
        `${file}-journal`,
      ])
    : []
  // Config discovery checks these directories at the Location and its ancestors.
  // An extra writable root can expose an ancestor between itself and the Location.
  const projectRoots = new Set(writableRoots)
  for (
    let parent = path.dirname(directory);
    parent !== path.dirname(parent) && writableRoots.some((root) => contains(root, parent));
    parent = path.dirname(parent)
  ) {
    projectRoots.add(parent)
  }
  const protectedPaths = [
    path.join(scratch, ".runtime"),
    ...[...projectRoots].flatMap((root) => [".opencode", ".agents", ".claude"].map((name) => path.join(root, name))),
    ...writableRoots.flatMap((root) => [
      ...(protectGitRoot(root, { directory, scratch, allowRootGitWrites: options.allowRootGitWrites })
        ? [path.join(root, ".git")]
        : []),
      ...[".codex", ".aws", ".ssh"].map((name) => path.join(root, name)),
      ...["opencode.json", "opencode.jsonc"].map((name) => path.join(root, name)),
    ]),
    ...hostPaths,
    ...databasePaths,
    ...readableRoots,
  ]
  const unreadablePaths = [
    ...hostPaths,
    ...databasePaths,
    ...[host.home, ...writableRoots].flatMap((root) => [path.join(root, ".aws"), path.join(root, ".ssh")]),
  ]
  // Protect both a metadata symlink and its existing target. Missing paths remain protected
  // so a command cannot create a new plugin/config directory to be loaded by the host.
  const aliases = await Promise.all(protectedPaths.map((value) => fs.realpath(value).catch(() => value)))
  const unreadableAliases = await Promise.all(unreadablePaths.map((value) => fs.realpath(value).catch(() => value)))
  return {
    directory,
    fullDiskRead: options.fullDiskRead ?? false,
    ...(options.allowRootGitWrites ? { allowRootGitWrites: true } : {}),
    readableRoots,
    writableRoots,
    protectedPaths: [...new Set([...protectedPaths, ...aliases])],
    unreadablePaths: [...new Set([...unreadablePaths, ...unreadableAliases])],
    scratch,
  }
}

function protectGitRoot(
  root: string,
  policy: Pick<SandboxPolicy.Policy, "directory" | "scratch" | "allowRootGitWrites">,
) {
  return root !== policy.scratch && !(policy.allowRootGitWrites && contains(policy.directory, root))
}

// Only inspect .git directly under protected writable roots. A worktree or submodule can
// use a pointer file whose backing directory also needs write protection.
export async function gitDirectories(policy: SandboxPolicy.Policy) {
  const targets = await Promise.all(
    policy.writableRoots.map(async (root) => {
      if (!protectGitRoot(root, policy)) return []
      const marker = path.join(root, ".git")
      const metadata = await fs.lstat(marker).catch((error: NodeJS.ErrnoException) => {
        if (error.code === "ENOENT" || error.code === "ENOTDIR") return undefined
        throw error
      })
      if (!metadata) return []
      if (metadata.isSymbolicLink()) return [await canonicalPath(marker)]
      if (!metadata.isFile()) return []
      const handle = await fs.open(marker, fs.constants.O_RDONLY | fs.constants.O_NOFOLLOW | fs.constants.O_NONBLOCK)
      try {
        if (!(await handle.stat()).isFile()) throw new Error("Git metadata changed during sandbox setup")
        const bytes = Buffer.alloc(4096)
        const { bytesRead } = await handle.read(bytes)
        const pointer = /^gitdir: (.+)\r?$/.exec(bytes.toString("utf8", 0, bytesRead).split("\n", 1)[0])
        if (!pointer) return []
        if (bytesRead === bytes.length && !bytes.includes(10)) throw new Error("Git directory pointer is too long")
        const destination = path.resolve(root, pointer[1].trimEnd())
        return [destination, await canonicalPath(destination)]
      } finally {
        await handle.close()
      }
    }),
  )
  return targets.flat()
}

export function contains(root: string, target: string) {
  const relative = path.relative(root, target)
  return relative === "" || (!relative.startsWith(`..${path.sep}`) && relative !== ".." && !path.isAbsolute(relative))
}

// The server may start the policy before SQLite creates its database. Resolve existing
// symlinks, including a dangling leaf, without losing protection for the future file.
export async function canonicalPath(value: string, depth = 0): Promise<string> {
  if (depth > 40) throw new Error(`Too many database path aliases: ${value}`)
  try {
    return await fs.realpath(value)
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error
    const entry = await fs.lstat(value).catch((cause: NodeJS.ErrnoException) => {
      if (cause.code === "ENOENT") return undefined
      throw cause
    })
    if (entry?.isSymbolicLink())
      return canonicalPath(path.resolve(path.dirname(value), await fs.readlink(value)), depth + 1)
    const parent = path.dirname(value)
    if (parent === value) throw error
    return path.join(await canonicalPath(parent, depth + 1), path.basename(value))
  }
}
