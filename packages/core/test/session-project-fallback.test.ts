import { describe, expect } from "bun:test"
import fs from "fs/promises"
import path from "path"
import { pathToFileURL } from "url"
import { Message, ToolCallPart, ToolResultPart } from "@opencode/ai/effect"
import { ChatCompletions } from "@opencode/ai/apis"
import { Agent } from "@opencode/schema/agent"
import { Money } from "@opencode/schema/money"
import { Session } from "@opencode/schema/session"
import { Workspace } from "@opencode/schema/workspace"
import { App } from "@opencode/core/app"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Environment } from "@opencode/core/environment/index"
import { Location } from "@opencode/core/location"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Project } from "@opencode/core/project"
import { AbsolutePath } from "@opencode/core/schema"
import { SessionModelRequest } from "@opencode/core/session/model-request"
import { SessionModelTransport } from "@opencode/core/session/model-transport"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Hash } from "@opencode/util/hash"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Context, DateTime, Effect, Stream } from "effect"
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

const makeSession = (directory: AbsolutePath, projectID: Project.ID) =>
  Session.Info.make({
    id: Session.ID.make("ses_project_fallback"),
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

  it.live("resolves across turns for a session started outside Git, carries forward, and switches repos", () =>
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
            '[remote "origin"]\n\turl = https://github.com/example/repo-a.git\n',
          ),
          fs.appendFile(
            path.join(repoB, ".git", "config"),
            '[remote "origin"]\n\turl = https://github.com/example/repo-b.git\n',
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
      const session = makeSession(homeAbs, sessionProjectID)
      const loc = location(Location.Ref.make({ directory: homeAbs }))

      const requests = yield* SessionModelRequest.Service.pipe(
        Effect.provide(SessionModelRequest.layer),
        Effect.provideService(Location.Service, Location.Service.of(loc)),
        Effect.provideService(SessionModelTransport.Service, transport),
      )

      // Turn 1 step 1 (no attachments): keeps session.projectID
      const turn1Step1 = [Message.user("hello")]
      expect(yield* projectHeader(requests, session, turn1Step1)).toBe(sessionProjectID)

      // Turn 1 step 1 (with local file attachment): resolves immediately
      const turn1Attached = [
        Message.make({
          role: "user",
          content: [
            { type: "text", text: "check this file" },
            { type: "text", text: `\n\nAttached file: ${fileA}\n\nexport const a = 1` },
          ],
        }),
      ]
      expect(yield* projectHeader(requests, session, turn1Attached)).toBe(resolvedA.id)

      // Turn 1 step 1 (with file:// URI attachment): resolves immediately
      const turn1UriAttached = [
        Message.make({
          role: "user",
          content: [{ type: "text", text: `\n\nAttached directory: ${pathToFileURL(repoA).href}\n\nsrc/` }],
        }),
      ]
      expect(yield* projectHeader(requests, session, turn1UriAttached)).toBe(resolvedA.id)

      // Turn 1 step 2 (after read/edit in repoA): resolves to repoA
      const turn1Step2 = [Message.user("inspect repo a"), ...toolStep("read", { path: fileA }, "c1")]
      expect(yield* projectHeader(requests, session, turn1Step2)).toBe(resolvedA.id)
      // session.projectID itself stays unchanged
      expect(session.projectID).toBe(sessionProjectID)

      // Turn 2 (chat-only follow-up): carries repoA forward
      const turn2 = [...turn1Step2, Message.assistant("Looks good."), Message.user("Can you summarize what you found?")]
      expect(yield* projectHeader(requests, session, turn2)).toBe(resolvedA.id)

      // Turn 3 (touches repoB): switches immediately to repoB
      const turn3 = [
        ...turn2,
        Message.assistant("Sure, summary..."),
        Message.user("Now edit repo B"),
        ...toolStep("edit", { path: fileB, oldString: "2", newString: "3" }, "c2"),
      ]
      expect(yield* projectHeader(requests, session, turn3)).toBe(resolvedB.id)

      // Reading a repository directory directly resolves that repository (not its parent)
      expect(
        yield* projectHeader(requests, session, [
          Message.user("list repo A"),
          ...toolStep("read", { path: repoA }, "c3"),
        ]),
      ).toBe(resolvedA.id)

      // Relative path from session location into a git repo resolves properly
      expect(
        yield* projectHeader(requests, session, [
          Message.user("edit relative path"),
          ...toolStep("edit", { path: path.relative(home, fileB), oldString: "2", newString: "3" }, "c4"),
        ]),
      ).toBe(resolvedB.id)
    }),
  )

  it.effect("prefers writes and explicit shell workdir over reads within the same turn", () =>
    Effect.gen(function* () {
      const root = AbsolutePath.make("/home/user")
      const sessionProjectID = Project.ID.make("proj_home")
      const refRepo = "/work/ref-repo"
      const editRepo = "/work/edit-repo"
      const writeRepo = "/work/write-repo"
      const patchRepo = "/work/patch-repo"
      const shellRepo = "/work/shell-repo"

      const spy = makeSpyProject((dir) => {
        if (dir.startsWith(refRepo)) return resolvedVcs(refRepo, "proj_ref")
        if (dir.startsWith(editRepo)) return resolvedVcs(editRepo, "proj_edit")
        if (dir.startsWith(writeRepo)) return resolvedVcs(writeRepo, "proj_write")
        if (dir.startsWith(patchRepo)) return resolvedVcs(patchRepo, "proj_patch")
        if (dir.startsWith(shellRepo)) return resolvedVcs(shellRepo, "proj_shell")
        return resolvedPlain(dir)
      })

      const loc = location(Location.Ref.make({ directory: root }))
      const requests = yield* SessionModelRequest.Service.pipe(
        Effect.provide(SessionModelRequest.layer),
        Effect.provideService(Location.Service, Location.Service.of(loc)),
        Effect.provideService(Project.Service, spy.service),
        Effect.provideService(SessionModelTransport.Service, transport),
      )
      const session = makeSession(root, sessionProjectID)

      // edit beats a newer read/grep/glob in the same turn
      expect(
        yield* projectHeader(requests, session, [
          Message.user("edit and cross-check reference"),
          ...toolStep("edit", { path: `${editRepo}/src/a.ts`, oldString: "x", newString: "y" }, "c1"),
          ...toolStep("read", { path: `${refRepo}/src/ref.ts` }, "c2"),
          ...toolStep("grep", { pattern: "foo", path: `${refRepo}/src` }, "c3"),
          ...toolStep("glob", { pattern: "*.ts", path: refRepo }, "c4"),
        ]),
      ).toBe(Project.ID.make("proj_edit"))

      // write beats read
      expect(
        yield* projectHeader(requests, session, [
          Message.user("write file"),
          ...toolStep("write", { path: `${writeRepo}/src/new.ts`, content: "hi" }, "c1"),
          ...toolStep("read", { path: `${refRepo}/src/ref.ts` }, "c2"),
        ]),
      ).toBe(Project.ID.make("proj_write"))

      // patch beats read
      const patchText = [
        "*** Begin Patch",
        `*** Update File: ${patchRepo}/src/app.ts`,
        "@@",
        "-a",
        "+b",
        "*** End Patch",
      ].join("\n")
      expect(
        yield* projectHeader(requests, session, [
          Message.user("apply patch"),
          ...toolStep("patch", { patchText }, "c1"),
          ...toolStep("read", { path: `${refRepo}/src/ref.ts` }, "c2"),
        ]),
      ).toBe(Project.ID.make("proj_patch"))

      // shell workdir beats read
      expect(
        yield* projectHeader(requests, session, [
          Message.user("run tests"),
          ...toolStep("shell", { command: "bun test", workdir: shellRepo }, "c1"),
          ...toolStep("read", { path: `${refRepo}/src/ref.ts` }, "c2"),
        ]),
      ).toBe(Project.ID.make("proj_shell"))

      // shell without workdir (arbitrary `cd ...` command) is NOT parsed
      expect(
        yield* projectHeader(requests, session, [
          Message.user("run cd command"),
          ...toolStep("shell", { command: `cd ${shellRepo} && git status` }, "c1"),
        ]),
      ).toBe(sessionProjectID)

      // Every Project.resolve call uses persist: false
      expect(spy.calls.length).toBeGreaterThan(0)
      for (const call of spy.calls) {
        expect(call.options?.persist).toBe(false)
      }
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

      const header = yield* projectHeader(requests, makeSession(root, sessionProjectID), messages)
      expect(header).toBe(sessionProjectID)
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
      const session = makeSession(homeAbs, sessionProjectID)
      const loc = location(Location.Ref.make({ directory: homeAbs }))

      const requests = yield* SessionModelRequest.Service.pipe(
        Effect.provide(SessionModelRequest.layer),
        Effect.provideService(Location.Service, Location.Service.of(loc)),
        Effect.provideService(SessionModelTransport.Service, transport),
      )

      expect(
        yield* projectHeader(requests, session, [
          Message.user("edit plain dir"),
          ...toolStep("edit", { path: plainFile, oldString: "hello", newString: "world" }),
        ]),
      ).toBe(sessionProjectID)

      expect(
        yield* projectHeader(requests, session, [
          Message.user("edit empty git dir"),
          ...toolStep("edit", { path: emptyGitFile, oldString: "hello", newString: "world" }),
        ]),
      ).toBe(sessionProjectID)
    }),
  )

  it.effect("caches directory lookups across repeat steps and files in the same directory", () =>
    Effect.gen(function* () {
      const root = AbsolutePath.make("/home/user")
      const sessionProjectID = Project.ID.make("proj_home")
      const repoDir = "/work/cached-repo"
      const spy = makeSpyProject((dir) =>
        dir.startsWith(repoDir) ? resolvedVcs(repoDir, "proj_cached") : resolvedPlain(dir),
      )
      const loc = location(Location.Ref.make({ directory: root }))
      const requests = yield* SessionModelRequest.Service.pipe(
        Effect.provide(SessionModelRequest.layer),
        Effect.provideService(Location.Service, Location.Service.of(loc)),
        Effect.provideService(Project.Service, spy.service),
        Effect.provideService(SessionModelTransport.Service, transport),
      )
      const session = makeSession(root, sessionProjectID)

      const step2 = [
        Message.user("work in repo"),
        ...toolStep("edit", { path: `${repoDir}/src/a.ts`, oldString: "1", newString: "2" }, "c1"),
      ]
      const step3 = [
        ...step2,
        ...toolStep("edit", { path: `${repoDir}/src/b.ts`, oldString: "1", newString: "2" }, "c2"),
      ]
      const step4 = [...step3, ...toolStep("write", { path: `${repoDir}/src/c.ts`, content: "3" }, "c3")]

      expect(yield* projectHeader(requests, session, step2)).toBe(Project.ID.make("proj_cached"))
      expect(yield* projectHeader(requests, session, step3)).toBe(Project.ID.make("proj_cached"))
      expect(yield* projectHeader(requests, session, step4)).toBe(Project.ID.make("proj_cached"))

      // Same dirname (`/work/cached-repo/src`) resolved only once
      expect(spy.calls).toHaveLength(1)

      // Negative lookups (non-git dirs) are also cached
      const nonGitStep1 = [
        Message.user("edit scratch"),
        ...toolStep("edit", { path: "/tmp/non-git-dir/a.txt", oldString: "1", newString: "2" }, "c4"),
      ]
      const nonGitStep2 = [
        ...nonGitStep1,
        ...toolStep("edit", { path: "/tmp/non-git-dir/b.txt", oldString: "1", newString: "2" }, "c5"),
      ]
      expect(yield* projectHeader(requests, session, nonGitStep1)).toBe(sessionProjectID)
      expect(yield* projectHeader(requests, session, nonGitStep2)).toBe(sessionProjectID)
      expect(spy.calls).toHaveLength(2)
    }),
  )

  it.effect("resolves Git repo via remote Environment spawner for remote workspaces", () =>
    Effect.gen(function* () {
      const workspaceID = Workspace.ID.make("wrk_remote_test")
      const root = AbsolutePath.make("/workspace")
      const sessionProjectID = Project.ID.make(Hash.fast(`directory:${root}`))
      const spawned: Array<{ readonly command: string; readonly args: ReadonlyArray<string> }> = []

      const makeHandle = (stdout: string, exitCode: number) =>
        ({
          stdout: Stream.make(new TextEncoder().encode(stdout)),
          stderr: Stream.empty,
          exitCode: Effect.succeed(exitCode),
          kill: () => Effect.void,
        }) as unknown as ChildProcessSpawner.ChildProcessHandle

      const spawner = {
        spawn: (cmd: unknown) =>
          Effect.sync(() => {
            const standard = cmd as { readonly command: string; readonly args: ReadonlyArray<string> }
            spawned.push({ command: standard.command, args: standard.args })
            if (standard.args.includes("get-url")) {
              return makeHandle("https://github.com/anomalyco/example.git\n", 0)
            }
            return makeHandle("", 128)
          }),
      } as unknown as ChildProcessSpawner.ChildProcessSpawner["Service"]

      const remoteEnv = Environment.workspace(workspaceID, { spawner })
      const loc = location(Location.Ref.make({ directory: root, workspaceID }))

      const requests = yield* SessionModelRequest.Service.pipe(
        Effect.provide(SessionModelRequest.layer),
        Effect.provideService(Location.Service, Location.Service.of(loc)),
        Effect.provideService(Environment.Service, Environment.Service.of(remoteEnv)),
        Effect.provideService(SessionModelTransport.Service, transport),
      )

      const expected = Project.ID.make(Hash.fast("git-remote:github.com/anomalyco/example"))
      const header = yield* projectHeader(requests, makeSession(root, sessionProjectID), [
        Message.user("edit remote repo"),
        ...toolStep("edit", { path: "/workspace/example/src/app.ts", oldString: "a", newString: "b" }),
      ])

      expect(header).toBe(expected)
      expect(spawned).toHaveLength(1)

      // Repeat step hits cache (no second remote git spawn)
      const header2 = yield* projectHeader(requests, makeSession(root, sessionProjectID), [
        Message.user("edit remote repo"),
        ...toolStep("edit", { path: "/workspace/example/src/other.ts", oldString: "a", newString: "b" }),
      ])
      expect(header2).toBe(expected)
      expect(spawned).toHaveLength(1)
    }),
  )

  it.effect("falls back to root commit or session.projectID on remote workspaces without an origin remote", () =>
    Effect.gen(function* () {
      const workspaceID = Workspace.ID.make("wrk_remote_root")
      const root = AbsolutePath.make("/workspace")
      const sessionProjectID = Project.ID.make(Hash.fast(`directory:${root}`))
      const commitSha = "1234567890abcdef1234567890abcdef12345678"

      const makeHandle = (stdout: string, exitCode: number) =>
        ({
          stdout: Stream.make(new TextEncoder().encode(stdout)),
          stderr: Stream.empty,
          exitCode: Effect.succeed(exitCode),
          kill: () => Effect.void,
        }) as unknown as ChildProcessSpawner.ChildProcessHandle

      const spawner = {
        spawn: (cmd: unknown) =>
          Effect.sync(() => {
            const standard = cmd as { readonly args: ReadonlyArray<string> }
            const dir = standard.args[1] ?? ""
            if (dir.startsWith("/workspace/local-only")) {
              if (standard.args.includes("get-url")) return makeHandle("", 2)
              if (standard.args.includes("rev-list")) return makeHandle(`${commitSha}\n`, 0)
            }
            return makeHandle("", 128)
          }),
      } as unknown as ChildProcessSpawner.ChildProcessSpawner["Service"]

      const remoteEnv = Environment.workspace(workspaceID, { spawner })
      const loc = location(Location.Ref.make({ directory: root, workspaceID }))

      const requests = yield* SessionModelRequest.Service.pipe(
        Effect.provide(SessionModelRequest.layer),
        Effect.provideService(Location.Service, Location.Service.of(loc)),
        Effect.provideService(Environment.Service, Environment.Service.of(remoteEnv)),
        Effect.provideService(SessionModelTransport.Service, transport),
      )

      const session = makeSession(root, sessionProjectID)
      expect(
        yield* projectHeader(requests, session, [
          Message.user("edit local-only remote repo"),
          ...toolStep("edit", { path: "/workspace/local-only/index.ts", oldString: "a", newString: "b" }),
        ]),
      ).toBe(Project.ID.make(commitSha))

      expect(
        yield* projectHeader(requests, session, [
          Message.user("edit non-git remote dir"),
          ...toolStep("edit", { path: "/workspace/plain/index.ts", oldString: "a", newString: "b" }),
        ]),
      ).toBe(sessionProjectID)
    }),
  )

  it.effect("normalizes mixed-case and userless SCP remote URLs to lowercase hash on remote workspaces", () =>
    Effect.gen(function* () {
      const workspaceID = Workspace.ID.make("wrk_remote_url_norm")
      const root = AbsolutePath.make("/workspace")
      const sessionProjectID = Project.ID.make(Hash.fast(`directory:${root}`))

      const makeHandle = (stdout: string, exitCode: number) =>
        ({
          stdout: Stream.make(new TextEncoder().encode(stdout)),
          stderr: Stream.empty,
          exitCode: Effect.succeed(exitCode),
          kill: () => Effect.void,
        }) as unknown as ChildProcessSpawner.ChildProcessHandle

      const spawner = {
        spawn: (cmd: unknown) =>
          Effect.sync(() => {
            const standard = cmd as { readonly args: ReadonlyArray<string> }
            const dir = standard.args[1] ?? ""
            if (standard.args.includes("get-url")) {
              if (dir.startsWith("/workspace/mixed")) return makeHandle("https://github.com/Owner/Repo.git\n", 0)
              if (dir.startsWith("/workspace/scp")) return makeHandle("github.com:Owner/Repo.git\n", 0)
              if (dir.startsWith("/workspace/win")) return makeHandle("C:/Users/me/repo\n", 0)
            }
            return makeHandle("", 128)
          }),
      } as unknown as ChildProcessSpawner.ChildProcessSpawner["Service"]

      const remoteEnv = Environment.workspace(workspaceID, { spawner })
      const loc = {
        ...location(Location.Ref.make({ directory: root, workspaceID })),
        project: { id: sessionProjectID, directory: root, canonical: root },
      }

      const requests = yield* SessionModelRequest.Service.pipe(
        Effect.provide(SessionModelRequest.layer),
        Effect.provideService(Location.Service, Location.Service.of(loc)),
        Effect.provideService(Environment.Service, Environment.Service.of(remoteEnv)),
        Effect.provideService(SessionModelTransport.Service, transport),
      )

      const expected = Project.ID.make(Hash.fast("git-remote:github.com/owner/repo"))
      const session = makeSession(root, sessionProjectID)

      expect(
        yield* projectHeader(requests, session, [
          Message.user("edit mixed-case remote"),
          ...toolStep("edit", { path: "/workspace/mixed/src/a.ts", oldString: "a", newString: "b" }),
        ]),
      ).toBe(expected)

      expect(
        yield* projectHeader(requests, session, [
          Message.user("edit userless SCP remote"),
          ...toolStep("edit", { path: "/workspace/scp/src/a.ts", oldString: "a", newString: "b" }),
        ]),
      ).toBe(expected)

      expect(
        yield* projectHeader(requests, session, [
          Message.user("edit windows-drive remote"),
          ...toolStep("edit", { path: "/workspace/win/src/a.ts", oldString: "a", newString: "b" }),
        ]),
      ).toBe(sessionProjectID)
    }),
  )

  it.effect("stays a no-op on remote workspaces whose location.project.id is already a Git ID", () =>
    Effect.gen(function* () {
      const workspaceID = Workspace.ID.make("wrk_remote_resolved")
      const root = AbsolutePath.make("/workspace/main-repo")
      const sessionProjectID = Project.ID.make(Hash.fast("git-remote:github.com/owner/main-repo"))
      let spawns = 0

      const spawner = {
        spawn: () =>
          Effect.sync(() => {
            spawns++
            return {
              stdout: Stream.make(new TextEncoder().encode("https://github.com/owner/other-repo.git\n")),
              stderr: Stream.empty,
              exitCode: Effect.succeed(0),
              kill: () => Effect.void,
            } as unknown as ChildProcessSpawner.ChildProcessHandle
          }),
      } as unknown as ChildProcessSpawner.ChildProcessSpawner["Service"]

      const remoteEnv = Environment.workspace(workspaceID, { spawner })
      const loc = {
        ...location(Location.Ref.make({ directory: root, workspaceID })),
        project: { id: sessionProjectID, directory: root, canonical: root },
        vcs: undefined,
      }

      const requests = yield* SessionModelRequest.Service.pipe(
        Effect.provide(SessionModelRequest.layer),
        Effect.provideService(Location.Service, Location.Service.of(loc)),
        Effect.provideService(Environment.Service, Environment.Service.of(remoteEnv)),
        Effect.provideService(SessionModelTransport.Service, transport),
      )

      const header = yield* projectHeader(requests, makeSession(root, sessionProjectID), [
        Message.user("read reference repo"),
        ...toolStep("read", { path: "/workspace/ref-repo/src/index.ts" }),
      ])

      expect(header).toBe(sessionProjectID)
      expect(spawns).toBe(0)
    }),
  )
})
