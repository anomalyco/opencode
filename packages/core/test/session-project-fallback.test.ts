import { describe, expect } from "bun:test"
import fs from "fs/promises"
import path from "path"
import { pathToFileURL } from "url"
import { Media, MediaPart, Message, ToolCallPart, ToolResultPart } from "@opencode/ai/effect"
import { ChatCompletions } from "@opencode/ai/apis"
import { Agent } from "@opencode/schema/agent"
import { Money } from "@opencode/schema/money"
import { Base64, FileAttachment } from "@opencode/schema/prompt"
import { Session } from "@opencode/schema/session"
import { Workspace } from "@opencode/schema/workspace"
import { App } from "@opencode/core/app"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Environment } from "@opencode/core/environment/index"
import { Location } from "@opencode/core/location"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Project } from "@opencode/core/project"
import { AbsolutePath } from "@opencode/core/schema"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionModelRequest } from "@opencode/core/session/model-request"
import { SessionProjectFallback } from "@opencode/core/session/project-fallback"
import { SessionModelTransport } from "@opencode/core/session/model-transport"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Hash } from "@opencode/util/hash"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Context, DateTime, Deferred, Effect, Fiber, Stream } from "effect"
import { TestClock } from "effect/testing"
import type { ChildProcessSpawner } from "effect/process"
import { languageModel } from "../../ai/test/lib/model"
import { initGit, initRepo } from "./fixture/git"
import { location } from "./fixture/location"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"

const BaseLayer = AppNodeBuilder.build(
  LayerNode.group([App.node, PluginHooks.node, FSUtil.node, Global.node, Project.node]),
)

const it = testEffect(BaseLayer)

const model = SessionRunnerModel.resolved(
  languageModel({
    id: "gpt-5.5",
    provider: "test",
    api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1" }),
  }),
  {
    capabilities: { tools: true, input: ["text"], output: ["text"] },
    cost: [],
    limit: { context: 200_000, output: 32_000 },
  },
)

const transport = SessionModelTransport.Service.of({
  context: () => Context.empty(),
  close: () => Effect.void,
  closeAll: Effect.void,
})

const makeSession = (directory: AbsolutePath, projectID: Project.ID, id = "ses_project_fallback") =>
  Session.Info.make({
    id: Session.ID.make(id),
    projectID,
    cost: Money.USD.zero,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: DateTime.makeUnsafe(0), updated: DateTime.makeUnsafe(0) },
    location: Location.Ref.make({ directory }),
  })

const toolStep = (name: string, input: Record<string, unknown>, id = "call_1") => [
  Message.make({
    role: "assistant",
    content: [ToolCallPart.make({ id, name, input })],
  }),
  Message.tool(ToolResultPart.make({ id, name, result: "ok" })),
]

const projectHeader = (requests: SessionModelRequest.Interface, session: Session.Info, messages: Array<Message>) =>
  requests
    .primary({
      session,
      agent: Agent.ID.make("build"),
      model,
      system: [],
      messages,
    })
    .pipe(Effect.map((prepared) => prepared.request.http?.headers?.["x-opencode-project"]))

// Tool paths reach the resolver absolute, so on Windows `/work/repo` arrives as `C:\work\repo`. Match `path.resolve`d roots.
const makeSpyProject = (resolver: (input: AbsolutePath, options?: Project.ResolveOptions) => Project.Resolved) => {
  const calls: Array<{ readonly input: AbsolutePath; readonly options?: Project.ResolveOptions }> = []
  const service = Project.Service.of({
    list: () => Effect.succeed([]),
    update: () => Effect.die("unused"),
    activate: () => Effect.void,
    sweep: () => Effect.void,
    resolve: (input, options) =>
      Effect.sync(() => {
        calls.push({ input, options })
        return resolver(input, options)
      }),
  })
  return { calls, service }
}

const resolvedVcs = (dir: string, id: string): Project.Resolved => {
  const absolute = AbsolutePath.make(dir)
  return {
    id: Project.ID.make(id),
    directory: absolute,
    canonical: absolute,
    vcs: { type: "git", store: AbsolutePath.make(path.join(dir, ".git")) },
  }
}

const resolvedPlain = (dir: string): Project.Resolved => {
  const absolute = AbsolutePath.make(dir)
  return {
    id: Project.ID.make(Hash.fast(`directory:${absolute}`)),
    directory: absolute,
    canonical: absolute,
    vcs: undefined,
  }
}

