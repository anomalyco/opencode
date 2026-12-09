export * as OrchestratorWorkflow from "./orchestrator-workflow.js"

import { Effect, Schema } from "effect"
import { ChildProcess } from "effect/process"
import type { FSUtil } from "@opencode/util/fs-util"
import { AppProcess } from "@opencode/util/process"
import { createHash } from "node:crypto"
import path from "node:path"
import { gitExecutable } from "../../util/git-executable.js"
import { VcsPatch } from "../../vcs/patch.js"

/** Worker identities accepted by progress updates and artifact ownership checks. */
export const Worker = Schema.Literals(["patcher", "auditor", "env-builder"])
/** The six worker-produced files needed to assemble and validate a complete backport. */
export const ArtifactKind = Schema.Literals([
  "environmentSource",
  "environmentTarget",
  "backport",
  "tests",
  "sourceCommand",
  "targetCommand",
])
/** A published file and the content hash recorded when Orchestrator registers it. */
const Artifact = Schema.Struct({ path: Schema.String, digest: Schema.String })
/** Persisted worker progress and dependencies used when Orchestrator resumes an existing child session. */
const WorkerState = Schema.Struct({
  sessionID: Schema.optionalKey(Schema.String),
  status: Schema.Literals(["pending", "running", "waiting", "completed", "failed"]),
  waitingFor: Schema.Array(ArtifactKind),
})
/** An Orchestrator-recorded worker report containing progress, findings, and newly published artifact paths. */
export const Update = Schema.Struct({
  agent: Worker,
  status: WorkerState.fields.status,
  sessionID: Schema.optionalKey(Schema.String),
  waitingFor: Schema.optionalKey(WorkerState.fields.waitingFor),
  summary: Schema.String.check(Schema.isMinLength(1)),
  artifacts: Schema.Array(Schema.Struct({ kind: ArtifactKind, path: Schema.String })),
})
/** Durable run state shared by preparation, progress tracking, patch assembly, and validation operations. */
export const State = Schema.Struct({
  root: Schema.String,
  sourceBefore: Schema.String,
  sourceAfter: Schema.String,
  target: Schema.String,
  originalPatch: Schema.String,
  sourceMessage: Schema.String,
  files: Schema.Array(Schema.String),
  workspaces: Schema.Struct({
    orchestrator: Schema.String,
    patcher: Schema.String,
    auditor: Schema.String,
    environmentSource: Schema.String,
    environmentTarget: Schema.String,
  }),
  workers: Schema.Struct({ patcher: WorkerState, auditor: WorkerState, "env-builder": WorkerState }),
  artifacts: Schema.Struct({
    environmentSource: Schema.optionalKey(Artifact),
    environmentTarget: Schema.optionalKey(Artifact),
    backport: Schema.optionalKey(Artifact),
    tests: Schema.optionalKey(Artifact),
    sourceCommand: Schema.optionalKey(Artifact),
    targetCommand: Schema.optionalKey(Artifact),
  }),
  // This hash ties successful source checks to the registered source environment, tests, and command.
  sourceValidation: Schema.optionalKey(Schema.String),
  // Both hashes must still match before the assembled target can be validated.
  applied: Schema.optionalKey(Schema.Struct({ artifacts: Schema.String, candidate: Schema.String })),
  // Present only after successful target validation exports the implementation patch.
  finalPatch: Schema.optionalKey(Schema.String),
})
/** Decode persisted JSON and verify that it matches the workflow state schema. */
const decodeState = Schema.decodeUnknownEffect(Schema.fromJsonString(State))
/** Hash artifact contents or checkout diffs so later changes can invalidate validation. */
const digest = (content: string | Uint8Array) => createHash("sha256").update(content).digest("hex")
/** Require each artifact to be registered as output from the worker responsible for creating it. */
const owners = {
  environmentSource: "env-builder",
  environmentTarget: "env-builder",
  sourceCommand: "env-builder",
  targetCommand: "env-builder",
  backport: "patcher",
  tests: "auditor",
} as const

