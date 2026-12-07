export * as BackportWorkflow from "./backport-workflow.js"

import { Effect } from "effect"
import { ChildProcess } from "effect/process"
import type { FSUtil } from "@opencode/util/fs-util"
import { AppProcess } from "@opencode/util/process"
import path from "node:path"
import { gitExecutable } from "../../util/git-executable.js"
import { VcsPatch } from "../../vcs/patch.js"

export function repository(input: string, directory: string) {
  if (!input.includes("://")) return path.resolve(directory, input)
  const url = URL.parse(input)
  if (url?.protocol === "https:" && !url.username && !url.password && !url.search && !url.hash) return url.href
}

export function make(processes: AppProcess.Interface, fs: FSUtil.Interface) {
  const git = (cwd: string, args: string[]) =>
    processes.run(
      ChildProcess.make(gitExecutable(), ["-c", "core.autocrlf=false", "-c", "core.fsmonitor=false", ...args], {
        cwd,
        env: { GIT_TERMINAL_PROMPT: "0" },
        extendEnv: true,
        stdin: "ignore",
      }),
      { timeout: "5 minutes", maxOutputBytes: VcsPatch.MAX_PATCH_BYTES, maxErrorBytes: 16_000 },
    )

  const checked = Effect.fnUntraced(function* (cwd: string, args: string[]) {
    const result = yield* git(cwd, args).pipe(Effect.flatMap(AppProcess.requireSuccess))
    if (result.stdoutTruncated) return yield* Effect.fail(new Error("Git output exceeded the backport size limit"))
    return result.stdout
  })

  const ensureTarget = Effect.fnUntraced(function* (directory: string, worktree: string) {
    const target = (yield* fs.readFileString(path.join(directory, "target"))).trim()
    const head = (yield* checked(worktree, ["rev-parse", "HEAD"])).toString("utf8").trim()
    if (head !== target) return yield* Effect.fail(new Error("The backport checkout is no longer at the target commit"))
    return target
  })

  return {
    prepare: Effect.fnUntraced(function* (
      directory: string,
      input: { repository: string; sourceBefore: string; sourceAfter: string; target: string },
    ) {
      const worktree = path.join(directory, "checkout")
      yield* fs.ensureDir(directory)
      yield* checked(directory, ["clone", "--no-checkout", "--no-local", "--", input.repository, worktree])
      for (const commit of new Set([input.sourceBefore, input.sourceAfter, input.target])) {
        if ((yield* git(worktree, ["cat-file", "-e", `${commit}^{commit}`])).exitCode !== 0) {
          yield* checked(worktree, ["fetch", "--no-tags", "origin", commit])
          yield* checked(worktree, ["cat-file", "-e", `${commit}^{commit}`])
        }
      }
      yield* checked(worktree, ["merge-base", "--is-ancestor", input.sourceBefore, input.sourceAfter])
      const range = [input.sourceBefore, input.sourceAfter]
      const patch = yield* checked(worktree, ["diff", "--binary", "--no-ext-diff", "--no-textconv", ...range, "--"])
      if (!patch.length) return yield* Effect.fail(new Error("The source commits have no changes between them"))
      const files = yield* checked(worktree, ["diff", "--name-only", "-z", ...range, "--"])
      const source = yield* checked(worktree, ["show", "-s", "--format=%s%n%n%b", input.sourceAfter])
      yield* checked(worktree, ["checkout", "--detach", input.target])
      yield* fs.writeFile(path.join(directory, "original.patch"), patch)
      yield* fs.writeFileString(path.join(directory, "target"), input.target.toLowerCase())
      return {
        status: "needs_environment",
        worktree,
        sourceBefore: input.sourceBefore,
        sourceAfter: input.sourceAfter,
        target: input.target,
        originalPatch: path.join(directory, "original.patch"),
        files: files.toString("utf8").split("\0").filter(Boolean),
        sourceMessage: source.toString("utf8").trim().slice(0, 8_000),
      } as const
    }),

    apply: Effect.fnUntraced(function* (directory: string) {
      const worktree = path.join(directory, "checkout")
      yield* ensureTarget(directory, worktree)
      const clean = yield* checked(worktree, ["status", "--porcelain"])
      if (clean.length)
        return yield* Effect.fail(new Error("Use a clean target checkout before applying the original patch"))
      const patch = path.join(directory, "original.patch")
      const check = yield* git(worktree, ["apply", "--check", "--index", "--", patch])
      if (check.exitCode !== 0)
        return { status: "needs_patch", worktree, diagnostics: check.stderr.toString("utf8") } as const
      yield* checked(worktree, ["apply", "--index", "--", patch])
      return { status: "applied", worktree } as const
    }),

    validate: Effect.fnUntraced(function* (
      directory: string,
      input: { baseline: boolean; build?: readonly [string, ...string[]]; test?: readonly [string, ...string[]] },
    ) {
      const worktree = path.join(directory, "checkout")
      const target = yield* ensureTarget(directory, worktree)
      const capture = Effect.gen(function* () {
        yield* checked(worktree, ["add", "-A", "--"])
        return yield* checked(worktree, [
          "diff",
          "--cached",
          "--binary",
          "--no-ext-diff",
          "--no-textconv",
          target,
          "--",
        ])
      })
      const patch = yield* capture
      if (input.baseline && patch.length)
        return yield* Effect.fail(new Error("Baseline checks require a clean checkout"))
      if (!input.baseline && !patch.length)
        return yield* Effect.fail(new Error("There is no candidate patch to validate"))

      const checks = []
      for (const phase of ["build", "test"] as const) {
        const command = input[phase]
        if (!command) continue
        const result = yield* processes
          .run(ChildProcess.make(command[0], command.slice(1), { cwd: worktree, stdin: "ignore" }), {
            timeout: "10 minutes",
            maxOutputBytes: 16_000,
            maxErrorBytes: 16_000,
          })
          .pipe(Effect.result)
        if (result._tag === "Failure") {
          checks.push({ phase, command, exitCode: null, diagnostics: result.failure.message })
          return { status: "needs_environment", checks } as const
        }
        checks.push({
          phase,
          command,
          exitCode: result.success.exitCode,
          diagnostics: [result.success.stdout.toString("utf8"), result.success.stderr.toString("utf8")].join("\n"),
        })
        if (result.success.exitCode !== 0)
          return { status: input.baseline ? "needs_environment" : "needs_review", checks } as const
      }

      if (!(yield* capture).equals(patch)) return { status: "checkout_changed", checks } as const
      if (input.baseline) return { status: "baseline_checked", checks } as const
      if (!input.test) return { status: "needs_tests", checks } as const

      const finalPatch = path.join(directory, "final.patch")
      yield* fs.writeFile(finalPatch, patch)
      return { status: "validated", finalPatch, checks } as const
    }),
  }
}