const makeHandle = (stdout: string, exitCode: number) =>
  ({
    stdout: Stream.make(new TextEncoder().encode(stdout)),
    stderr: Stream.empty,
    exitCode: Effect.succeed(exitCode),
    kill: () => Effect.void,
  }) as unknown as ChildProcessSpawner.ChildProcessHandle

const makeRemoteEnv = (
  workspaceID: Workspace.ID,
  handler: (args: ReadonlyArray<string>) => { readonly stdout: string; readonly exitCode: number },
  files: Record<string, string> = {},
) => {
  const spawns: Array<ReadonlyArray<string>> = []
  const spawner = {
    spawn: (cmd: unknown) =>
      Effect.sync(() => {
        const args = (cmd as { readonly args: ReadonlyArray<string> }).args
        spawns.push(args)
        const result = handler(args)
        return makeHandle(result.stdout, result.exitCode)
      }),
  } as unknown as ChildProcessSpawner.ChildProcessSpawner["Service"]

  const read = (target: string) =>
    target in files
      ? Effect.succeed({
          info: { type: "file" as const, size: files[target]!.length, mtimeMs: 0 },
          bytes: new TextEncoder().encode(files[target]!),
        })
      : Effect.fail(new Environment.NotFound({ path: target }))

  return {
    spawns,
    env: Environment.workspace(workspaceID, { spawner, overrides: { read } }),
  }
}

