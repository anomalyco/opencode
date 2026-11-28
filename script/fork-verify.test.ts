import { describe, expect, test } from "bun:test"
import fs from "fs"
import os from "os"
import path from "path"
import {
  ABSENT,
  acceptedStatus,
  collectDivergence,
  diffedFiles,
  gitEnv,
  gitHeadReader,
  parseManifest,
  recordAccepted,
  sha256,
  validateAccepted,
  type Manifest,
} from "./fork-verify"

const SCOPE = ["^packages/[^/]+/(src|test)/"]

const manifest = (accepted: unknown[], extra: Partial<Manifest> = {}): Manifest =>
  parseManifest(
    JSON.stringify({
      fork: "test-fork",
      owned: ["packages/core/src/fork-only.ts"],
      patched: [{ file: "packages/core/src/patched.ts", marker: "// fork:" }],
      baseline: { upstreamRef: "deadbeef" },
      divergence: { scope: SCOPE, accepted },
      ...extra,
    }),
  )

const pinned = (file: string, content: string) => ({ file, hash: sha256(content) })
const headOf = (files: Record<string, string>) => (rel: string) => files[rel]

describe("fork-verify divergence gate", () => {
  test("an accepted entry that pins nothing is refused, not treated as an exemption", () => {
    const problems = validateAccepted(manifest(["packages/core/src/event.ts"]))
    expect(problems).toHaveLength(1)
    expect(problems[0]).toContain("packages/core/src/event.ts")
    expect(problems[0]).toContain("bare path")
  })

  test("a hash that is not a fingerprint is refused", () => {
    const problems = validateAccepted(manifest([{ file: "packages/core/src/event.ts", hash: "not-a-hash" }]))
    expect(problems).toEqual([expect.stringContaining("neither 64 hex characters")])
  })

  test("a file cannot be both registered and accepted", () => {
    const problems = validateAccepted(
      manifest([
        {
          file: "packages/core/src/patched.ts",
          hash: sha256("x"),
        },
      ]),
    )
    expect(problems).toEqual([expect.stringContaining("also registered")])
  })

  test("an accepted entry outside the scope is refused — it could never be evaluated", () => {
    const problems = validateAccepted(manifest([{ file: "README.md", hash: sha256("x") }]))
    expect(problems).toEqual([expect.stringContaining("does not match divergence.scope")])
  })

  test("a merge that reverts an accepted file's content is caught", () => {
    const file = "packages/core/src/ripgrep.ts"
    const m = manifest([pinned(file, "export const ripgrep = forkVersion")])
    const clean = acceptedStatus(m, headOf({ [file]: "export const ripgrep = forkVersion" }), new Set([file]))
    expect(clean.drifted).toEqual([])
    expect(clean.fingerprinted).toBe(1)

    // The merge took upstream's copy: HEAD no longer carries the fork edit.
    const reverted = acceptedStatus(m, headOf({ [file]: "export const ripgrep = upstreamVersion" }), new Set([file]))
    expect(reverted.drifted).toEqual([expect.stringContaining(file)])
  })

  test("a pin taken from a file that is missing from HEAD is reported, not skipped", () => {
    const file = "packages/core/src/event.ts"
    const m = manifest([pinned(file, "content")])
    expect(acceptedStatus(m, headOf({}), new Set([file])).drifted).toEqual([expect.stringContaining(file)])
  })

  test(`an "${ABSENT}" pin passes while the file is absent and fails when it returns`, () => {
    const file = "packages/core/src/effect/dfdf"
    const m = manifest([{ file, hash: ABSENT, note: "upstream committed it by accident" }])
    expect(acceptedStatus(m, headOf({}), new Set([file])).drifted).toEqual([])
    expect(
      acceptedStatus(m, headOf({ [file]: "File to save in:" }), new Set([file])).drifted,
    ).toEqual([expect.stringContaining(file)])
  })

  test("an accepted entry that no longer differs from the baseline is stale, not silently exempt", () => {
    const file = "packages/core/src/event.ts"
    const m = manifest([pinned(file, "same as upstream")])
    const status = acceptedStatus(m, headOf({ [file]: "same as upstream" }), new Set())
    expect(status.drifted).toEqual([])
    expect(status.stale).toEqual([file])
  })

  test("unregistered in-scope divergence is reported; registered, accepted and out-of-scope are not", () => {
    const m = manifest([pinned("packages/core/src/accepted.ts", "x")])
    const diffed = new Set([
      "packages/core/src/accepted.ts",
      "packages/core/src/registered.ts",
      "packages/opencode/src/fork-only.ts",
      "docs/notes.md",
      "packages/tui/src/drift.tsx",
    ])
    m.owned.push("packages/opencode/src/fork-only.ts")
    m.patched.push({ file: "packages/core/src/registered.ts", marker: "// fork:" })
    expect(collectDivergence(m, diffed)).toEqual(["packages/tui/src/drift.tsx"])
  })

  test("re-pinning writes fingerprints, keeps notes, and survives validation", () => {
    const file = "packages/core/src/event.ts"
    const m = manifest([{ file, hash: "stale", note: "kept" }])
    const next = parseManifest(recordAccepted(m, headOf({ [file]: "new content" }), [file, "packages/core/src/gone.ts"]))
    expect(validateAccepted(next)).toEqual([])
    expect(next.divergence?.accepted).toEqual([
      { file: file, hash: sha256("new content"), note: "kept" },
      { file: "packages/core/src/gone.ts", hash: ABSENT },
    ])
    expect(acceptedStatus(next, headOf({ [file]: "new content" }), new Set([file, "packages/core/src/gone.ts"])).drifted).toEqual([])
  })

  test("the fork's own manifest carries a pin for every accepted entry", () => {
    const real = parseManifest(fs.readFileSync(path.resolve(import.meta.dir, "..", "fork", "manifest.json"), "utf8"))
    expect(validateAccepted(real)).toEqual([])
    expect(real.divergence?.accepted.every((e) => typeof e !== "string")).toBe(true)
    expect(real.divergence?.accepted.length).toBeGreaterThan(0)
  })

  test("divergence counts drift committed in HEAD even after the worktree is reverted to the baseline", () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "fork-verify-diff-"))
    const git = (args: string[]) =>
      Bun.spawnSync(["git", ...args], { cwd: dir, env: gitEnv(), stdout: "pipe" }).stdout.toString().trim()
    try {
      git(["init", "-q"])
      git(["config", "user.email", "gate@test"])
      git(["config", "user.name", "gate@test"])
      fs.mkdirSync(path.join(dir, "packages/core/src"), { recursive: true })
      fs.writeFileSync(path.join(dir, "packages/core/src/keep.ts"), "export const keep = 1\n")
      git(["add", "-A"])
      git(["commit", "-q", "-m", "baseline"])
      const base = git(["rev-parse", "HEAD"])
      fs.writeFileSync(path.join(dir, "packages/core/src/drift.ts"), "export const drift = 1\n")
      git(["add", "-A"])
      git(["commit", "-q", "-m", "committed in-scope drift"])
      fs.rmSync(path.join(dir, "packages/core/src/drift.ts"))

      // The premise, asserted rather than assumed: ref-vs-worktree cannot see this file.
      expect(git(["diff", "--name-only", base])).not.toContain("packages/core/src/drift.ts")
      expect(git(["diff", "--name-only", base, "HEAD"])).toContain("packages/core/src/drift.ts")
      expect(diffedFiles(dir, base)).toContain("packages/core/src/drift.ts")

      // The other half of the same decision: on the worktree view a live exemption looks stale,
      // and the manifest note tells the next agent to prune stale entries — pruning it would make
      // the next full run report the still-diverging file as UNREGISTERED. The union keeps it out
      // of `stale`, which is the safe direction for a non-blocking warning.
      const drift = "packages/core/src/drift.ts"
      const probe = manifest([pinned(drift, "export const drift = 1\n")], {
        owned: [],
        patched: [],
        baseline: { upstreamRef: base },
      })
      const head = gitHeadReader(dir)
      const worktreeView = new Set(git(["diff", "--name-only", base]).split("\n").filter(Boolean))
      expect(acceptedStatus(probe, head, worktreeView).stale).toEqual([drift])
      expect(acceptedStatus(probe, head, worktreeView).drifted).toEqual([])
      expect(acceptedStatus(probe, head, diffedFiles(dir, base)).stale).toEqual([])
      expect(acceptedStatus(probe, head, diffedFiles(dir, base)).drifted).toEqual([])
    } finally {
      fs.rmSync(dir, { recursive: true, force: true })
    }
  }, 180_000)

  test("a drifted entry names the state it was compared against, not always HEAD", () => {
    const m = manifest([pinned("packages/core/src/a.ts", "one")])
    const reader = headOf({ "packages/core/src/a.ts": "two" })
    const diffed = new Set(["packages/core/src/a.ts"])
    expect(acceptedStatus(m, reader, diffed).drifted[0]).toContain("HEAD")
    const worktree = acceptedStatus(m, reader, diffed, "the working copy").drifted[0]
    expect(worktree).toContain("the working copy")
    expect(worktree).not.toContain("HEAD")
  })

  test("--worktree-only refuses to re-pin, because an accepted pin is HEAD content", () => {
    const root = path.resolve(import.meta.dir, "..")
    const manifestPath = path.join(root, "fork", "manifest.json")
    const before = fs.readFileSync(manifestPath, "utf8")
    for (const flag of ["--record-divergence", "--accept-divergence"]) {
      const proc = Bun.spawnSync(["bun", "run", "script/fork-verify.ts", "--worktree-only", flag], {
        cwd: root,
        env: gitEnv(),
        stdout: "pipe",
        stderr: "pipe",
      })
      const out = proc.stdout.toString()
      expect(proc.exitCode).toBe(2)
      expect(out).toContain("cannot be combined with")
      expect(out).toContain("drop --worktree-only to re-pin")
      // Refusing must also mean not writing: a no-op that reports success was the original defect.
      expect(out).not.toContain("re-pinned")
      expect(out).not.toContain("re-baselined")
      expect(fs.readFileSync(manifestPath, "utf8")).toBe(before)
    }
  }, 180_000)

  test("--worktree-only reads accepted pins from the working tree, not from a reader that always returns undefined", () => {
    const root = path.resolve(import.meta.dir, "..")
    const proc = Bun.spawnSync(["bun", "run", "script/fork-verify.ts", "--worktree-only"], {
      cwd: root,
      env: gitEnv(),
      stdout: "pipe",
      stderr: "pipe",
    })
    const out = proc.stdout.toString()
    expect(out).not.toContain("ACCEPTED DIVERGENCE CHANGED")
    expect(out).toMatch(/0 drifted/)
    expect(proc.exitCode).toBe(0)
  }, 180_000)

  test("a GIT_* leaked from a hook does not re-point git at the caller's repository", () => {
    expect(Object.keys(gitEnv()).some((k) => k.startsWith("GIT_"))).toBe(false)
    const root = path.resolve(import.meta.dir, "..")
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "fork-verify-env-"))
    const spawn = (args: string[], env: Record<string, string>) =>
      Bun.spawnSync(["git", ...args], { cwd: dir, env, stdout: "pipe" }).stdout.toString().trim()
    try {
      const clean = gitEnv()
      const gitDir = Bun.spawnSync(["git", "rev-parse", "--absolute-git-dir"], {
        cwd: root,
        env: clean,
        stdout: "pipe",
      })
        .stdout.toString()
        .trim()
      const g = (args: string[]) => spawn(args, clean)
      g(["init", "-q"])
      g(["config", "user.email", "gate@test"])
      g(["config", "user.name", "gate@test"])
      fs.mkdirSync(path.join(dir, "packages/core/src"), { recursive: true })
      fs.writeFileSync(path.join(dir, "packages/core/src/a.ts"), "export const a = 1\n")
      g(["add", "-A"])
      g(["commit", "-q", "-m", "baseline"])
      const base = g(["rev-parse", "HEAD"])
      fs.writeFileSync(path.join(dir, "packages/core/src/b.ts"), "export const b = 1\n")
      g(["add", "-A"])
      g(["commit", "-q", "-m", "committed"])
      fs.rmSync(path.join(dir, "packages/core/src/b.ts"))

      // Exactly what .husky/pre-push exports, and it has to reach the child through the environment
      // block: Bun children inherit the environment as it was at process start, so mutating
      // process.env here would not travel — which is also why the leak only ever showed up inside the
      // hook. A bare git child under the leak sees nothing; `diffedFiles` in the same environment
      // still has to see this repo.
      const leaked = { ...clean, GIT_DIR: gitDir }
      expect(spawn(["diff", "--name-only", base, "HEAD"], leaked)).not.toContain("packages/core/src/b.ts")
      const probe = Bun.spawnSync(
        [
          process.execPath,
          "-e",
          `const { diffedFiles } = await import(${JSON.stringify(path.join(root, "script", "fork-verify.ts"))})
           console.log(JSON.stringify([...diffedFiles(${JSON.stringify(dir)}, ${JSON.stringify(base)})]))`,
        ],
        { cwd: dir, env: leaked, stdout: "pipe", stderr: "pipe" },
      )
      expect(probe.exitCode).toBe(0)
      expect(JSON.parse(probe.stdout.toString())).toContain("packages/core/src/b.ts")
    } finally {
      fs.rmSync(dir, { recursive: true, force: true })
    }
  }, 180_000)

  test("the fork's own manifest reports no accepted entry that drifted from HEAD", () => {
    const root = path.resolve(import.meta.dir, "..")
    const real = parseManifest(fs.readFileSync(path.join(root, "fork", "manifest.json"), "utf8"))
    const status = acceptedStatus(real, gitHeadReader(root), diffedFiles(root, real.baseline.upstreamRef))
    expect(status.drifted).toEqual([])
    expect(status.fingerprinted + status.absent).toBe(real.divergence?.accepted.length)
  }, 180_000)

  test("the fork's own manifest carries no stale accepted entry", () => {
    const root = path.resolve(import.meta.dir, "..")
    const real = parseManifest(fs.readFileSync(path.join(root, "fork", "manifest.json"), "utf8"))
    const diffed = diffedFiles(root, real.baseline.upstreamRef)
    const status = acceptedStatus(real, gitHeadReader(root), diffed)
    expect(status.stale).toEqual([])
  }, 180_000)
})
