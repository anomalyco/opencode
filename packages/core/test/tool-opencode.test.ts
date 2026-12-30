import { $ } from "bun"
import { expect } from "bun:test"
import fs from "fs/promises"
import path from "path"
import { Database } from "@opencode/core/database/database"
import { Environment } from "@opencode/core/environment/index"
import { Location } from "@opencode/core/location"
import { Permission } from "@opencode/core/permission"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginHost } from "@opencode/core/plugin/host"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { Tool } from "@opencode/core/tool"
import { OpenCodeTools } from "@opencode/core/tool/plugin/opencode"
import { WorktreeTable } from "@opencode/core/worktree/sql"
import { WorktreeStrategies } from "@opencode/core/worktree/strategies"
import { Workspace } from "@opencode/core/workspace"
import { Model } from "@opencode/schema/model"
import { Effect, Layer } from "effect"
import { initRepo } from "./fixture/git"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { permissionLayer } from "./lib/permission"
import { codeModeListings, executeTool, toolIdentity } from "./lib/tool"
import { makePluginTestLayer, PluginTestLayer } from "./plugin/fixture"

const it = testEffect(PluginTestLayer)

const alpha = { id: "test/alpha", name: "Alpha", released: 300, variants: ["fast"], cost: [], status: "beta" }
const beta = { id: "other/beta", name: "Beta", released: 200, variants: [], cost: [], status: "active" }
const gamma = { id: "other/gamma", name: "Gamma Flash", released: 100, variants: [], cost: [], status: "active" }
const gammaFree = { ...gamma, id: "other/gamma-free", name: "Gamma Flash Free" }
const gammaOld = {
  id: "other/gamma-old",
  name: "Gamma Flash Old",
  released: 50,
  variants: [],
  cost: [],
  status: "active",
}