describe("SessionModelRequest project header fallback", () => {
  it.effect("does zero fallback lookups and keeps session.projectID when location already has VCS", () =>
    Effect.gen(function* () {
      const root = AbsolutePath.make("/work/main-repo")
      const sessionProjectID = Project.ID.make("proj_main_repo")
      const spy = makeSpyProject((dir) => resolvedVcs(dir, "proj_other_repo"))
      const loc = location(Location.Ref.make({ directory: root }), {
        vcs: { type: "git", store: AbsolutePath.make("/work/main-repo/.git") },
      })
      const requests = yield* SessionModelRequest.Service.pipe(
        Effect.provide(SessionModelRequest.layer),
        Effect.provideService(Location.Service, Location.Service.of(loc)),
        Effect.provideService(Project.Service, spy.service),
        Effect.provideService(SessionModelTransport.Service, transport),
      )

      const header = yield* projectHeader(requests, makeSession(root, sessionProjectID), [
        Message.user("edit other repo"),
        ...toolStep("edit", { path: "/work/other-repo/src/index.ts", oldString: "a", newString: "b" }),
      ])

      expect(header).toBe(sessionProjectID)
      expect(spy.calls).toHaveLength(0)
    }),
  )

  it.live(
    "resolves across turns outside Git, carries forward, switches repos, and uses structured file:// attachments",
    () =>
      Effect.gen(function* () {
        const tmp = yield* tmpdirScoped("oc-proj-fallback-")
        const home = path.join(tmp.path, "home")
        const repoA = path.join(tmp.path, "repo-a")
        const repoB = path.join(tmp.path, "repo-b")
        yield* Effect.promise(() =>
          Promise.all([
            fs.mkdir(home, { recursive: true }),
            fs.mkdir(path.join(repoA, "src"), { recursive: true }),
            fs.mkdir(path.join(repoB, "src"), { recursive: true }),
          ]),
        )
        yield* Effect.promise(() => Promise.all([initRepo(repoA), initRepo(repoB)]))
        yield* Effect.promise(() =>
          Promise.all([
            fs.appendFile(
              path.join(repoA, ".git", "config"),
              '[remote "origin"]\n\turl = https://github.com/Example/Repo-A.git\n',
            ),
            fs.appendFile(
              path.join(repoB, ".git", "config"),
              '[remote "origin"]\n\turl = https://github.com/Example/Repo-B.git\n',
            ),
          ]),
        )
        const fileA = path.join(repoA, "src", "a.ts")
        const fileB = path.join(repoB, "src", "b.ts")
        yield* Effect.promise(() =>
          Promise.all([fs.writeFile(fileA, "export const a = 1\n"), fs.writeFile(fileB, "export const b = 2\n")]),
        )

        const project = yield* Project.Service
        const resolvedA = yield* project.resolve(AbsolutePath.make(repoA), { persist: false })
        const resolvedB = yield* project.resolve(AbsolutePath.make(repoB), { persist: false })
        expect(resolvedA.id).not.toBe(resolvedB.id)

        const homeAbs = AbsolutePath.make(home)
        const sessionProjectID = Project.ID.make(Hash.fast(`directory:${homeAbs}`))
        const loc = location(Location.Ref.make({ directory: homeAbs }))
        const requests = yield* SessionModelRequest.Service.pipe(
          Effect.provide(SessionModelRequest.layer),
          Effect.provideService(Location.Service, Location.Service.of(loc)),
          Effect.provideService(SessionModelTransport.Service, transport),
        )

        // Turn 1 step 1 (no attachments): keeps session.projectID
        const session = makeSession(homeAbs, sessionProjectID, "ses_turns")
        expect(yield* projectHeader(requests, session, [Message.user("hello")])).toBe(sessionProjectID)

        // Turn 1 step 1 with structured replay attachment (even when file.name is a bare basename)
        const replayed = SessionModelRequest.replay({
          model,
          attachmentPaths: undefined,
          messages: [
            SessionMessage.User.make({
              id: SessionMessage.ID.make("msg_u1"),
              time: { created: DateTime.makeUnsafe(0) },
              text: "check this file",
              files: [
                FileAttachment.create({
                  data: Base64.make(Buffer.from("export const a = 1").toString("base64")),
                  mime: "text/plain",
                  name: "a.ts",
                  source: { type: "uri", uri: pathToFileURL(fileA).href },
                }),
              ],
            }),
          ],
        })
        expect(
          yield* projectHeader(
            requests,
            makeSession(homeAbs, sessionProjectID, "ses_attach_replay"),
            replayed.messages,
          ),
        ).toBe(resolvedA.id)

        // Turn 1 step 1 with structured file:// MediaPart
        const mediaAttached = [
          Message.make({
            role: "user",
            content: [MediaPart.make(Media.url(pathToFileURL(fileA).href, { mediaType: "application/pdf" }))],
          }),
        ]
        expect(
          yield* projectHeader(requests, makeSession(homeAbs, sessionProjectID, "ses_attach_media"), mediaAttached),
        ).toBe(resolvedA.id)

        // Turn 1 step 2 (read in repoA) -> Turn 2 chat-only (carries repoA) -> Turn 3 edit in repoB (switches)
        const turn1Step2 = [Message.user("inspect repo a"), ...toolStep("read", { path: fileA }, "c1")]
        expect(yield* projectHeader(requests, session, turn1Step2)).toBe(resolvedA.id)
        expect(session.projectID).toBe(sessionProjectID)

        const turn2 = [...turn1Step2, Message.assistant("Looks good."), Message.user("Summarize?")]
        expect(yield* projectHeader(requests, session, turn2)).toBe(resolvedA.id)

        const turn3 = [
          ...turn2,
          Message.assistant("Summary..."),
          Message.user("Now edit repo B"),
          ...toolStep("edit", { path: fileB, oldString: "2", newString: "3" }, "c2"),
        ]
        expect(yield* projectHeader(requests, session, turn3)).toBe(resolvedB.id)

        // Reading a repository directory directly and editing via relative path both resolve
        expect(
          yield* projectHeader(requests, makeSession(homeAbs, sessionProjectID, "ses_dir_read"), [
            Message.user("list repo A"),
            ...toolStep("read", { path: repoA }, "c3"),
          ]),
        ).toBe(resolvedA.id)
        expect(
          yield* projectHeader(requests, makeSession(homeAbs, sessionProjectID, "ses_rel"), [
            Message.user("edit relative path"),
            ...toolStep("edit", { path: path.relative(home, fileB), oldString: "2", newString: "3" }, "c4"),
          ]),
        ).toBe(resolvedB.id)

        // Local and remote produce the exact same ID for the same mixed-case remote URL (shared Project.remoteID)
        const workspaceID = Workspace.ID.make("wrk_shared_id")
        const remoteRoot = AbsolutePath.make("/workspace")
        const remoteSessionID = Project.ID.make(Hash.fast(`directory:${remoteRoot}`))
        const remote = makeRemoteEnv(workspaceID, (args) =>
          args.includes("get-url")
            ? { stdout: "https://github.com/Example/Repo-A.git\n", exitCode: 0 }
            : { stdout: "", exitCode: 128 },
        )
        const remoteLoc = {
          ...location(Location.Ref.make({ directory: remoteRoot, workspaceID })),
          project: { id: remoteSessionID, directory: remoteRoot, canonical: remoteRoot },
        }
        const remoteRequests = yield* SessionModelRequest.Service.pipe(
          Effect.provide(SessionModelRequest.layer),
          Effect.provideService(Location.Service, Location.Service.of(remoteLoc)),
          Effect.provideService(Environment.Service, Environment.Service.of(remote.env)),
          Effect.provideService(SessionModelTransport.Service, transport),
        )
        expect(
          yield* projectHeader(remoteRequests, makeSession(remoteRoot, remoteSessionID, "ses_remote_same"), [
            Message.user("edit remote repo"),
            ...toolStep("edit", { path: "/workspace/repo-a/src/a.ts", oldString: "a", newString: "b" }),
          ]),
        ).toBe(resolvedA.id)
      }),
  )

  it.effect("prefers writes and explicit shell workdir over reads, ignores prose attachments and shell commands", () =>
    Effect.gen(function* () {
      const root = AbsolutePath.make("/home/user")
      const sessionProjectID = Project.ID.make("proj_home")
      const spy = makeSpyProject((dir) => {
        if (dir.startsWith(path.resolve("/work/ref-repo"))) return resolvedVcs("/work/ref-repo", "proj_ref")
        if (dir.startsWith(path.resolve("/work/edit-repo"))) return resolvedVcs("/work/edit-repo", "proj_edit")
        if (dir.startsWith(path.resolve("/work/write-repo"))) return resolvedVcs("/work/write-repo", "proj_write")
        if (dir.startsWith(path.resolve("/work/patch-repo"))) return resolvedVcs("/work/patch-repo", "proj_patch")
        if (dir.startsWith(path.resolve("/work/shell-repo"))) return resolvedVcs("/work/shell-repo", "proj_shell")
        return resolvedPlain(dir)
      })

      const loc = location(Location.Ref.make({ directory: root }))
      const requests = yield* SessionModelRequest.Service.pipe(
        Effect.provide(SessionModelRequest.layer),
        Effect.provideService(Location.Service, Location.Service.of(loc)),
        Effect.provideService(Project.Service, spy.service),
        Effect.provideService(SessionModelTransport.Service, transport),
      )

      // Bare filename in rendered "Attached file: package.json" prose is NOT scraped or resolved against session dir
      expect(
        yield* projectHeader(requests, makeSession(root, sessionProjectID, "ses_prose"), [
          Message.make({
            role: "user",
            content: [{ type: "text", text: "\n\nAttached file: package.json\n\n{}" }],
          }),
        ]),
      ).toBe(sessionProjectID)
      expect(spy.calls).toHaveLength(0)

      // edit beats newer read/grep/glob in the same turn
      expect(
        yield* projectHeader(requests, makeSession(root, sessionProjectID, "ses_edit"), [
          Message.user("edit and cross-check reference"),
          ...toolStep("edit", { path: "/work/edit-repo/src/a.ts", oldString: "x", newString: "y" }, "c1"),
          ...toolStep("read", { path: "/work/ref-repo/src/ref.ts" }, "c2"),
          ...toolStep("grep", { pattern: "foo", path: "/work/ref-repo/src" }, "c3"),
          ...toolStep("glob", { pattern: "*.ts", path: "/work/ref-repo" }, "c4"),
        ]),
      ).toBe(Project.ID.make("proj_edit"))

      // write beats read
      expect(
        yield* projectHeader(requests, makeSession(root, sessionProjectID, "ses_write"), [
          Message.user("write file"),
          ...toolStep("write", { path: "/work/write-repo/src/new.ts", content: "hi" }, "c1"),
          ...toolStep("read", { path: "/work/ref-repo/src/ref.ts" }, "c2"),
        ]),
      ).toBe(Project.ID.make("proj_write"))

      // patch beats read (parsed via Patch.parse)
      const patchText = [
        "*** Begin Patch",
        "*** Update File: /work/patch-repo/src/app.ts",
        "@@",
        "-a",
        "+b",
        "*** End Patch",
      ].join("\n")
      expect(
        yield* projectHeader(requests, makeSession(root, sessionProjectID, "ses_patch"), [
          Message.user("apply patch"),
          ...toolStep("patch", { patchText }, "c1"),
          ...toolStep("read", { path: "/work/ref-repo/src/ref.ts" }, "c2"),
        ]),
      ).toBe(Project.ID.make("proj_patch"))

      // shell workdir beats read, while arbitrary `cd ...` commands without workdir are ignored
      expect(
        yield* projectHeader(requests, makeSession(root, sessionProjectID, "ses_shell"), [
          Message.user("run tests"),
          ...toolStep("shell", { command: "bun test", workdir: "/work/shell-repo" }, "c1"),
          ...toolStep("read", { path: "/work/ref-repo/src/ref.ts" }, "c2"),
        ]),
      ).toBe(Project.ID.make("proj_shell"))

      expect(
        yield* projectHeader(requests, makeSession(root, sessionProjectID, "ses_cd_cmd"), [
          Message.user("run cd command"),
          ...toolStep("shell", { command: "cd /work/shell-repo && git status" }, "c1"),
        ]),
      ).toBe(sessionProjectID)

      expect(spy.calls.length).toBeGreaterThan(0)
      for (const call of spy.calls) expect(call.options?.persist).toBe(false)
    }),
  )

  it.effect("ignores OpenCode internal data, config, cache, state, and tmp paths", () =>
    Effect.gen(function* () {
      const global = yield* Global.Service
      const root = AbsolutePath.make(global.home)
      const sessionProjectID = Project.ID.make("proj_home")
      const spy = makeSpyProject((dir) => resolvedVcs(dir, "proj_should_not_be_used"))
      const loc = location(Location.Ref.make({ directory: root }))
      const requests = yield* SessionModelRequest.Service.pipe(
        Effect.provide(SessionModelRequest.layer),
        Effect.provideService(Location.Service, Location.Service.of(loc)),
        Effect.provideService(Project.Service, spy.service),
        Effect.provideService(SessionModelTransport.Service, transport),
      )

      const internalFiles = [
        path.join(global.data, "scratch", "note.md"),
        path.join(global.data, "repos", "some-repo", "README.md"),
        path.join(global.config, "skills", "my-skill", "SKILL.md"),
        "~/.local/share/opencode/scratch/tilde-note.md",
        "~/.config/opencode/skills/tilde-skill/SKILL.md",
        path.join(global.cache, "models.json"),
        path.join(global.state, "kv.json"),
        path.join(global.tmp, "temp.txt"),
      ]

      const messages: Array<Message> = [Message.user("inspect opencode files")]
      internalFiles.forEach((file, index) => {
        messages.push(...toolStep("edit", { path: file, oldString: "a", newString: "b" }, `c${index}`))
      })

      expect(yield* projectHeader(requests, makeSession(root, sessionProjectID), messages)).toBe(sessionProjectID)
      expect(spy.calls).toHaveLength(0)
    }),
  )

  it.live("does not override session.projectID for non-git dirs or empty git repos without remote/commits", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped("oc-proj-nongit-")
      const home = path.join(tmp.path, "home")
      const nonGit = path.join(tmp.path, "plain-dir")
      const emptyGit = path.join(tmp.path, "empty-git")
      yield* Effect.promise(() =>
        Promise.all([
          fs.mkdir(home, { recursive: true }),
          fs.mkdir(nonGit, { recursive: true }),
          fs.mkdir(emptyGit, { recursive: true }),
        ]),
      )
      yield* Effect.promise(() => initGit(emptyGit))
      const plainFile = path.join(nonGit, "notes.txt")
      const emptyGitFile = path.join(emptyGit, "README.md")
      yield* Effect.promise(() => Promise.all([fs.writeFile(plainFile, "hello"), fs.writeFile(emptyGitFile, "hello")]))

      const homeAbs = AbsolutePath.make(home)
      const sessionProjectID = Project.ID.make(Hash.fast(`directory:${homeAbs}`))
      const loc = location(Location.Ref.make({ directory: homeAbs }))
      const requests = yield* SessionModelRequest.Service.pipe(
        Effect.provide(SessionModelRequest.layer),
        Effect.provideService(Location.Service, Location.Service.of(loc)),
        Effect.provideService(SessionModelTransport.Service, transport),
      )

      expect(
        yield* projectHeader(requests, makeSession(homeAbs, sessionProjectID, "ses_plain"), [
          Message.user("edit plain dir"),
          ...toolStep("edit", { path: plainFile, oldString: "hello", newString: "world" }),
        ]),
      ).toBe(sessionProjectID)

      expect(
        yield* projectHeader(requests, makeSession(homeAbs, sessionProjectID, "ses_empty_git"), [
          Message.user("edit empty git dir"),
          ...toolStep("edit", { path: emptyGitFile, oldString: "hello", newString: "world" }),
        ]),
      ).toBe(sessionProjectID)
    }),
  )

  it.live("skips history paths that cannot be resolved instead of failing the request", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped("oc-proj-unresolvable-")
      const home = AbsolutePath.make(path.join(tmp.path, "home"))
      const repo = path.join(tmp.path, "repo")
      yield* Effect.promise(() => Promise.all([fs.mkdir(home), fs.mkdir(repo)]))
      yield* Effect.promise(() => initRepo(repo))
      yield* Effect.promise(() => fs.writeFile(path.join(home, "notes.txt"), "hello\n"))
      const project = yield* Project.Service
      const resolved = yield* project.resolve(AbsolutePath.make(repo), { persist: false })
      const sessionProjectID = Project.ID.make(Hash.fast(`directory:${home}`))
      const requests = yield* SessionModelRequest.Service.pipe(
        Effect.provide(SessionModelRequest.layer),
        Effect.provideService(Location.Service, Location.Service.of(location(Location.Ref.make({ directory: home })))),
        Effect.provideService(SessionModelTransport.Service, transport),
      )
      const unresolvable = [
        ...toolStep("glob", { path: "C:\0", pattern: "**/*.pdf" }, "c1"),
        ...toolStep("glob", { path: "notes.txt/nested", pattern: "**/*.pdf" }, "c2"),
        ...toolStep("shell", { command: "ls", workdir: "bad\0dir" }, "c3"),
      ]

      expect(
        yield* projectHeader(requests, makeSession(home, sessionProjectID, "ses_unresolvable"), [
          Message.user("find the PDFs"),
          ...unresolvable,
        ]),
      ).toBe(sessionProjectID)
      expect(
        yield* projectHeader(requests, makeSession(home, sessionProjectID, "ses_unresolvable_repo"), [
          Message.user("find the PDFs"),
          ...toolStep("glob", { path: repo, pattern: "**/*.pdf" }, "c0"),
          ...unresolvable,
        ]),
      ).toBe(resolved.id)
    }),
  )

  it.effect("caches directory lookups and uses an incremental per-session cursor that resets on rewind", () =>
    Effect.gen(function* () {
      const root = AbsolutePath.make("/home/user")
      const sessionProjectID = Project.ID.make("proj_home")
      const spy = makeSpyProject((dir) => {
        if (dir.startsWith(path.resolve("/work/cached-repo"))) return resolvedVcs("/work/cached-repo", "proj_cached")
        if (dir.startsWith(path.resolve("/work/ref-repo"))) return resolvedVcs("/work/ref-repo", "proj_ref")
        return resolvedPlain(dir)
      })
      const loc = location(Location.Ref.make({ directory: root }))
      const requests = yield* SessionModelRequest.Service.pipe(
        Effect.provide(SessionModelRequest.layer),
        Effect.provideService(Location.Service, Location.Service.of(loc)),
        Effect.provideService(Project.Service, spy.service),
        Effect.provideService(SessionModelTransport.Service, transport),
      )

      // Directory cache: repeat files in same dir only resolve once (positive and negative)
      const cacheSession = makeSession(root, sessionProjectID, "ses_cache")
      const step2 = [
        Message.user("work in repo"),
        ...toolStep("edit", { path: "/work/cached-repo/src/a.ts", oldString: "1", newString: "2" }, "c1"),
      ]
      const step3 = [
        ...step2,
        ...toolStep("edit", { path: "/work/cached-repo/src/b.ts", oldString: "1", newString: "2" }, "c2"),
      ]
      expect(yield* projectHeader(requests, cacheSession, step2)).toBe(Project.ID.make("proj_cached"))
      expect(yield* projectHeader(requests, cacheSession, step3)).toBe(Project.ID.make("proj_cached"))
      expect(spy.calls).toHaveLength(1)

      // Same-turn read after write keeps write without resolving reference repo
      const step4 = [...step3, ...toolStep("read", { path: "/work/ref-repo/src/r.ts" }, "c3")]
      expect(yield* projectHeader(requests, cacheSession, step4)).toBe(Project.ID.make("proj_cached"))
      expect(spy.calls).toHaveLength(1)

      // Incremental cursor: appending messages in a long session outside Git does not re-read earlier messages
      const fallback = yield* SessionProjectFallback.make.pipe(
        Effect.provideService(Location.Service, Location.Service.of(loc)),
        Effect.provideService(Project.Service, spy.service),
      )
      const cursorSessionID = Session.ID.make("ses_cursor")
      const [firstAssistant, firstTool] = toolStep(
        "edit",
        { path: "/tmp/non-git-dir/a.txt", oldString: "1", newString: "2" },
        "nc1",
      )
      let earlierContentReads = 0
      const originalContent = firstAssistant!.content
      Object.defineProperty(firstAssistant, "content", {
        get() {
          earlierContentReads++
          return originalContent
        },
        configurable: true,
      })

      const initial = [Message.user("start"), firstAssistant!, firstTool!]
      expect(yield* fallback.resolve(cursorSessionID, sessionProjectID, initial)).toBe(sessionProjectID)
      const readsAfterFirst = earlierContentReads
      expect(readsAfterFirst).toBeGreaterThan(0)
      expect(spy.calls).toHaveLength(2)

      // Subsequent steps with new messages never re-scan `firstAssistant`
      const extended = [...initial, Message.assistant("ok"), Message.user("follow up 1")]
      expect(yield* fallback.resolve(cursorSessionID, sessionProjectID, extended)).toBe(sessionProjectID)
      expect(earlierContentReads).toBe(readsAfterFirst)

      // Rewind (`messages.length < prevCount`) re-scans cleanly
      expect(yield* projectHeader(requests, cacheSession, [Message.user("work in repo")])).toBe(sessionProjectID)
    }),
  )

  it.effect("retries a timed-out lookup after the failure TTL instead of pinning null in the session cursor", () =>
    Effect.gen(function* () {
      const root = AbsolutePath.make("/home/user")
      const sessionProjectID = Project.ID.make("proj_home")
      const started = yield* Deferred.make<void>()
      let attempt = 0
      const flakyProject = Project.Service.of({
        list: () => Effect.succeed([]),
        update: () => Effect.die("unused"),
        activate: () => Effect.void,
        sweep: () => Effect.void,
        resolve: (input) => {
          attempt++
          if (attempt === 1) return Deferred.succeed(started, undefined).pipe(Effect.andThen(Effect.never))
          return Effect.succeed(resolvedVcs(input, "proj_recovered"))
        },
      })

      const loc = location(Location.Ref.make({ directory: root }))
      const requests = yield* SessionModelRequest.Service.pipe(
        Effect.provide(SessionModelRequest.layer),
        Effect.provideService(Location.Service, Location.Service.of(loc)),
        Effect.provideService(Project.Service, flakyProject),
        Effect.provideService(SessionModelTransport.Service, transport),
      )

      const session = makeSession(root, sessionProjectID, "ses_retry")
      const messages = [
        Message.user("edit slow repo"),
        ...toolStep("edit", { path: "/work/slow-repo/src/index.ts", oldString: "a", newString: "b" }),
      ]

      // First request hits the 2s resolve timeout -> falls back to session.projectID
      const first = yield* Effect.forkChild(projectHeader(requests, session, messages), { startImmediately: true })
      yield* Deferred.await(started)
      yield* Effect.yieldNow
      yield* TestClock.adjust("2 seconds")
      expect(yield* Fiber.join(first)).toBe(sessionProjectID)
      expect(attempt).toBe(1)

      // Within the 30s failure TTL, the cached transient miss prevents hammering
      expect(yield* projectHeader(requests, session, messages)).toBe(sessionProjectID)
      expect(attempt).toBe(1)

      // After the 30s failure TTL expires, the same session retries and resolves the Git repo
      yield* TestClock.adjust("31 seconds")
      expect(yield* projectHeader(requests, session, messages)).toBe(Project.ID.make("proj_recovered"))
      expect(attempt).toBe(2)
    }),
  )

  it.effect(
    "resolves remote workspace repos (remote -> .git/opencode -> root commit) and stays no-op when already resolved",
    () =>
      Effect.gen(function* () {
        const workspaceID = Workspace.ID.make("wrk_remote_all")
        const root = AbsolutePath.make("/workspace")
        const sessionProjectID = Project.ID.make(Hash.fast(`directory:${root}`))
        const commitSha = "1234567890abcdef1234567890abcdef12345678"
        const cachedProjectID = Project.ID.make("cached_repo_id_123")

        const remote = makeRemoteEnv(
          workspaceID,
          (args) => {
            const dir = args[1] ?? ""
            if (dir.startsWith("/workspace/with-remote")) {
              if (args.includes("get-url")) return { stdout: "https://github.com/anomalyco/example.git\n", exitCode: 0 }
            }
            if (dir.startsWith("/workspace/with-cached")) {
              if (args.includes("get-url")) return { stdout: "", exitCode: 2 }
              if (args.includes("--git-common-dir")) return { stdout: "/workspace/with-cached/.git\n", exitCode: 0 }
              if (args.includes("rev-list")) return { stdout: `${commitSha}\n`, exitCode: 0 }
            }
            if (dir.startsWith("/workspace/root-only")) {
              if (args.includes("get-url")) return { stdout: "", exitCode: 2 }
              if (args.includes("--git-common-dir")) return { stdout: "/workspace/root-only/.git\n", exitCode: 0 }
              if (args.includes("rev-list")) return { stdout: `${commitSha}\n`, exitCode: 0 }
            }
            return { stdout: "", exitCode: 128 }
          },
          {
            "/workspace/with-cached/.git/opencode": `${cachedProjectID}\n`,
          },
        )

        const loc = {
          ...location(Location.Ref.make({ directory: root, workspaceID })),
          project: { id: sessionProjectID, directory: root, canonical: root },
        }
        const requests = yield* SessionModelRequest.Service.pipe(
          Effect.provide(SessionModelRequest.layer),
          Effect.provideService(Location.Service, Location.Service.of(loc)),
          Effect.provideService(Environment.Service, Environment.Service.of(remote.env)),
          Effect.provideService(SessionModelTransport.Service, transport),
        )

        // 1. Remote origin URL (cached across files in same dir)
        const expectedRemote = Project.ID.make(Hash.fast("git-remote:github.com/anomalyco/example"))
        expect(
          yield* projectHeader(requests, makeSession(root, sessionProjectID, "ses_r1"), [
            Message.user("edit remote repo"),
            ...toolStep("edit", { path: "/workspace/with-remote/src/a.ts", oldString: "a", newString: "b" }),
          ]),
        ).toBe(expectedRemote)
        const spawnsAfterRemote = remote.spawns.length
        expect(
          yield* projectHeader(requests, makeSession(root, sessionProjectID, "ses_r1b"), [
            Message.user("edit remote repo"),
            ...toolStep("edit", { path: "/workspace/with-remote/src/b.ts", oldString: "a", newString: "b" }),
          ]),
        ).toBe(expectedRemote)
        expect(remote.spawns.length).toBe(spawnsAfterRemote)

        // 2. Cached `<commonDir>/opencode` takes precedence over root commit
        expect(
          yield* projectHeader(requests, makeSession(root, sessionProjectID, "ses_r2"), [
            Message.user("edit cached repo"),
            ...toolStep("edit", { path: "/workspace/with-cached/index.ts", oldString: "a", newString: "b" }),
          ]),
        ).toBe(cachedProjectID)

        // 3. Root commit fallback when neither remote nor `<commonDir>/opencode` exists
        expect(
          yield* projectHeader(requests, makeSession(root, sessionProjectID, "ses_r3"), [
            Message.user("edit root-only repo"),
            ...toolStep("edit", { path: "/workspace/root-only/index.ts", oldString: "a", newString: "b" }),
          ]),
        ).toBe(Project.ID.make(commitSha))

        // 4. Non-git remote dir keeps session.projectID
        expect(
          yield* projectHeader(requests, makeSession(root, sessionProjectID, "ses_r4"), [
            Message.user("edit plain remote dir"),
            ...toolStep("edit", { path: "/workspace/plain/index.ts", oldString: "a", newString: "b" }),
          ]),
        ).toBe(sessionProjectID)

        // 5. Already-resolved remote workspace project stays a no-op even with location.vcs === undefined
        const resolvedWorkspaceID = Workspace.ID.make("wrk_remote_resolved")
        const mainRoot = AbsolutePath.make("/workspace/main-repo")
        const mainProjectID = Project.ID.make(Hash.fast("git-remote:github.com/owner/main-repo"))
        const resolvedRemote = makeRemoteEnv(resolvedWorkspaceID, () => ({
          stdout: "https://github.com/owner/other-repo.git\n",
          exitCode: 0,
        }))
        const resolvedLoc = {
          ...location(Location.Ref.make({ directory: mainRoot, workspaceID: resolvedWorkspaceID })),
          project: { id: mainProjectID, directory: mainRoot, canonical: mainRoot },
          vcs: undefined,
        }
        const resolvedRequests = yield* SessionModelRequest.Service.pipe(
          Effect.provide(SessionModelRequest.layer),
          Effect.provideService(Location.Service, Location.Service.of(resolvedLoc)),
          Effect.provideService(Environment.Service, Environment.Service.of(resolvedRemote.env)),
          Effect.provideService(SessionModelTransport.Service, transport),
        )
        expect(
          yield* projectHeader(resolvedRequests, makeSession(mainRoot, mainProjectID, "ses_r5"), [
            Message.user("read reference repo"),
            ...toolStep("read", { path: "/workspace/ref-repo/src/index.ts" }),
          ]),
        ).toBe(mainProjectID)
        expect(resolvedRemote.spawns).toHaveLength(0)
      }),
  )
})
