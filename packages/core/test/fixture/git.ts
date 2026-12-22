import { $ } from "bun"
import { execFile } from "child_process"
import fs from "fs/promises"
import path from "path"
import { promisify } from "util"
import { pathToFileURL } from "url"
import { Repository } from "@opencode/core/repository"
import { Effect } from "effect"
import { tmpdir } from "./tmpdir"

const exec = promisify(execFile)

// Appended to the new repository's own config instead of running one `git config` process per key, which costs
// tens of milliseconds each on Windows. Repositories created by production code still have no identity.
const repositoryConfig = `[core]
	fsmonitor = false
[commit]
	gpgsign = false
[user]
	email = test@opencode.test
	name = Test
`

export async function initGit(directory: string, ...args: string[]) {
  await $`git init ${args} ${directory}`.quiet()
  await fs.appendFile(path.join(directory, ".git", "config"), repositoryConfig)
}

let remoteTemplate: Promise<{ readonly root: string; readonly originUrl: string }> | undefined

function getRemoteTemplate() {
  if (!remoteTemplate) {
    remoteTemplate = (async () => {
      const dir = await tmpdir("opencode-git-remote-tpl-")
      const origin = path.join(dir.path, "origin.git")
      const source = path.join(dir.path, "source")
      const originUrl = pathToFileURL(origin).href
      await git(dir.path, "init", "--bare", origin)
      await initGit(source)
      await fs.writeFile(path.join(source, "README.md"), "one\n")
      await git(source, "add", "README.md")
      await git(source, "commit", "-m", "initial")
      await git(source, "branch", "-M", "main")
      await git(source, "remote", "add", "origin", originUrl)
      await git(source, "push", "-u", "origin", "main")
      await git(dir.path, "--git-dir", origin, "symbolic-ref", "HEAD", "refs/heads/main")
      return { root: dir.path, originUrl }
    })()
  }
  return remoteTemplate
}

export async function gitRemote(root: string) {
  const tpl = await getRemoteTemplate()
  const origin = path.join(root, "origin.git")
  const source = path.join(root, "source")
  await fs.cp(tpl.root, root, { recursive: true })
  const remote = pathToFileURL(origin).href
  const cfgPath = path.join(source, ".git", "config")
  const cfg = await fs.readFile(cfgPath, "utf8")
  await fs.writeFile(cfgPath, cfg.replace(tpl.originUrl, remote))
  return {
    root,
    source,
    remote,
    reference: { ...Repository.parseRemote("owner/repo"), remote },
  }
}

export function withRemote<A, E, R>(body: (fixture: Awaited<ReturnType<typeof gitRemote>>) => Effect.Effect<A, E, R>) {
  return Effect.acquireUseRelease(
    Effect.promise(async () => {
      const root = await tmpdir()
      return { root, fixture: await gitRemote(root.path) }
    }),
    (input) => body(input.fixture),
    (input) => Effect.promise(() => input.root[Symbol.asyncDispose]()),
  )
}

export function read(file: string) {
  return Effect.promise(() => fs.readFile(file, "utf8")).pipe(Effect.map((content) => content.replace(/\r\n/g, "\n")))
}

export async function initRepo(directory: string) {
  await initGit(directory)
  await $`git commit --allow-empty -m root`.cwd(directory).quiet()
}

export async function commit(source: string, content: string, message: string) {
  await fs.writeFile(path.join(source, "README.md"), content)
  await git(source, "add", "README.md")
  await git(source, "commit", "-m", message)
  await git(source, "push")
}

export async function branch(source: string, name: string, content: string) {
  await git(source, "checkout", "-b", name)
  await fs.writeFile(path.join(source, "README.md"), content)
  await git(source, "add", "README.md")
  await git(source, "commit", "-m", name)
  await git(source, "push", "-u", "origin", name)
}

export async function git(cwd: string, ...args: string[]) {
  await exec("git", args, { cwd })
}