it.effect("groups available models by provider with paging", () =>
  Effect.gen(function* () {
    const catalog = yield* Provider.Service
    const plugins = yield* Plugin.Service
    const sessions = yield* Session.Service
    const location = yield* Location.Service
    const pluginHost = yield* PluginHost.make(plugins, "test")
    yield* catalog.transform((editor) => {
      editor.update(Provider.ID.make("other"), (provider) => {
        provider.name = "Other Provider"
      })
      editor.models.update(Provider.ID.make("test"), Model.ID.make("alpha"), (model) => {
        model.name = "Alpha"
        model.time.released = 300
        model.variants = [{ id: Model.VariantID.make("fast") }]
        model.status = "beta"
      })
      editor.models.update(Provider.ID.make("other"), Model.ID.make("beta"), (model) => {
        model.name = "Beta"
        model.time.released = 200
      })
      editor.models.update(Provider.ID.make("other"), Model.ID.make("gamma"), (model) => {
        model.name = "Gamma Flash"
        model.time.released = 100
        model.family = Model.Family.make("gamma")
      })
      // Same family and release day as gamma, like a free and a paid offering of one model.
      editor.models.update(Provider.ID.make("other"), Model.ID.make("gamma-free"), (model) => {
        model.name = "Gamma Flash Free"
        model.time.released = 100
        model.family = Model.Family.make("gamma")
      })
      editor.models.update(Provider.ID.make("other"), Model.ID.make("gamma-old"), (model) => {
        model.name = "Gamma Flash Old"
        model.time.released = 50
        model.family = Model.Family.make("gamma")
      })
      editor.models.update(Provider.ID.make("other"), Model.ID.make("disabled"), (model) => {
        model.time.released = 400
        model.enabled = false
      })
    })
    yield* OpenCodeTools.Plugin.effect(pluginHost)
    // The caller runs on `test`, which sorts first despite `other` coming earlier alphabetically.
    const session = yield* sessions.create({
      location: Location.Ref.make({ directory: location.directory }),
      model: Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("alpha") }),
    })
    const registry = yield* Tool.Service
    const run = (input: Record<string, unknown>) =>
      executeTool(registry, {
        sessionID: session.id,
        ...toolIdentity,
        call: {
          type: "tool-call",
          id: `call-${JSON.stringify(input)}`,
          name: "execute",
          input: { code: `return await tools.opencode.models(${JSON.stringify(input)})` },
        },
      }).pipe(Effect.map((result) => JSON.parse(result.content?.[0]?.type === "text" ? result.content[0].text : "")))

    // Grouped by provider, newest first within each, disabled models excluded.
    expect(yield* run({})).toEqual({
      providers: [
        { id: "test", name: "test", models: [alpha] },
        { id: "other", name: "Other Provider", models: [beta, gamma, gammaFree] },
      ],
      total: 4,
      next: null,
    })

    // Paging slices the ordered list, so a page can end inside a provider group.
    expect(yield* run({ limit: 2 })).toEqual({
      providers: [
        { id: "test", name: "test", models: [alpha] },
        { id: "other", name: "Other Provider", models: [beta] },
      ],
      total: 4,
      next: 2,
    })
    expect(yield* run({ limit: 2, offset: 2 })).toEqual({
      providers: [{ id: "other", name: "Other Provider", models: [gamma, gammaFree] }],
      total: 4,
      next: null,
    })

    expect(yield* run({ provider: "other provider" })).toMatchObject({ total: 3, providers: [{ id: "other" }] })
    expect(yield* run({ provider: "test" })).toEqual({
      providers: [{ id: "test", name: "test", models: [alpha] }],
      total: 1,
      next: null,
    })

    // Every word of the query must appear somewhere in the reference or display name, ignoring case.
    expect(yield* run({ query: "GAMMA" })).toEqual({
      providers: [{ id: "other", name: "Other Provider", models: [gamma, gammaFree, gammaOld] }],
      total: 3,
      next: null,
    })
    expect(yield* run({ query: "test/" })).toMatchObject({ total: 1, providers: [{ id: "test" }] })
    expect(yield* run({ query: "other flash" })).toMatchObject({
      total: 3,
      providers: [{ models: [gamma, gammaFree, gammaOld] }],
    })
    expect(yield* run({ query: "gamma beta" })).toEqual({ providers: [], total: 0, next: null })

    // Browsing hides older versions of a family unless `all` is set; same-day siblings stay. Searches list every match.
    expect(yield* run({ all: true })).toMatchObject({
      total: 5,
      providers: [{ id: "test" }, { id: "other", models: [beta, gamma, gammaFree, gammaOld] }],
    })
    expect(yield* run({ query: "old" })).toMatchObject({ total: 1, providers: [{ models: [gammaOld] }] })
    expect(yield* run({ provider: "other", query: "alpha" })).toEqual({ providers: [], total: 0, next: null })
  }),
)

const approvals = { assertions: [] as Permission.AssertInput[], rejectEdit: false }
const worktreeIt = testEffect(
  makePluginTestLayer(
    permissionLayer({
      assert: (input) =>
        Effect.sync(() => approvals.assertions.push(input)).pipe(
          Effect.andThen(
            approvals.rejectEdit && input.action === "edit"
              ? Effect.fail(new Permission.CorrectedError({ feedback: "Keep this worktree" }))
              : Effect.void,
          ),
        ),
    }),
  ),
)