/** Return the shared publication paths for each worker's patches and Docker execution scripts. */
export function artifactPaths(root: string) {
  return {
    environmentSource: path.join(root, ".patches/auto_env/source/environment.patch"),
    environmentTarget: path.join(root, ".patches/auto_env/target/environment.patch"),
    backport: path.join(root, ".patches/auto_patcher/backport.patch"),
    tests: path.join(root, ".patches/auto_auditor/test_cases.patch"),
    sourceCommand: path.join(root, ".patches/auto_env/source/docker_command.sh"),
    targetCommand: path.join(root, ".patches/auto_env/target/docker_command.sh"),
  }
}

/** Resolve a local repository path or accept an HTTPS URL without credentials, query parameters, or a fragment. */
export function repository(input: string, directory: string) {
  if (!input.includes("://")) return path.resolve(directory, input)
  const url = URL.parse(input)
  if (url?.protocol === "https:" && !url.username && !url.password && !url.search && !url.hash) return url.href
}

/** Create the Git, filesystem, and validation operations used by Orchestrator's backport tools. */
export function make(processes: AppProcess.Interface, fs: FSUtil.Interface) {
  /** Run Git without interactive prompts, with consistent checkout settings, a timeout, and bounded output. */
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
  /** Require Git to succeed and return complete stdout so truncated patches cannot enter the workflow. */
  const checked = Effect.fnUntraced(function* (cwd: string, args: string[]) {
    const result = yield* git(cwd, args).pipe(Effect.flatMap(AppProcess.requireSuccess))
    if (result.stdoutTruncated) return yield* Effect.fail(new Error("Git output exceeded the backport size limit"))
    return result.stdout
  })
  /** Read and validate a run's saved state so the workflow can resume across tool calls. */
  const load = (directory: string) =>
    fs.readFileString(path.join(directory, "state.json")).pipe(Effect.flatMap(decodeState))
  /** Save the current state and remove the final patch export whenever it is no longer marked valid. */
  const save = Effect.fnUntraced(function* (directory: string, state: typeof State.Type) {
    yield* fs.writeJson(path.join(directory, "state.json"), state)
    if (!state.finalPatch)
      yield* fs.remove(path.join(state.root, ".patches/orchestrator/backport.patch"), { force: true })
  })
  /** Append progress, findings, or validation evidence to the run's shared memory.md log. */
  const remember = (state: typeof State.Type, summary: string) =>
    fs.writeFileString(path.join(state.root, "memory.md"), `\n${summary}\n`, { flag: "a" })
  /** Stage all changes, including new files, and capture the disposable copy's binary diff against its base commit. */
  const capture = Effect.fnUntraced(function* (worktree: string, commit: string) {
    yield* checked(worktree, ["add", "-A", "--"])
    return yield* checked(worktree, ["diff", "--cached", "--binary", "--no-ext-diff", "--no-textconv", commit, "--"])
  })
  /** Identify the registered source environment, tests, and command covered by source validation. */
  const sourceStamp = (state: typeof State.Type) =>
    digest(JSON.stringify([state.artifacts.environmentSource, state.artifacts.tests, state.artifacts.sourceCommand]))
  /** Identify the complete registered artifact set that must match the assembled target candidate. */
  const targetStamp = (state: typeof State.Type) => digest(JSON.stringify(state.artifacts))
  /** Reject artifacts modified since registration; source checks cover only the source environment, tests, and command. */
  const verifyArtifacts = Effect.fnUntraced(function* (state: typeof State.Type, phase: "source" | "target") {
    for (const [kind, artifact] of Object.entries(state.artifacts)) {
      if (phase === "source" && !["environmentSource", "tests", "sourceCommand"].includes(kind)) continue
      if (digest(yield* fs.readFile(artifact.path)) !== artifact.digest)
        return yield* Effect.fail(new Error(`${kind} changed; register its updated patch location before continuing`))
    }
  })
  /** Require the repository copy to remain at its assigned base commit before applying patches or running checks. */
  const ensureCommit = Effect.fnUntraced(function* (worktree: string, commit: string) {
    const head = (yield* checked(worktree, ["rev-parse", "HEAD"])).toString("utf8").trim()
    if (head !== commit) return yield* Effect.fail(new Error("The checkout is no longer at its assigned commit"))
  })
  /**
   * Reset and clean the disposable source or target copy, then apply its registered patches in dependency order.
   * Return the failing artifact and Git diagnostics when a patch conflicts.
   */
  const assemble = Effect.fnUntraced(function* (state: typeof State.Type, phase: "source" | "target") {
    const worktree = phase === "source" ? state.workspaces.auditor : state.workspaces.orchestrator
    const commit = phase === "source" ? state.sourceAfter : state.target
    const kinds =
      phase === "source"
        ? (["environmentSource", "tests"] as const)
        : (["environmentTarget", "backport", "tests"] as const)
    const patches = kinds.flatMap((kind) => {
      const artifact = state.artifacts[kind]
      return artifact ? [{ kind, ...artifact }] : []
    })
    if (patches.length !== kinds.length)
      return yield* Effect.fail(
        new Error(`Missing patches: ${kinds.filter((kind) => !state.artifacts[kind]).join(", ")}`),
      )
    yield* verifyArtifacts(state, phase)
    yield* ensureCommit(worktree, commit)
    // Rebuild these disposable copies so retries never retain a previous candidate.
    yield* checked(worktree, ["reset", "--hard", commit])
    yield* checked(worktree, ["clean", "-fdx"])
    for (const patch of patches) {
      if (!(yield* fs.readFile(patch.path)).length) continue
      const result = yield* git(worktree, ["apply", "--index", "--", patch.path])
      if (result.exitCode !== 0)
        return {
          status: "needs_patch",
          worktree,
          artifact: patch.kind,
          diagnostics: result.stderr.toString("utf8"),
        } as const
    }
    return { status: "applied", worktree } as const
  })

  return {
    /** Reload the saved commits, workspaces, worker progress, artifacts, and validation state. */
    status: load,
    /**
     * Resolve the source and target commits, infer the source parent when possible, and save the original change.
     * Create five isolated repository copies, shared artifact directories, initial state, and memory.md.
     */
    prepare: Effect.fnUntraced(function* (
      directory: string,
      input: { repository: string; sourceBefore?: string; sourceAfter: string; target: string; root?: string },
    ) {
      const root = input.root ?? directory
      const workspaces = {
        orchestrator: path.join(root, ".workspace/orchestrator"),
        patcher: path.join(root, ".workspace/auto_patcher"),
        auditor: path.join(root, ".workspace/auto_auditor"),
        environmentSource: path.join(root, ".workspace/auto_env/source"),
        environmentTarget: path.join(root, ".workspace/auto_env/target"),
      }
      const paths = artifactPaths(root)
      for (const file of [...Object.values(workspaces), ...Object.values(paths)]) {
        if (yield* fs.exists(file)) return yield* Effect.fail(new Error(`Backport path already exists: ${file}`))
      }
      yield* fs.ensureDir(directory)
      // Resolve inputs before creating worker copies, so missing merge-parent input is retryable.
      const repository = path.join(directory, "repository")
      yield* checked(directory, ["clone", "--bare", "--no-local", "--", input.repository, repository])
      /** Resolve a commit reference to its full ID, fetching it from the origin when it is missing locally. */
      const resolve = Effect.fnUntraced(function* (ref: string) {
        if ((yield* git(repository, ["cat-file", "-e", `${ref}^{commit}`])).exitCode !== 0)
          yield* checked(repository, ["fetch", "--no-tags", "origin", ref])
        return (yield* checked(repository, ["rev-parse", "--verify", `${ref}^{commit}`])).toString("utf8").trim()
      })
      const sourceAfter = yield* resolve(input.sourceAfter)
      const target = yield* resolve(input.target)
      const parents = (yield* checked(repository, ["rev-list", "--parents", "-n", "1", sourceAfter]))
        .toString("utf8")
        .trim()
        .split(" ")
        .slice(1)
      const parent = input.sourceBefore ?? (parents.length === 1 ? parents[0] : undefined)
      if (!parent)
        return yield* Effect.fail(
          new Error("Supply sourceBefore explicitly for a source commit with zero or multiple parents"),
        )
      const sourceBefore = yield* resolve(parent)
      yield* checked(repository, ["merge-base", "--is-ancestor", sourceBefore, sourceAfter])
      // A fetched commit may have no branch; make both versions reachable in every worker clone.
      yield* checked(repository, ["update-ref", "refs/heads/backport-source", sourceAfter])
      yield* checked(repository, ["update-ref", "refs/heads/backport-target", target])
      const range = [sourceBefore, sourceAfter]
      const patch = yield* checked(repository, ["diff", "--binary", "--no-ext-diff", "--no-textconv", ...range, "--"])
      if (!patch.length) return yield* Effect.fail(new Error("The source commits have no changes between them"))
      const files = yield* checked(repository, ["diff", "--name-only", "-z", ...range, "--"])
      const source = yield* checked(repository, ["show", "-s", "--format=%s%n%n%b", sourceAfter])
      yield* Effect.forEach(
        Object.entries(workspaces),
        ([worker, worktree]) =>
          Effect.gen(function* () {
            yield* fs.ensureDir(path.dirname(worktree))
            yield* checked(directory, ["clone", "--no-checkout", "--no-local", "--", repository, worktree])
            yield* checked(worktree, [
              "checkout",
              "--detach",
              worker === "auditor" || worker === "environmentSource" ? sourceAfter : target,
            ])
          }),
        { concurrency: 3 },
      )
      yield* Effect.forEach(new Set(Object.values(paths).map((file) => path.dirname(file))), fs.ensureDir, {
        concurrency: 4,
      })
      const originalPatch = path.join(root, ".patches/orchestrator/original.patch")
      yield* fs.writeWithDirs(originalPatch, patch)
      const state: typeof State.Type = {
        root,
        sourceBefore,
        sourceAfter,
        target,
        originalPatch,
        sourceMessage: source.toString("utf8").trim().slice(0, 8_000),
        files: files.toString("utf8").split("\0").filter(Boolean),
        workspaces,
        workers: {
          patcher: { status: "pending", waitingFor: [] },
          auditor: { status: "pending", waitingFor: [] },
          "env-builder": { status: "pending", waitingFor: [] },
        },
        artifacts: {},
      }
      yield* save(directory, state)
      yield* remember(
        state,
        `# Backport ${sourceAfter} to ${target}\n\nSource before: ${sourceBefore}\nOriginal patch: ${originalPatch}\nWorkspaces: ${JSON.stringify(workspaces)}\nExpected artifacts: ${JSON.stringify(paths)}`,
      )
      return { status: "prepared", ...state, paths, memory: path.join(root, "memory.md") } as const
    }),

    /**
     * Record worker progress and register artifact paths after checking their owner, directory, and contents.
     * Hash updated files, invalidate affected validation and target assembly, and append a memory log entry.
     */
    update: Effect.fnUntraced(function* (directory: string, input: typeof Update.Type) {
      const state = yield* load(directory)
      const artifacts = { ...state.artifacts }
      const paths = artifactPaths(state.root)
      for (const artifact of input.artifacts) {
        if (owners[artifact.kind] !== input.agent)
          return yield* Effect.fail(new Error(`${input.agent} does not own ${artifact.kind}`))
        const file = yield* fs.realPath(artifact.path)
        const expected = yield* fs.realPath(path.dirname(paths[artifact.kind]))
        if (path.dirname(file) !== expected)
          return yield* Effect.fail(new Error(`${artifact.kind} must be published in ${expected}`))
        const content = yield* fs.readFile(file)
        if (!content.length && artifact.kind !== "environmentSource" && artifact.kind !== "environmentTarget")
          return yield* Effect.fail(new Error(`${artifact.kind} must not be empty`))
        artifacts[artifact.kind] = { path: file, digest: digest(content) }
      }
      const next = {
        ...state,
        artifacts,
        workers: {
          ...state.workers,
          [input.agent]: {
            ...state.workers[input.agent],
            status: input.status,
            waitingFor: input.waitingFor ?? [],
            sessionID: input.sessionID ?? state.workers[input.agent].sessionID,
          },
        },
        sourceValidation: input.artifacts.some((artifact) =>
          ["environmentSource", "tests", "sourceCommand"].includes(artifact.kind),
        )
          ? undefined
          : state.sourceValidation,
        applied: input.artifacts.length ? undefined : state.applied,
        finalPatch: input.artifacts.length ? undefined : state.finalPatch,
      }
      yield* save(directory, next)
      yield* remember(
        next,
        `## ${input.agent}: ${input.status}\n${input.summary}\nSession: ${next.workers[input.agent].sessionID ?? "unassigned"}\nWaiting for: ${next.workers[input.agent].waitingFor.join(", ")}\nArtifacts: ${JSON.stringify(input.artifacts)}`,
      )
      return next
    }),

    /** Rebuild the target candidate and save artifact and checkout hashes for the subsequent validation check. */
    apply: Effect.fnUntraced(function* (directory: string) {
      const state = yield* load(directory)
      const result = yield* assemble(state, "target")
      const applied =
        result.status === "applied"
          ? { artifacts: targetStamp(state), candidate: digest(yield* capture(result.worktree, state.target)) }
          : undefined
      yield* save(directory, { ...state, applied, finalPatch: undefined })
      yield* remember(state, `## Target patch assembly\n${JSON.stringify(result)}`)
      return result
    }),

    /**
     * Run AutoEnv's registered execution script and record its exit code and diagnostics.
     * Source validation rebuilds AutoAuditor's idle copy with its environment and tests. Target validation requires
     * current source validation and an unchanged assembled candidate, then exports only the implementation patch
     * when checks pass and the artifacts and checkout remain unchanged.
     */
    validate: Effect.fnUntraced(function* (directory: string, phase: "source" | "target") {
      const state = yield* load(directory)
      yield* verifyArtifacts(state, phase)
      const command = phase === "source" ? state.artifacts.sourceCommand : state.artifacts.targetCommand
      if (!command) return yield* Effect.fail(new Error(`Missing ${phase} Docker command`))
      if (phase === "target" && state.sourceValidation !== sourceStamp(state))
        return yield* Effect.fail(
          new Error("Validate the current test and environment patches against the source first"),
        )
      if (phase === "source") {
        if (state.workers.auditor.status === "running")
          return yield* Effect.fail(new Error("Wait for AutoAuditor to save its test patch and become idle"))
        yield* save(directory, { ...state, sourceValidation: undefined, finalPatch: undefined })
        const assembled = yield* assemble(state, "source")
        if (assembled.status !== "applied") return { ...assembled, phase } as const
      }
      const worktree = phase === "source" ? state.workspaces.auditor : state.workspaces.orchestrator
      const commit = phase === "source" ? state.sourceAfter : state.target
      yield* ensureCommit(worktree, commit)
      const patch = yield* capture(worktree, commit)
      if (
        phase === "target" &&
        (state.applied?.artifacts !== targetStamp(state) || state.applied.candidate !== digest(patch))
      )
        return yield* Effect.fail(
          new Error("Apply the current environment, backport, and test patches before target validation"),
        )
      if (phase === "target") yield* save(directory, { ...state, finalPatch: undefined })
      const executed = yield* processes
        .run(ChildProcess.make("sh", [command.path], { cwd: worktree, stdin: "ignore" }), {
          timeout: "10 minutes",
          maxOutputBytes: 16_000,
          maxErrorBytes: 16_000,
        })
        .pipe(Effect.result)
      const check = {
        phase,
        command: ["sh", command.path],
        exitCode: executed._tag === "Success" ? executed.success.exitCode : null,
        diagnostics:
          executed._tag === "Success"
            ? [executed.success.stdout.toString("utf8"), executed.success.stderr.toString("utf8")].join("\n")
            : executed.failure.message,
      }
      yield* remember(state, `## ${phase} validation\n${JSON.stringify(check)}`)
      if (check.exitCode !== 0) return { status: "needs_review", checks: [check] } as const
      yield* verifyArtifacts(state, phase)
      if (!(yield* capture(worktree, commit)).equals(patch))
        return { status: "checkout_changed", checks: [check] } as const
      if (phase === "source") {
        yield* save(directory, { ...state, sourceValidation: sourceStamp(state), finalPatch: undefined })
        return { status: "source_validated", checks: [check] } as const
      }
      const backport = state.artifacts.backport
      if (!backport) return yield* Effect.fail(new Error("Missing backport patch"))
      const finalPatch = path.join(state.root, ".patches/orchestrator/backport.patch")
      yield* fs.writeFile(finalPatch, yield* fs.readFile(backport.path))
      yield* save(directory, { ...state, finalPatch })
      yield* remember(state, `## Validated backport\n${finalPatch}`)
      return { status: "validated", finalPatch, checks: [check] } as const
    }),
  }
}
