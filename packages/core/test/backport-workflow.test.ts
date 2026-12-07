import { expect } from "bun:test"
import { BackportWorkflow } from "@opencode/core/plugin/orchestrator/backport-workflow"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { FSUtil } from "@opencode/util/fs-util"
import { AppProcess } from "@opencode/util/process"
import { Effect } from "effect"
import path from "node:path"
import { git, initGit } from "./fixture/git"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"

const it = testEffect(LayerNode.compile(LayerNode.group([AppProcess.node, FSUtil.node])))

it.live("validates an original patch and routes a conflicting target through adaptation", () =>
  Effect.gen(function* () {
    const dir = yield* tmpdirScoped()
    const fs = yield* FSUtil.Service
    const processes = yield* AppProcess.Service
    const workflow = BackportWorkflow.make(processes, fs)
    const repository = path.join(dir.path, "source")
    const relative = "message.txt"
    const sourceFile = path.join(repository, relative)
    const { sourceBefore, sourceAfter, older } = yield* Effect.promise(async () => {
      await initGit(repository)
      await Bun.write(sourceFile, "teh message\n")
      await git(repository, "add", relative)
      await git(repository, "commit", "-m", "initial")
      const sourceBefore = (await Bun.$`git rev-parse HEAD`.cwd(repository).text()).trim()
      await git(repository, "branch", "older")
      await Bun.write(sourceFile, "the message\n")
      await git(repository, "commit", "-am", "Fix message spelling")
      const sourceAfter = (await Bun.$`git rev-parse HEAD`.cwd(repository).text()).trim()
      await git(repository, "switch", "older")
      await Bun.write(sourceFile, "teh older message\n")
      await git(repository, "commit", "-am", "Older wording")
      return { sourceBefore, sourceAfter, older: (await Bun.$`git rev-parse HEAD`.cwd(repository).text()).trim() }
    })
    const check = (message: string) =>
      [
        process.execPath,
        "-e",
        `if ((await Bun.file('message.txt').text()).trim() !== ${JSON.stringify(message)}) process.exit(1)`,
      ] as const

    const direct = path.join(dir.path, "direct")
    const prepared = yield* workflow.prepare(direct, { repository, sourceBefore, sourceAfter, target: sourceBefore })
    expect(prepared).toMatchObject({
      status: "needs_environment",
      files: [relative],
      sourceMessage: "Fix message spelling",
    })
    expect(yield* workflow.apply(direct)).toMatchObject({ status: "applied" })
    expect(yield* workflow.validate(direct, { baseline: false })).toMatchObject({ status: "needs_tests" })
    expect(yield* workflow.validate(direct, { baseline: false, build: check("incorrect") })).toMatchObject({
      status: "needs_review",
    })
    const validated = yield* workflow.validate(direct, { baseline: false, test: check("the message") })
    expect(validated.status).toBe("validated")
    if (validated.status !== "validated") return yield* Effect.die("Expected a final patch")
    expect(yield* fs.readFileString(validated.finalPatch)).toContain("+the message")

    const adapted = path.join(dir.path, "adapted")
    const candidate = yield* workflow.prepare(adapted, { repository, sourceBefore, sourceAfter, target: older })
    expect(yield* workflow.validate(adapted, { baseline: true, test: check("teh older message") })).toMatchObject({
      status: "baseline_checked",
    })
    expect(yield* workflow.apply(adapted)).toMatchObject({ status: "needs_patch" })
    yield* fs.writeFileString(path.join(candidate.worktree, relative), "the older message\n")
    expect(yield* workflow.validate(adapted, { baseline: false, test: check("the older message") })).toMatchObject({
      status: "validated",
    })
    expect(yield* fs.readFileString(sourceFile)).toBe("teh older message\n")
  }),
)