worktreeIt.live("creates worktrees from the session repository when ProjectTable.worktree points to another clone", () =>
  Effect.gen(function* () {
    approvals.rejectEdit = false
    approvals.assertions.length = 0
    const plugins = yield* Plugin.Service
    const sessions = yield* Session.Service
    const location = yield* Location.Service
    const strategies = yield* WorktreeStrategies.Service
    const database = yield* Database.Service
    const canonical = yield* tmpdirScoped()
    const canonicalDir = AbsolutePath.make(canonical.path)
    const parent = yield* tmpdirScoped()

    yield* Effect.promise(() => initRepo(canonical.path))
    yield* Effect.promise(async () => {
      await $`git clone ${canonical.path} .`.cwd(location.directory).quiet()
      await Bun.write(path.join(location.directory, "session-only.txt"), "from session clone\n")
      await $`git add session-only.txt`.cwd(location.directory).quiet()
      await $`git -c user.name=Test -c user.email=test@example.com commit -m "session marker"`
        .cwd(location.directory)
        .quiet()
    })

    yield* database.db
      .insert(ProjectTable)
      .values({
        id: location.project.id,
        worktree: canonicalDir,
        sandboxes: [],
        time_created: 1,
        time_updated: 1,
      })
      .onConflictDoUpdate({ target: ProjectTable.id, set: { worktree: canonicalDir } })
      .run()
      .pipe(Effect.orDie)
    yield* database.db
      .insert(WorktreeTable)
      .values([
        { project_id: location.project.id, directory: canonicalDir },
        { project_id: location.project.id, directory: location.directory },
      ])
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)

    yield* strategies.transform((editor) => editor.configure({ directory: AbsolutePath.make(parent.path) }))
    yield* OpenCodeTools.Plugin.effect(yield* PluginHost.make(plugins, "test"))
    const session = yield* sessions.create({ location: Location.Ref.make({ directory: location.directory }) })
    const registry = yield* Tool.Service
    const result = yield* executeTool(registry, {
      sessionID: session.id,
      ...toolIdentity,
      call: {
        type: "tool-call",
        id: "call-worktree-create-session",
        name: "execute",
        input: { code: `return await tools.opencode.worktree_create({ name: "session-wt" })` },
      },
    })
    const directory = path.join(parent.path, "session-wt")
    expect(JSON.parse(result.content?.[0]?.type === "text" ? result.content[0].text : "")).toEqual({ directory })
    expect(yield* Effect.promise(() => Bun.file(path.join(directory, "session-only.txt")).exists())).toBe(true)

    const sessionList = yield* Effect.promise(() => $`git worktree list --porcelain`.cwd(location.directory).text())
    const canonicalList = yield* Effect.promise(() => $`git worktree list --porcelain`.cwd(canonical.path).text())
    expect(sessionList).toContain(directory)
    expect(canonicalList).not.toContain(directory)
  }),
)

