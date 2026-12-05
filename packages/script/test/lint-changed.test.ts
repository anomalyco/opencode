import { $ } from "bun"
import { afterEach, describe, expect, test } from "bun:test"
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"

// lint-changed.ts lives at the repository root, so the test drives it as a script instead of
// importing it: it has to run inside a git repository to see a diff.
const root = path.resolve(import.meta.dir, "../../..")
const script = path.join(root, "script", "lint-changed.ts")
// The temporary repository has no node_modules, so oxlint comes from the workspace install.
const env = {
  ...process.env,
  PATH: [path.join(root, "node_modules", ".bin"), process.env["PATH"]].filter(Boolean).join(path.delimiter),
}

const cleanup: string[] = []

afterEach(async () => {
  await Promise.all(cleanup.splice(0).map((dir) => rm(dir, { recursive: true, force: true })))
})

async function repository() {
  const dir = await mkdtemp(path.join(tmpdir(), "opencode-lint-changed-"))
  cleanup.push(dir)
  await mkdir(path.join(dir, "packages", "app", "src"), { recursive: true })
  await $`git init --quiet`.cwd(dir)
  await $`git config user.name test`.cwd(dir)
  await $`git config user.email test@example.com`.cwd(dir)
  await $`git config commit.gpgsign false`.cwd(dir)
  // Git quotes a path whose name holds unusual bytes. Whether it does so is a repository
  // setting, and a developer's global core.quotePath would otherwise decide whether this
  // test can fail at all, so the repository pins it here.
  await $`git config core.quotePath true`.cwd(dir)
  return dir
}

const violation = "export function probe() {\n  debugger\n}\n"

async function changed(dir: string, name: string) {
  const file = path.join(dir, "packages", "app", "src", name)
  await writeFile(file, "export function probe() {\n  return 1\n}\n")
  await $`git add --all`.cwd(dir)
  await $`git commit --quiet -m base`.cwd(dir)
  const base = (await $`git rev-parse HEAD`.cwd(dir).text()).trim()
  await writeFile(file, violation)
  return base
}

describe("lint-changed", () => {
  test("reports a violation in a file whose name git has to quote", async () => {
    const dir = await repository()
    // A name outside Latin-1 keeps git's quoting visible without depending on how a runtime
    // stores the path.
    const base = await changed(dir, "日本語.ts")

    const result = await $`bun ${script} ${base}`.cwd(dir).env(env).nothrow()

    expect(result.stdout.toString()).toContain("no-debugger")
    expect(result.stdout.toString()).toContain("日本語.ts")
    expect(result.exitCode).toBe(1)
  })

  test("reports a violation in an untracked file whose name git has to quote", async () => {
    const dir = await repository()
    // Commit something first, so that HEAD is a base the script can resolve.
    await writeFile(
      path.join(dir, "packages", "app", "src", "plain.ts"),
      "export function probe() {\n  return 1\n}\n",
    )
    await $`git add --all`.cwd(dir)
    await $`git commit --quiet -m base`.cwd(dir)
    // A second file that is not tracked yet reaches the script through the other listing.
    await writeFile(path.join(dir, "packages", "app", "src", "日本語.ts"), violation)

    const result = await $`bun ${script} HEAD`.cwd(dir).env(env).nothrow()

    expect(result.stdout.toString()).toContain("no-debugger")
    expect(result.stdout.toString()).toContain("日本語.ts")
    expect(result.exitCode).toBe(1)
  })

  test("reports a violation in a file with an ordinary name", async () => {
    const dir = await repository()
    const base = await changed(dir, "plain.ts")

    const result = await $`bun ${script} ${base}`.cwd(dir).env(env).nothrow()

    expect(result.stdout.toString()).toContain("no-debugger")
    expect(result.stdout.toString()).toContain("plain.ts")
    expect(result.exitCode).toBe(1)
  })
})