worktreeIt.live("creates, lists, and removes worktrees for the plugin's project", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const sessions = yield* Session.Service
    const location = yield* Location.Service
    const strategies = yield* WorktreeStrategies.Service
    const database = yield* Database.Service
    const parent = yield* tmpdirScoped()
    yield* Effect.promise(() => initRepo(location.directory))
    yield* database.db
      .insert(ProjectTable)
      .values({
        id: location.project.id,
        worktree: location.directory,
        sandboxes: [],
        time_created: 1,
        time_updated: 1,
      })
      .onConflictDoUpdate({ target: ProjectTable.id, set: { worktree: location.directory } })
      .run()
      .pipe(Effect.orDie)
    yield* database.db
      .insert(WorktreeTable)
      .values({ project_id: location.project.id, directory: location.directory })
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)
    yield* strategies.transform((editor) => editor.configure({ directory: AbsolutePath.make(parent.path) }))
    yield* OpenCodeTools.Plugin.effect(yield* PluginHost.make(plugins, "test"))
    const session = yield* sessions.create({ location: Location.Ref.make({ directory: location.directory }) })
    const registry = yield* Tool.Service
    const program = (code: string) =>
      executeTool(registry, {
        sessionID: session.id,
        ...toolIdentity,
        call: { type: "tool-call", id: `call-${code}`, name: "execute", input: { code } },
      })
    const call = (name: string, input: Record<string, unknown>) =>
      program(`return await tools.opencode.${name}(${JSON.stringify(input)})`)
    const run = (name: string, input: Record<string, unknown>) =>
      call(name, input).pipe(
        Effect.map((result) => JSON.parse(result.content?.[0]?.type === "text" ? result.content[0].text : "")),
      )
    const directory = path.join(parent.path, "task")

    expect(yield* run("worktree_create", { name: " task " })).toEqual({ directory })
    expect(yield* Effect.promise(() => fs.stat(directory).then((stat) => stat.isDirectory()))).toBe(true)
    expect((yield* run("worktree_list", {})).worktrees).toContainEqual({ directory, strategy: "git" })

    // The project checkout is not a removable worktree.
    expect(yield* call("worktree_remove", { directory: location.directory })).toMatchObject({
      content: [
        {
          type: "text",
          text: `Error: Unable to remove ${location.directory}: it is not a worktree of this project. Use worktree_list to see the project's worktrees.\n    at <program>:1:14`,
        },
      ],
      metadata: { error: true },
    })
    expect(yield* Effect.promise(() => fs.stat(location.directory).then((stat) => stat.isDirectory()))).toBe(true)

    // A dirty worktree is kept, and the failure leaves the choice to force removal to the model.
    yield* Effect.promise(() => fs.writeFile(path.join(directory, "draft.txt"), "draft"))
    expect(yield* call("worktree_remove", { directory })).toMatchObject({
      content: [
        {
          type: "text",
          text: `Error: Unable to remove worktree ${directory}: it has modified or untracked files.\n    at <program>:1:14`,
        },
      ],
    })
    expect(yield* Effect.promise(() => Bun.file(path.join(directory, "draft.txt")).exists())).toBe(true)
    yield* Effect.promise(() => fs.rm(path.join(directory, "draft.txt")))

    // Removal requires the same approval as editing files in the worktree. Rejection feedback reaches the
    // program and the execute result, as it would reach the model from a direct call.
    approvals.assertions.length = 0
    approvals.rejectEdit = true
    expect(yield* call("worktree_remove", { directory })).toMatchObject({
      content: [{ type: "text", text: "Error: Keep this worktree\n    at <program>:1:14" }],
      metadata: { error: true },
    })
    expect(
      yield* program(
        `try { await tools.opencode.worktree_remove(${JSON.stringify({ directory })}) } catch (error) { return error.message }`,
      ),
    ).toMatchObject({ content: [{ type: "text", text: "Keep this worktree" }] })
    expect(yield* Effect.promise(() => Bun.file(path.join(directory, ".git")).exists())).toBe(true)
    approvals.rejectEdit = false

    // Relative paths resolve from the session's directory for both approval and removal.
    expect(yield* run("worktree_remove", { directory: path.relative(location.directory, directory) })).toEqual({
      directory,
      removed: true,
    })
    expect(yield* Effect.promise(() => Bun.file(path.join(directory, ".git")).exists())).toBe(false)
    // Permission resources always use forward slashes, including on Windows.
    const resource = directory.replaceAll("\\", "/")
    expect(approvals.assertions).toMatchObject([
      { action: "edit", resources: [resource], save: ["*"], sessionID: session.id },
      { action: "edit", resources: [resource], save: ["*"], sessionID: session.id },
      { action: "edit", resources: [resource], save: ["*"], sessionID: session.id },
    ])
    expect((yield* run("worktree_list", {})).worktrees).not.toContainEqual({ directory, strategy: "git" })

    // External git worktree changes are reconciled on list in both directions.
    const external = path.join(parent.path, "external")
    yield* Effect.promise(() => $`git worktree add --detach ${external} HEAD`.cwd(location.directory).quiet())
    expect((yield* run("worktree_list", {})).worktrees).toContainEqual({ directory: external, strategy: "git" })
    yield* Effect.promise(() => $`git worktree remove ${external}`.cwd(location.directory).quiet())
    yield* Effect.promise(() => $`git worktree prune`.cwd(location.directory).quiet())
    expect((yield* run("worktree_list", {})).worktrees).toEqual([{ directory: location.directory }])
  }),
)

it.effect("adapts the worktree session_move hint to execute, direct tools, or neither", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const hooks = yield* PluginHooks.Service
    yield* OpenCodeTools.Plugin.effect(yield* PluginHost.make(plugins, "test"))
    const model = Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("alpha") })
    const trigger = (tools: Record<string, { description: string; input: Record<string, never> }>) =>
      hooks
        .trigger("session", "context", {
          sessionID: Session.ID.make("ses_opencode_hint"),
          agent: toolIdentity.agent,
          model,
          system: [],
          messages: [],
          tools,
          options: {},
        })
        .pipe(Effect.map((event) => event.system.map((part) => part.text)))

    expect(yield* trigger({ execute: { description: "execute", input: {} } })).toEqual([
      "When you create a worktree outside the current working directory and intend to use it as your primary working directory, consider using `execute` to call `tools.opencode.session.move` and make the worktree the session's working directory.",
    ])
    expect(yield* trigger({ opencode_session_move: { description: "move", input: {} } })).toEqual([
      "When you create a worktree outside the current working directory and intend to use it as your primary working directory, consider calling `opencode_session_move` to make the worktree the session's working directory.",
    ])
    expect(yield* trigger({ read: { description: "read", input: {} } })).toEqual([])
  }),
)

const confinedID = Workspace.ID.make("wrk_opencode_tools")
const confinedDirectory = AbsolutePath.make("/workspace")
const confined = testEffect(
  makePluginTestLayer(undefined, undefined, [
    Location.node.replace(
      Layer.succeed(
        Location.Service,
        Location.Service.of({
          directory: confinedDirectory,
          workspaceID: confinedID,
          project: {
            id: Project.ID.global,
            directory: confinedDirectory,
            canonical: confinedDirectory,
          },
        }),
      ),
    ),
    Environment.node.replace(
      Layer.succeed(Environment.Service, Environment.workspace(confinedID, Environment.makeMemoryDriver())),
    ),
  ]),
)

confined.effect("withholds session moves and worktrees from a confined workspace environment", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const hooks = yield* PluginHooks.Service
    const model = Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("alpha") })
    yield* OpenCodeTools.Plugin.effect(yield* PluginHost.make(plugins, "test"))

    const snapshot = yield* (yield* Tool.Service).snapshot()
    const paths = snapshot.codeModeCatalog ? codeModeListings(snapshot.codeModeCatalog).map((entry) => entry.path) : []
    expect(paths).toContain("opencode.session.rename")
    expect(paths).toContain("opencode.models")
    expect(paths).not.toContain("opencode.session.move")
    expect(paths).not.toContain("opencode.worktree_create")
    expect(paths).not.toContain("opencode.worktree_list")
    expect(paths).not.toContain("opencode.worktree_remove")

    // The worktree hint names tools this environment does not register.
    const event = yield* hooks.trigger("session", "context", {
      sessionID: Session.ID.make("ses_opencode_confined"),
      agent: toolIdentity.agent,
      model,
      system: [],
      messages: [],
      tools: { execute: { description: "execute", input: {} } },
      options: {},
    })
    expect(event.system).toEqual([])
  }),
)

it.effect("refuses to move a session that belongs to a workspace environment", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const sessions = yield* Session.Service
    const location = yield* Location.Service
    yield* OpenCodeTools.Plugin.effect(yield* PluginHost.make(plugins, "test"))
    const caller = yield* sessions.create({ location: Location.Ref.make({ directory: location.directory }) })
    const sandboxed = yield* sessions.create({
      location: Location.Ref.make({ directory: confinedDirectory, workspaceID: confinedID }),
    })
    const registry = yield* Tool.Service

    // A local caller may still name a workspace session, and moving it would strip its confinement.
    expect(
      yield* executeTool(registry, {
        sessionID: caller.id,
        ...toolIdentity,
        call: {
          type: "tool-call",
          id: "call-move-workspace-session",
          name: "execute",
          input: {
            code: `return await tools.opencode.session.move({ sessionID: ${JSON.stringify(sandboxed.id)}, directory: ${JSON.stringify(location.directory)} })`,
          },
        },
      }),
    ).toMatchObject({
      content: [
        {
          type: "text",
          text: `Error: Unable to move session ${sandboxed.id}: a session in a workspace environment cannot change directories.\n    at <program>:1:14`,
        },
      ],
      metadata: { error: true },
    })
    expect((yield* sessions.get(sandboxed.id)).location.workspaceID).toBe(confinedID)
  }),
)
