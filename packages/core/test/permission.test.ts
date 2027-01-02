import { describe, expect, spyOn, test } from "bun:test"
import { gen, property } from "@anomaly/tear/pbt"
import { Cause, Deferred, Effect, Fiber, Layer, Schema, type Scope } from "effect"
import { Agent } from "@opencode/core/agent"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { Document, Info } from "@opencode/schema/config"
import { ConfigPolicy } from "@opencode/schema/config/policy"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import path from "node:path"
import { Bus } from "@opencode/core/bus"
import { Environment } from "@opencode/core/environment/index"
import { FileAccess } from "@opencode/core/file-access"
import { FileWrite } from "@opencode/core/file-write"
import { Flag } from "@opencode/core/flag"
import { Location } from "@opencode/core/location"
import { Devices } from "@opencode/core/device"
import { Machines } from "@opencode/core/machine/machines"
import { Workspace } from "@opencode/core/workspace"
import { Permission } from "@opencode/core/permission"
import { PermissionTable } from "@opencode/core/permission/sql"
import { PermissionSaved } from "@opencode/core/permission/saved"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionSide } from "@opencode/core/session/side"
import { SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { ShellParse } from "@opencode/core/shell/parse"
import { Tool } from "@opencode/core/tool"
import { Wildcard } from "@opencode/core/util/wildcard"
import { eq } from "drizzle-orm"
import { location } from "./fixture/location"
import { enrollWorker, makeWorker } from "./fixture/machine-worker"
import { organizationPolicy } from "./fixture/policy"
import { toolIdentity } from "./lib/tool"
import { testEffect } from "./lib/effect"

const current = Layer.succeed(
  Location.Service,
  Location.Service.of(location({ directory: AbsolutePath.make("/project") })),
)
const configTest = Config.testLayer()
const it = testEffect(
  Layer.merge(
    AppNodeBuilder.build(
      LayerNode.group([
        Database.node,
        Bus.node,
        SessionStore.node,
        PermissionSaved.node,
        Agent.node,
        PluginHooks.node,
        Permission.node,
      ]),
      [Location.node.replace(current), Config.node.replace(configTest)],
    ),
    configTest,
  ),
)

const decodeConfig = Schema.decodeUnknownSync(Info)
const setPolicies = (...policies: ConfigPolicy.Info[]) =>
  Effect.gen(function* () {
    const config = yield* Config.Test
    yield* config.setEntries(
      policies.length ? [new Document({ type: "document", info: decodeConfig({ policies }) })] : [],
    )
  })

function setup(rules: Permission.Ruleset = [], sessionID = Session.ID.make("ses_test")) {
  return Effect.gen(function* () {
    const { db } = yield* Database.Service
    yield* db
      .insert(ProjectTable)
      .values({ id: Project.ID.global, worktree: AbsolutePath.make("/project"), sandboxes: [] })
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)
    yield* db
      .insert(SessionTable)
      .values({
        id: sessionID,
        project_id: Project.ID.global,
        slug: "test",
        directory: "/project",
        title: "test",
        version: "test",
        agent: Agent.ID.make("test"),
      })
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)
    yield* setRules(rules)
    yield* setPolicies()
  })
}

function setRules(rules: Permission.Ruleset) {
  return Effect.gen(function* () {
    const agents = yield* Agent.Service
    yield* agents.transform((editor) =>
      editor.update(Agent.ID.make("test"), (agent) => {
        agent.permissions = [...rules]
      }),
    )
  })
}

function assertion(input: Partial<Permission.AssertInput> = {}) {
  return {
    id: Permission.ID.create("per_test"),
    sessionID: Session.ID.make("ses_test"),
    action: "read",
    resources: ["src/index.ts"],
    ...input,
  } satisfies Permission.AssertInput
}

function waitForRequest(input: Partial<Permission.AssertInput> = {}) {
  return Effect.gen(function* () {
    const value = assertion(input)
    const service = yield* Permission.Service
    const bus = yield* Bus.Service
    const asked = yield* Deferred.make<Permission.Request>()
    const unsubscribe = yield* bus.listen((event) => {
      if (event.type !== Permission.Event.Asked.type) return Effect.void
      const request = event.data as Permission.Request
      return request.id === value.id ? Deferred.succeed(asked, request).pipe(Effect.asVoid) : Effect.void
    })
    yield* Effect.addFinalizer(() => unsubscribe)
    const fiber = yield* service.assert(value).pipe(Effect.forkScoped)
    const request = yield* Deferred.await(asked)
    return { service, fiber, request }
  })
}

test("Permission.site saves a web URL's site as written, and only the URL itself when its site isn't plain", () => {
  expect(Permission.site("https://opencode.ai/docs/x?y#z")).toEqual(["https://opencode.ai", "https://opencode.ai/*"])
  expect(Permission.site("HTTPS://OpenCode.ai:8443")).toEqual([
    "HTTPS://OpenCode.ai:8443",
    "HTTPS://OpenCode.ai:8443/*",
  ])
  // URL parsers end the site at a backslash, so this goes to evil.com.
  expect(Permission.site("https://evil.com\\@opencode.ai/x")).toEqual(["https://evil.com", "https://evil.com/*"])
  for (const url of ["https://opencode.ai@evil.com/x", "https://opencode.ai\t.evil.com/", "ftp://opencode.ai/x"])
    expect(Permission.site(url)).toEqual([url])
  for (const url of ["https://*/x", "https://*.com/x", "https://opencode.ai@evil.com/x?y"])
    expect(Permission.site(url)).toEqual([])
})

test("grants artifact_publish only through an allow that names it", () => {
  const all = { action: "*", resource: "*", effect: "allow" } as const
  const named = { action: "artifact_publish", resource: "console:*", effect: "allow" } as const
  const publish = (...rules: Permission.Rule[]) =>
    Permission.evaluate("artifact_publish", "console:org_1:private", rules).effect
  expect(publish(all)).toBe("ask")
  expect(publish(all, named)).toBe("allow")
  expect(publish(named, { action: "*", resource: "*", effect: "deny" })).toBe("deny")
  expect(publish(named, { action: "artifact_*", resource: "*", effect: "ask" })).toBe("ask")
  expect(Permission.evaluate("read", "src/index.ts", [all]).effect).toBe("allow")
})

test("leaves artifact_publish out of the rules a blanket allow scopes", () => {
  const policy = Permission.Policy.fromRules([{ action: "*", resource: "console:*", effect: "allow" }])
  expect(Permission.Policy.scopedRules(policy, "artifact_publish")).toEqual([])
  expect(Permission.Policy.relevant(policy, "artifact_publish")).toEqual([])
  expect(Permission.Policy.scopedRules(policy, "read")).toHaveLength(1)
})

describe("Permission.isActionDenied", () => {
  const rule = (action: string, resource: string, effect: Permission.Rule["effect"]): Permission.Rule => ({
    action,
    resource,
    effect,
  })

  test("never reports an action as denied when evaluate leaves a resource reachable", () => {
    const cases = [
      { action: "skill", witness: "any", rulesets: [[]] },
      { action: "bash", witness: "abc", rulesets: [[rule("bash", "?", "deny")]] },
      {
        action: "skill",
        witness: "browser",
        rulesets: [[rule("skill", "*", "deny"), rule("skill", "browser", "ask")]],
      },
      {
        action: "bash",
        witness: "abcde",
        rulesets: [[rule("bash", "*", "deny"), rule("bash", "ab*", "allow"), rule("bash", "ab?", "deny")]],
      },
      {
        action: "skill",
        witness: "browser",
        rulesets: [[rule("skill", "*", "deny"), rule("skill", "browser", "deny")], [rule("skill", "browser", "allow")]],
      },
    ]

    for (const item of cases) {
      expect(Permission.evaluate(item.action, item.witness, ...item.rulesets).effect).not.toBe("deny")
      expect(Permission.isActionDenied(item.action, ...item.rulesets)).toBe(false)
    }
  })

  test("reports an action as denied when a blanket deny is only followed by narrow denies", () => {
    const cases = [
      {
        action: "skill",
        rules: [rule("skill", "*", "deny"), rule("browser", "*", "deny"), rule("skill", "browser", "deny")],
      },
      { action: "shell", rules: [rule("*", "*", "deny"), rule("shell", "git *", "deny")] },
      { action: "skill", rules: [rule("skill", "browser", "allow"), rule("skill", "*", "deny")] },
    ]

    for (const item of cases) {
      expect(Permission.isActionDenied(item.action, item.rules)).toBe(true)
    }
  })

  test("composes override and fallback with sound algebraic laws", () => {
    const base = Permission.Policy.fromRules([
      rule("read", "*", "ask"),
      rule("read", ".env", "deny"),
      rule("read", "README.md", "allow"),
    ])
    const withSaved = Permission.Policy.fallback(base, Permission.Policy.fromRules([rule("read", "*", "allow")]))

    // fallback settles ask, never overrides deny or allow
    expect(Permission.Policy.evaluate(withSaved, "read", "src/index.ts").effect).toBe("allow")
    expect(Permission.Policy.evaluate(withSaved, "read", ".env").effect).toBe("deny")
    expect(Permission.Policy.evaluate(withSaved, "read", "README.md").effect).toBe("allow")

    // evaluateAll follows the deny > ask > allow lattice
    expect(Permission.Policy.evaluateAll(base, "read", ["README.md", "src/index.ts"])).toBe("ask")
    expect(Permission.Policy.evaluateAll(base, "read", ["README.md", ".env"])).toBe("deny")
    expect(Permission.Policy.evaluateAll(withSaved, "read", ["README.md", "src/index.ts"])).toBe("allow")

    // fallback left/right identity & secondary denial reachability
    const denyAll = Permission.Policy.fromRules([rule("*", "*", "deny")])
    expect(
      Permission.Policy.isActionDenied(Permission.Policy.fallback(Permission.Policy.empty, denyAll), "execute"),
    ).toBe(true)
    expect(
      Permission.Policy.isActionDenied(
        Permission.Policy.fallback(Permission.Policy.fromRules([rule("read", ".env", "deny")]), denyAll),
        "read",
      ),
    ).toBe(true)

    // universal wildcards (**, * *) behave like *
    expect(Permission.Policy.isUniversalPattern("*")).toBe(true)
    expect(Permission.Policy.isUniversalPattern("**")).toBe(true)
    expect(Permission.Policy.isUniversalPattern("* *")).toBe(true)
    expect(Permission.Policy.isUniversalPattern(" *")).toBe(false)
    expect(Permission.Policy.isUniversalPattern("* **")).toBe(false)
    expect(Permission.Policy.scopedRules(Permission.Policy.fromRules([rule("read", "**", "ask")]), "read")).toEqual([])

    // hasDeny ignores overridden denies and unreachable fallback branches
    expect(
      Permission.Policy.hasDeny(
        Permission.Policy.fromRules([rule("*", "*", "deny"), rule("shell", "*", "allow")]),
        "shell",
      ),
    ).toBe(false)
    expect(
      Permission.Policy.hasDeny(
        Permission.Policy.fallback(
          Permission.Policy.fromRules([rule("shell", "*", "allow")]),
          Permission.Policy.fromRules([rule("shell", "*", "deny")]),
        ),
        "shell",
      ),
    ).toBe(false)

    // relevant does not put fallback.secondary after base, and scopedRules drops dead overridden scoped rules
    const fallbackWithDeny = Permission.Policy.fallback(
      Permission.Policy.fromRules([rule("read", ".env", "deny")]),
      Permission.Policy.fromRules([rule("read", "*", "allow")]),
    )
    expect(Permission.evaluate("read", ".env", Permission.Policy.relevant(fallbackWithDeny, "read")).effect).toBe(
      "deny",
    )
    expect(
      Permission.Policy.scopedRules(
        Permission.Policy.fromRules([rule("read", ".env", "deny"), rule("read", "*", "ask")]),
        "read",
      ),
    ).toEqual([])
  })

  test("evaluates requests without resources against wildcard rules", () => {
    expect(Permission.Policy.evaluateAll(Permission.Policy.empty, "opencode_list_mcp_resources", [])).toBe("ask")
    const scoped = Permission.Policy.fromRules([{ action: "read", resource: "src/**", effect: "deny" }])
    expect(Permission.Policy.evaluateAll(scoped, "opencode_list_mcp_resources", [])).toBe("ask")
    const deny = Permission.Policy.fromRules([{ action: "*", resource: "*", effect: "deny" }])
    expect(Permission.Policy.evaluateAll(deny, "opencode_list_mcp_resources", [])).toBe("deny")
    const allow = Permission.Policy.fromRules([{ action: "*", resource: "*", effect: "allow" }])
    expect(Permission.Policy.evaluateAll(allow, "opencode_list_mcp_resources", [])).toBe("allow")
  })
})

describe("Permission", () => {
  it.effect("returns the evaluated effect and only queues prompts", () =>
    Effect.gen(function* () {
      yield* setup([{ action: "read", resource: "*", effect: "allow" }])
      const service = yield* Permission.Service
      expect(yield* service.ask(assertion())).toEqual({ id: Permission.ID.create("per_test"), effect: "allow" })
      expect(yield* service.list()).toEqual([])
      yield* setRules([{ action: "read", resource: "*", effect: "deny" }])
      expect(yield* service.ask(assertion())).toEqual({ id: Permission.ID.create("per_test"), effect: "deny" })
      expect(yield* service.list()).toEqual([])
      yield* setRules([])
      expect(yield* service.ask(assertion())).toEqual({ id: Permission.ID.create("per_test"), effect: "ask" })
      expect(yield* service.get(Permission.ID.create("per_test"))).toBeDefined()
    }),
  )

  it.effect("denies when Unattended is empty and an evaluate hook downgrades allow to ask", () =>
    Effect.gen(function* () {
      yield* setup([{ action: "read", resource: "*", effect: "allow" }])
      const hooks = yield* PluginHooks.Service
      const service = yield* Permission.Service
      yield* hooks.register("permission", "evaluate", (event) =>
        Effect.sync(() => {
          event.effect = "ask"
        }),
      )
      const error = yield* service
        .assert(assertion())
        .pipe(Effect.provideService(Permission.Unattended, []), Effect.flip)
      expect(error).toBeInstanceOf(Permission.BlockedError)
    }),
  )

  it.effect("allows empty-resource requests when Unattended explicitly allows wildcards", () =>
    Effect.gen(function* () {
      yield* setup([{ action: "read", resource: "*", effect: "allow" }])
      const hooks = yield* PluginHooks.Service
      const service = yield* Permission.Service
      yield* hooks.register("permission", "evaluate", (event) =>
        Effect.sync(() => {
          event.effect = "ask"
        }),
      )
      yield* service
        .assert(assertion({ resources: [] }))
        .pipe(Effect.provideService(Permission.Unattended, [{ action: "*", resource: "*", effect: "allow" }]))
    }),
  )

  it.effect("evaluates against an explicit agent", () =>
    Effect.gen(function* () {
      yield* setup([{ action: "read", resource: "*", effect: "allow" }])
      const agents = yield* Agent.Service
      yield* agents.transform((editor) =>
        editor.update(Agent.ID.make("reviewer"), (agent) => {
          agent.permissions.push({ action: "read", resource: "*", effect: "deny" })
        }),
      )
      const service = yield* Permission.Service

      expect(yield* service.ask(assertion())).toMatchObject({ effect: "allow" })
      expect(yield* service.ask(assertion({ agent: Agent.ID.make("reviewer") }))).toMatchObject({ effect: "deny" })
      yield* agents.transform((editor) =>
        editor.update(Agent.ID.make("reviewer"), (agent) => {
          agent.permissions = []
        }),
      )
      expect(yield* service.ask(assertion({ agent: Agent.ID.make("reviewer") }))).toMatchObject({ effect: "ask" })
      expect(yield* service.get(Permission.ID.create("per_test"))).not.toHaveProperty("agent")
    }),
  )

  it.effect("allows and denies from explicit rules without asking", () =>
    Effect.gen(function* () {
      yield* setup([{ action: "read", resource: "*", effect: "allow" }])
      const service = yield* Permission.Service
      yield* service.assert(assertion())
      yield* setRules([{ action: "read", resource: "*", effect: "deny" }])
      const blocked = yield* service.assert(assertion()).pipe(Effect.flip)
      expect(blocked).toBeInstanceOf(Permission.BlockedError)
      expect(yield* service.list()).toEqual([])
    }),
  )

  it.effect("checks for a deny without asking", () =>
    Effect.gen(function* () {
      yield* setup([])
      const service = yield* Permission.Service
      yield* service.assertNotDenied(assertion())
      expect(yield* service.list()).toEqual([])
      yield* setRules([{ action: "read", resource: "*", effect: "deny" }])
      expect(yield* service.assertNotDenied(assertion()).pipe(Effect.flip)).toBeInstanceOf(Permission.BlockedError)
    }),
  )

  it.effect("refuses edits and agents other than explore in a side thread, whatever the rules allow", () =>
    Effect.gen(function* () {
      yield* setup([{ action: "*", resource: "*", effect: "allow" }])
      const { db } = yield* Database.Service
      yield* db
        .update(SessionTable)
        .set({
          fork_session_id: Session.ID.make("ses_main"),
          fork_boundary: { type: "through", messageID: SessionMessage.ID.make("msg_main") },
          metadata: SessionSide.writeStored(undefined, true),
        })
        .where(eq(SessionTable.id, Session.ID.make("ses_test")))
        .run()
        .pipe(Effect.orDie)
      const service = yield* Permission.Service
      const blocked = yield* service.assert(assertion({ action: "edit" })).pipe(Effect.flip)
      expect(blocked).toBeInstanceOf(Permission.BlockedError)
      expect(blocked).toMatchObject({ reason: expect.stringContaining("/btw side thread") })
      expect(
        yield* service.assert(assertion({ action: "subagent", resources: ["general"] })).pipe(Effect.flip),
      ).toBeInstanceOf(Permission.BlockedError)
      yield* service.assert(assertion({ action: "subagent", resources: ["explore"] }))
      yield* service.assert(assertion({ action: "shell", resources: ["git status"] }))
      yield* service.assert(assertion())
    }),
  )

  it.effect("reports whether a request is already allowed without asking", () =>
    Effect.gen(function* () {
      yield* setup([])
      const service = yield* Permission.Service
      expect(yield* service.allows(assertion())).toBe(false)
      expect(yield* service.list()).toEqual([])
      yield* setRules([{ action: "read", resource: "*", effect: "allow" }])
      expect(yield* service.allows(assertion())).toBe(true)
      yield* setRules([{ action: "read", resource: "*", effect: "deny" }])
      expect(yield* service.allows(assertion())).toBe(false)
    }),
  )

  test("matches Windows rule resources against slash-normalized file access resources", () => {
    const rules: Permission.Ruleset = [
      { action: "external_directory", resource: "C:\\Users\\x\\proj\\*", effect: "allow" },
    ]
    expect(Permission.evaluate("external_directory", "C:/Users/x/proj/src/*", rules).effect).toBe("allow")
    expect(Permission.evaluate("external_directory", "C:/Users/x/other/*", rules).effect).toBe("ask")
  })

  test("matches machine paths with the same rules as local paths", () => {
    const allow = (resource: string): Permission.Ruleset => [{ action: "read", resource, effect: "allow" }]
    const files = process.platform === "darwin" || process.platform === "win32"
    expect(Permission.evaluate("read", "gpu:/work/a", allow("*")).effect).toBe("allow")
    expect(Permission.evaluate("read", "gpu:/work/a", allow("**/work/*")).effect).toBe("allow")
    expect(Permission.evaluate("read", "gpu:/work/a", allow("gpu:/work/*")).effect).toBe("allow")
    expect(Permission.evaluate("read", "gpu:/work/a", allow("gpu:*")).effect).toBe("allow")
    expect(Permission.evaluate("read", "cpu:/work/a", allow("gpu:/work/*")).effect).toBe("ask")
    expect(Permission.evaluate("read", "/work/a", allow("gpu:/work/*")).effect).toBe("ask")
    // The machine's name follows the same letter-case rule as the rest of a file rule.
    expect(Permission.evaluate("read", "gpu:/work/a", allow("GPU:/work/*")).effect).toBe(files ? "allow" : "ask")
    // A bare deny still reaches every machine.
    expect(Permission.evaluate("edit", "gpu:/work/a", [{ action: "*", resource: "*", effect: "deny" }]).effect).toBe(
      "deny",
    )
    // Local paths, drive letters included, match as before, and resources that are not files are untouched.
    expect(Permission.evaluate("read", "/work/a", allow("*")).effect).toBe("allow")
    expect(Permission.evaluate("read", "C:/work/a", allow("*")).effect).toBe("allow")
    expect(Permission.evaluate("read", "C:\\work\\a", allow("C:/work/*")).effect).toBe("allow")
    expect(Permission.evaluate("read", "C:/work/a", allow("**/work/*")).effect).toBe("allow")
    expect(
      Permission.evaluate("shell", "gpu:/bin/x", [{ action: "shell", resource: "*", effect: "allow" }]).effect,
    ).toBe("allow")
  })

  test("matches file rules without case where file systems ignore it by default", () => {
    const rules: Permission.Ruleset = [
      { action: "*", resource: "*", effect: "allow" },
      { action: "edit", resource: ".opencode/*", effect: "ask" },
      { action: "read", resource: "*.env", effect: "deny" },
      { action: "shell", resource: "git push*", effect: "ask" },
    ]
    const files = process.platform === "darwin" || process.platform === "win32"
    expect(Permission.evaluate("edit", ".OPENCODE/plugins/guard.ts", rules).effect).toBe(files ? "ask" : "allow")
    expect(Permission.evaluate("read", "Secrets.ENV", rules).effect).toBe(files ? "deny" : "allow")
    // Commands and other resources keep their case outside Windows.
    expect(Permission.evaluate("shell", "GIT PUSH origin dev", rules).effect).toBe(
      process.platform === "win32" ? "ask" : "allow",
    )
    expect(Wildcard.match(".OPENCODE/x", ".opencode/*", true)).toBe(true)
    expect(Wildcard.match(".OPENCODE/x", ".opencode/*", false)).toBe(false)
    expect(Wildcard.match(".OPENCODE/x", ".opencode/*")).toBe(process.platform === "win32")
  })

  test("matches a Windows machine's file rules without case on any server", () => {
    const rules: Permission.Ruleset = [
      { action: "*", resource: "*", effect: "allow" },
      { action: "read", resource: "win:C:/Windows/*", effect: "deny" },
      { action: "read", resource: "win://server/share/*", effect: "deny" },
      { action: "read", resource: "gpu:/work/*", effect: "deny" },
    ]
    expect(Permission.evaluate("read", "win:c:/windows/win.ini", rules).effect).toBe("deny")
    expect(Permission.evaluate("read", "win://SERVER/Share/x", rules).effect).toBe("deny")
    expect(Permission.evaluate("read", "win:\\\\SERVER\\Share\\x", rules).effect).toBe("deny")
    // Local Windows paths match case-insensitively on any server platform.
    const localWinRules: Permission.Ruleset = [
      { action: "*", resource: "*", effect: "allow" },
      { action: "read", resource: "C:/Users/Alice/*", effect: "deny" },
      { action: "read", resource: "//server/share/*", effect: "deny" },
    ]
    expect(Permission.evaluate("read", "c:/users/alice/secret.txt", localWinRules).effect).toBe("deny")
    expect(Permission.evaluate("read", "C:\\USERS\\ALICE\\secret.txt", localWinRules).effect).toBe("deny")
    expect(Permission.evaluate("read", "//SERVER/Share/x", localWinRules).effect).toBe("deny")
    expect(Permission.evaluate("read", "\\\\SERVER\\Share\\x", localWinRules).effect).toBe("deny")
    // A POSIX machine's paths keep their case where this server's files do.
    expect(Permission.evaluate("read", "gpu:/WORK/a", rules).effect).toBe(
      process.platform === "darwin" || process.platform === "win32" ? "deny" : "allow",
    )
    // POSIX workspace sandboxes stay case-sensitive on every host; Windows sandboxes ignore case.
    for (const action of ["read", "edit", "external_directory"] as const) {
      const sandboxAllow: Permission.Ruleset = [{ action, resource: "wrk_abc:/workspace/secret/*", effect: "allow" }]
      expect(Permission.evaluate(action, "wrk_abc:/workspace/secret/file", sandboxAllow).effect).toBe("allow")
      expect(Permission.evaluate(action, "wrk_abc:/workspace/Secret/file", sandboxAllow).effect).toBe("ask")
    }
    expect(
      Permission.evaluate("read", "wrk_abc:c:/windows/win.ini", [
        { action: "read", resource: "wrk_abc:C:/Windows/*", effect: "deny" },
      ]).effect,
    ).toBe("deny")

    const unprefixed = Permission.Policy.fromRules([{ action: "read", resource: "src/secret.ts", effect: "deny" }])
    expect([
      Permission.Policy.evaluate(unprefixed, "read", "src/SECRET.ts", { caseInsensitive: false }).effect,
      Permission.Policy.evaluate(unprefixed, "read", "src/SECRET.ts", { caseInsensitive: true }).effect,
    ]).toEqual(["ask", "deny"])

    const machineRules = Permission.Policy.fromRules([
      { action: "read", resource: "mac:/Users/x/.ssh/*", effect: "deny" },
      { action: "read", resource: "box:/work/src/*", effect: "deny" },
      { action: "read", resource: "box:/work/src/public/*", effect: "allow" },
      { action: "read", resource: "mac:v2/public/*", effect: "allow" },
    ])
    const machineOptions: Permission.EvaluateOptions = {
      caseInsensitive: false,
      machineCaseInsensitive: (machine) => (machine === "mac" ? true : machine === "box" ? false : undefined),
    }
    expect([
      Permission.Policy.evaluate(machineRules, "read", "mac:/Users/x/.SSH/id_rsa", machineOptions).effect,
      Permission.Policy.evaluate(machineRules, "read", "box:/work/src/PUBLIC/secret.md", machineOptions).effect,
      Permission.Policy.evaluate(machineRules, "read", "mac:v2/PUBLIC/secret.ts", machineOptions).effect,
    ]).toEqual(["deny", "deny", "ask"])
    expect([
      Permission.ignoresCase("read", "mac:*", machineOptions),
      Permission.ignoresCase("read", "box:*", machineOptions),
      Permission.ignoresCase("read", "unknown:/work/a", machineOptions),
    ]).toEqual([true, false, false])
  })

  it.effect("uses each paired machine's reported OS case-sensitivity across connects and transient disconnects", () =>
    Effect.gen(function* () {
      const bareLayer = AppNodeBuilder.build(
        LayerNode.group([Database.node, Devices.node, Machines.node, PermissionSaved.node, Agent.node, Permission.node]),
        [
          Location.node.replace(current),
          Environment.node.replace(Layer.succeed(Environment.Service, Environment.bare())),
        ],
      )
      yield* Effect.gen(function* () {
        yield* setup([
          { action: "read", resource: "mac:/Users/x/.ssh/*", effect: "deny" },
          { action: "read", resource: "box:/work/src/*", effect: "deny" },
          { action: "read", resource: "box:/work/src/public/*", effect: "allow" },
        ])
        // Resolve Permission.Service before workers connect so dynamic lookup (not boot snapshot) is exercised.
        const service = yield* Permission.Service
        const machines = yield* Machines.Service
        const pair = (name: string, os: "darwin" | "linux", home: string) =>
          Effect.gen(function* () {
            const id = yield* enrollWorker(name)
            const worker = yield* makeWorker({ connect: (c) => machines.connect(id, c) }, { os, home })
            yield* worker.restore
            return worker
          })
        const macWorker = yield* pair("mac", "darwin", "/Users/x")
        yield* pair("box", "linux", "/home/x")

        expect((yield* service.ask(assertion({ resources: ["mac:/Users/x/.SSH/id_rsa"] }))).effect).toBe("deny")
        yield* macWorker.cut
        expect((yield* service.ask(assertion({ resources: ["mac:/Users/x/.SSH/id_rsa"] }))).effect).toBe("deny")
        expect((yield* service.ask(assertion({ resources: ["box:/work/src/public/readme.md"] }))).effect).toBe("allow")
        expect((yield* service.ask(assertion({ resources: ["box:/work/src/PUBLIC/secret.md"] }))).effect).toBe("deny")

        const sandboxOpts = (options?: Environment.Driver["options"]) =>
          Permission.evaluateOptions.pipe(
            Effect.provideService(
              Environment.Service,
              Environment.workspace(Workspace.ID.make("wrk_1"), {
                ...Environment.makeMemoryDriver(),
                ...(options ? { options } : {}),
              }),
            ),
          )
        expect([
          yield* sandboxOpts(),
          yield* sandboxOpts({ path: path.win32 }),
          yield* sandboxOpts({ caseInsensitive: true }),
          yield* Permission.evaluateOptions.pipe(
            Effect.provideService(
              Location.Service,
              Location.Service.of(
                location({ directory: AbsolutePath.make("/work"), workspaceID: Workspace.ID.make("wrk_1") }),
              ),
            ),
            Effect.provideService(
              Environment.Service,
              Environment.make(Environment.localID, Environment.makeMemoryDriver(), {
                local: true,
                caseInsensitive: true,
              }),
            ),
          ),
        ]).toEqual([
          { caseInsensitive: false },
          { caseInsensitive: true },
          { caseInsensitive: true },
          { caseInsensitive: false },
        ])
      }).pipe(Effect.provide(bareLayer))
    }),
  )

  for (const action of ["read", "edit", "external_directory"]) {
    it.effect(`asks for machine-specific ${action} rules`, () =>
      Effect.gen(function* () {
        yield* setup([
          ...Agent.Info.default(Agent.ID.make("test")).permissions,
          { action, resource: "gpu:*", effect: "ask" },
        ])
        const { service, fiber, request } = yield* waitForRequest({ action, resources: ["gpu:/work/a"] })
        expect(request.resources).toEqual(["gpu:/work/a"])
        expect(yield* service.list()).toHaveLength(1)
        yield* service.reply({ requestID: request.id, reply: "once" })
        yield* Fiber.join(fiber)
      }),
    )

    it.effect(`refuses machine-specific ${action} rules`, () =>
      Effect.gen(function* () {
        yield* setup([
          ...Agent.Info.default(Agent.ID.make("test")).permissions,
          { action, resource: "gpu:*", effect: "deny" },
        ])
        const service = yield* Permission.Service
        expect(
          yield* service.assert(assertion({ action, resources: ["gpu:/work/a"] })).pipe(Effect.flip),
        ).toBeInstanceOf(Permission.BlockedError)
        expect(yield* service.list()).toEqual([])
      }),
    )
  }

  it.effect("applies default environment-file exceptions equally to local and machine paths", () =>
    Effect.gen(function* () {
      yield* setup(Agent.Info.default(Agent.ID.make("test")).permissions)
      const service = yield* Permission.Service
      for (const prefix of ["", "gpu:/work/"]) {
        expect(yield* service.ask(assertion({ resources: [`${prefix}.env.production`] }))).toMatchObject({
          effect: "ask",
        })
        yield* service.reply({ requestID: Permission.ID.create("per_test"), reply: "once" })
        expect(yield* service.ask(assertion({ resources: [`${prefix}.env.example`] }))).toMatchObject({
          effect: "allow",
        })
      }
      expect(yield* service.list()).toEqual([])
    }),
  )

  for (const [action, resource] of [
    ["edit", "gpu:/work/a"],
    ["shell", "pwd"],
  ])
    it.effect(`preserves global ${action} asks and denies`, () =>
      Effect.gen(function* () {
        yield* setup([
          ...Agent.Info.default(Agent.ID.make("test")).permissions,
          { action, resource: "*", effect: "ask" },
        ])
        const { service, fiber, request } = yield* waitForRequest({ action, resources: [resource] })
        expect(request.action).toBe(action)
        yield* service.reply({ requestID: request.id, reply: "once" })
        yield* Fiber.join(fiber)
        yield* setRules([{ action, resource: "*", effect: "deny" }])
        expect(yield* service.assert(assertion({ action, resources: [resource] })).pipe(Effect.flip)).toBeInstanceOf(
          Permission.BlockedError,
        )
      }),
    )

  it.effect("applies saved broad approvals to machine paths with normal configured deny precedence", () =>
    Effect.gen(function* () {
      yield* setup([{ action: "read", resource: "gpu:*", effect: "ask" }])
      const saved = yield* PermissionSaved.Service
      yield* saved.add({ projectID: Project.ID.global, action: "read", resources: ["*"] })
      const service = yield* Permission.Service
      expect(yield* service.ask(assertion({ resources: ["gpu:/work/a"] }))).toMatchObject({ effect: "allow" })
      yield* setRules([{ action: "read", resource: "gpu:*", effect: "deny" }])
      expect(yield* service.ask(assertion({ resources: ["gpu:/work/a"] }))).toMatchObject({ effect: "deny" })
      expect(yield* service.list()).toEqual([])
    }),
  )

  it.effect("allows managed output reads without granting external directory access", () =>
    Effect.gen(function* () {
      yield* setup([
        { action: "*", resource: "*", effect: "deny" },
        { action: "read", resource: "*", effect: "allow" },
      ])
      const service = yield* Permission.Service

      expect(yield* service.ask(assertion({ resources: ["tool_123"] }))).toMatchObject({ effect: "allow" })
      expect(
        yield* service.ask(assertion({ action: "external_directory", resources: ["/tmp/tool-output/*"] })),
      ).toMatchObject({ effect: "deny" })
    }),
  )

  it.effect("uses build permissions when the Session agent is omitted", () =>
    Effect.gen(function* () {
      yield* setup()
      const { db } = yield* Database.Service
      yield* db
        .update(SessionTable)
        .set({ agent: null })
        .where(eq(SessionTable.id, Session.ID.make("ses_test")))
        .run()
        .pipe(Effect.orDie)
      const agents = yield* Agent.Service
      yield* agents.transform((editor) =>
        editor.update(Agent.ID.make("build"), (agent) => {
          agent.permissions = [{ action: "custom", resource: "*", effect: "allow" }]
        }),
      )

      const service = yield* Permission.Service
      expect(yield* service.ask(assertion({ action: "custom", resources: ["*"] }))).toEqual({
        id: Permission.ID.create("per_test"),
        effect: "allow",
      })
      expect(yield* service.list()).toEqual([])
    }),
  )

  it.effect("denies omitted-agent permissions when no primary default agent exists", () =>
    Effect.gen(function* () {
      yield* setup()
      const { db } = yield* Database.Service
      yield* db
        .update(SessionTable)
        .set({ agent: null })
        .where(eq(SessionTable.id, Session.ID.make("ses_test")))
        .run()
        .pipe(Effect.orDie)
      const agents = yield* Agent.Service
      yield* agents.transform((editor) => {
        editor.remove(Agent.ID.make("test"))
        editor.remove(Agent.ID.make("build"))
      })

      const service = yield* Permission.Service
      expect(yield* service.ask(assertion())).toEqual({ id: Permission.ID.create("per_test"), effect: "deny" })
      expect(yield* service.list()).toEqual([])
    }),
  )

  it.effect("evaluates bash with the normal configured-rule semantics", () =>
    Effect.gen(function* () {
      yield* setup([{ action: "*", resource: "*", effect: "allow" }])
      const service = yield* Permission.Service
      const bash = assertion({ action: "bash", resources: ["pwd"] })
      expect(yield* service.ask(bash)).toEqual({ id: Permission.ID.create("per_test"), effect: "allow" })

      yield* setRules([])
      expect(yield* service.ask(bash)).toEqual({ id: Permission.ID.create("per_test"), effect: "ask" })
      expect(yield* service.get(Permission.ID.create("per_test"))).toBeDefined()
    }),
  )

  it.effect("merges session rules after agent rules and before saved approvals", () =>
    Effect.gen(function* () {
      yield* setup([{ action: "*", resource: "*", effect: "allow" }])
      const { db } = yield* Database.Service
      const service = yield* Permission.Service
      const setSession = (permission: Permission.Ruleset) =>
        db
          .update(SessionTable)
          .set({ permission })
          .where(eq(SessionTable.id, Session.ID.make("ses_test")))
          .run()
          .pipe(Effect.orDie)

      yield* setSession([{ action: "edit", resource: "/original/**", effect: "deny" }])
      expect(yield* service.ask(assertion({ action: "edit", resources: ["/original/src/index.ts"] }))).toMatchObject({
        effect: "deny",
      })

      yield* setRules([])
      const saved = yield* PermissionSaved.Service
      yield* saved.add({ projectID: Project.ID.global, action: "bash", resources: ["pwd"] })
      yield* setSession([{ action: "bash", resource: "*", effect: "deny" }])
      expect(yield* service.ask(assertion({ action: "bash", resources: ["pwd"] }))).toMatchObject({ effect: "deny" })
      yield* setSession([{ action: "bash", resource: "*", effect: "ask" }])
      expect(yield* service.ask(assertion({ action: "bash", resources: ["pwd"] }))).toMatchObject({ effect: "allow" })
    }),
  )

  it.effect("uses saved bash approvals while preserving configured deny precedence", () =>
    Effect.gen(function* () {
      yield* setup()
      const saved = yield* PermissionSaved.Service
      yield* saved.add({ projectID: Project.ID.global, action: "bash", resources: ["pwd"] })

      const service = yield* Permission.Service
      expect(yield* service.ask(assertion({ action: "bash", resources: ["pwd"] }))).toEqual({
        id: Permission.ID.create("per_test"),
        effect: "allow",
      })
      expect(yield* service.list()).toEqual([])

      yield* setRules([{ action: "bash", resource: "*", effect: "deny" }])
      expect(yield* service.ask(assertion({ action: "bash", resources: ["pwd"] }))).toEqual({
        id: Permission.ID.create("per_test"),
        effect: "deny",
      })
    }),
  )

  it.effect("deny and ask shell rules also match other spellings of a command, and never loosen", () =>
    Effect.gen(function* () {
      const rule = (effect: Permission.Rule["effect"], resource: string) => ({ action: "shell", resource, effect })
      yield* setup([rule("allow", "*"), rule("deny", "git push *"), rule("ask", "rm *")])
      const service = yield* Permission.Service
      const check = (resource: string, shell = "bash") =>
        Effect.map(
          service.ask(assertion({ id: Permission.ID.create(), action: "shell", resources: [resource] }), { shell }),
          (result) => result.effect,
        )
      const spelled =
        'FOO=1 git push,git  push,"git" push,/usr/bin/git push,env A=1 git push,timeout -s KILL 5 git push,xargs -0n 1 git push,xargs --max-args 1 git push'
      for (const command of spelled.split(",")) expect(yield* check(command), command).toBe("deny")
      expect(yield* check("& 'C:\\Git\\git.exe' push", "pwsh")).toBe("deny")
      expect(yield* check("xargs -n 1 rm")).toBe("ask")
      expect(yield* check("command -v rm")).toBe("allow")
      const saved = yield* PermissionSaved.Service
      yield* saved.add({ projectID: Project.ID.global, action: "shell", resources: ["xargs *"] })
      expect(yield* check("xargs rm")).toBe("allow")

      yield* setRules([rule("allow", "*"), rule("deny", "git *"), rule("allow", "git status *")])
      expect(yield* check("env git push")).toBe("deny")
      expect(yield* check("env git status")).toBe("allow")
      yield* setRules([rule("ask", "*"), rule("deny", "rm *"), rule("allow", "git status *")])
      expect(yield* check("env git status")).toBe("ask")
      yield* setRules([rule("deny", "FOO=1 *"), rule("allow", "git status *")])
      expect(yield* check("FOO=1 git status")).toBe("deny")

      yield* setRules([rule("allow", "*"), rule("deny", "python *"), rule("allow", "*/bin/python *")])
      expect(yield* check("timeout 5 .venv/bin/python x")).toBe("allow")
      expect(yield* check("timeout 5 python x")).toBe("deny")

      yield* setRules([rule("allow", "*")])
      yield* setPolicies(
        { action: "tool.use", resource: "shell:git *", effect: "deny" },
        { action: "tool.use", resource: "shell:git status *", effect: "allow" },
      )
      expect(yield* check("env git push")).toBe("deny")
      expect(yield* check("env git status")).toBe("allow")
      yield* setPolicies(
        { action: "tool.use", resource: "shell:env *", effect: "deny" },
        { action: "tool.use", resource: "shell:git *", effect: "allow" },
      )
      expect(yield* check("env git push")).toBe("deny")

      yield* setPolicies()
      yield* setRules([rule("ask", "*"), rule("ask", "git push *")])
      const unattended = [rule("allow", "*"), rule("ask", "git push *")]
      expect(yield* check("env git push").pipe(Effect.provideService(Permission.Unattended, unattended))).toBe("deny")
    }),
  )

  it.effect("other shell spellings never give a looser outcome than the raw text", () =>
    Effect.gen(function* () {
      yield* setup()
      const service = yield* Permission.Service
      const saved = yield* PermissionSaved.Service
      const hooks = yield* PluginHooks.Service
      const context = yield* Effect.context<Agent.Service | Config.Test | Scope.Scope>()
      yield* saved.add({ projectID: Project.ID.global, action: "shell", resources: ["xargs *"] })
      let approve = false
      yield* hooks.register("permission", "evaluate", (event) =>
        Effect.sync(() => {
          if (approve) event.effect = "allow"
        }),
      )
      const rank = { allow: 0, ask: 1, deny: 2 }
      const resource = gen.constantFrom("*", "git *", "git push *", "git status*", "rm *", "env *", "xargs *")
      const command = gen.constantFrom(
        "git push",
        "FOO=1 git push",
        'git  "status"',
        "/bin/rm x",
        "env git push",
        "xargs rm",
        "& 'git' push",
      )
      const scenario = gen.record({
        rules: gen.array(
          gen.record({ action: gen.constant("shell"), resource, effect: gen.constantFrom("allow", "ask", "deny") }),
          { maxLength: 5 },
        ),
        policies: gen.array(
          gen.record({
            action: gen.constantFrom("tool.use", "experimental.tool.auto", "experimental.permission.save"),
            resource: resource.map((value) => `shell:${value}`),
            effect: gen.constantFrom("allow", "deny"),
          }),
          { maxLength: 3 },
        ),
        resources: gen.array(command, { minLength: 1, maxLength: 2 }),
        shell: gen.constantFrom("bash", "pwsh"),
        mode: gen.constantFrom("plain", "plain", "hook", "unattended"),
      })
      const outcome = (input: { resources: string[]; rules: Permission.Ruleset; mode: string }, shell?: string) =>
        Effect.gen(function* () {
          const request = assertion({ id: Permission.ID.create(), action: "shell", resources: input.resources })
          const result = yield* service.ask(request, { shell })
          if (result.effect === "ask") yield* service.reply({ requestID: result.id, reply: "once" })
          return rank[result.effect]
        }).pipe(
          Effect.provideService(
            Permission.Unattended,
            input.mode === "unattended"
              ? [{ action: "shell", resource: "*", effect: "allow" }, ...input.rules]
              : undefined,
          ),
        )
      yield* Effect.promise(() =>
        property(scenario, async (input) => {
          approve = input.mode === "hook"
          const [before, after] = await Effect.runPromiseWith(context)(
            Effect.gen(function* () {
              yield* setRules(input.rules)
              yield* setPolicies(...input.policies)
              return [yield* outcome(input), yield* outcome(input, input.shell)] as const
            }),
          )
          expect(after).toBeGreaterThanOrEqual(before)
        }).run({ seed: 20261230, maxRuns: 1000 }),
      )
    }),
  )
  it.effect("lets an Allow always grant artifact_publish where a blanket allow doesn't", () =>
    Effect.gen(function* () {
      yield* setup([{ action: "*", resource: "*", effect: "allow" }])
      const service = yield* Permission.Service
      const publish = assertion({ action: "artifact_publish", resources: ["console:org_1:private"] })
      expect(yield* service.allows(publish)).toBe(false)
      const saved = yield* PermissionSaved.Service
      yield* saved.add({
        projectID: Project.ID.global,
        action: "artifact_publish",
        resources: ["console:org_1:private"],
      })
      expect(yield* service.allows(publish)).toBe(true)
    }),
  )

  it.effect("resolves an asked permission once", () =>
    Effect.gen(function* () {
      yield* setup()
      const { service, fiber, request } = yield* waitForRequest()
      expect(yield* service.list()).toEqual([request])
      expect(yield* service.forSession(request.sessionID)).toEqual([request])
      expect(yield* service.forSession(Session.ID.make("ses_other"))).toEqual([])
      expect(yield* service.get(request.id)).toEqual(request)
      yield* service.reply({ requestID: request.id, reply: "once" })
      yield* Fiber.join(fiber)
      expect(yield* service.list()).toEqual([])
      expect(yield* service.get(request.id)).toBeUndefined()
    }),
  )

  it.effect("settles a request once when two replies arrive together", () =>
    Effect.gen(function* () {
      yield* setup()
      const { service, fiber, request } = yield* waitForRequest({ save: ["src/*"] })
      const bus = yield* Bus.Service
      const saved = yield* PermissionSaved.Service
      const replies: string[] = []
      const publishing = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const unsubscribe = yield* bus.listen((event) => {
        if (event.type !== Permission.Event.Replied.type) return Effect.void
        replies.push((event.data as { reply: string }).reply)
        return Deferred.succeed(publishing, undefined).pipe(Effect.andThen(Deferred.await(release)))
      })
      yield* Effect.addFinalizer(() => unsubscribe)
      const first = yield* service.reply({ requestID: request.id, reply: "once" }).pipe(Effect.forkScoped)
      yield* Deferred.await(publishing)
      expect(yield* service.list()).toEqual([])
      const second = yield* service.reply({ requestID: request.id, reply: "always" }).pipe(Effect.flip)
      expect(second).toBeInstanceOf(Permission.NotFoundError)
      yield* service.close
      yield* Deferred.succeed(release, undefined)
      yield* Fiber.join(first)
      yield* Fiber.join(fiber)
      expect(replies).toEqual(["once"])
      expect(yield* saved.list({ projectID: Project.ID.global })).toEqual([])
    }),
  )

  it.effect("keeps a request answerable when publishing its reply fails", () =>
    Effect.gen(function* () {
      yield* setup()
      const { service, fiber, request } = yield* waitForRequest({ save: ["src/*"] })
      const bus = yield* Bus.Service
      const saved = yield* PermissionSaved.Service
      const unsubscribe = yield* bus.listen((event) =>
        event.type === Permission.Event.Replied.type ? Effect.die("reply listener failed") : Effect.void,
      )
      yield* Effect.addFinalizer(() => unsubscribe)
      expect((yield* service.reply({ requestID: request.id, reply: "always" }).pipe(Effect.exit))._tag).toBe("Failure")
      expect(yield* service.list()).toEqual([request])
      expect(yield* saved.list({ projectID: Project.ID.global })).toEqual([])

      yield* unsubscribe
      yield* service.reply({ requestID: request.id, reply: "once" })
      yield* Fiber.join(fiber)
      expect(yield* service.list()).toEqual([])
    }),
  )

  it.effect("releases the tool when an always reply can't be saved", () =>
    Effect.gen(function* () {
      yield* setup()
      const { service, fiber, request } = yield* waitForRequest({ save: ["src/*"] })
      const saved = yield* PermissionSaved.Service
      const add = spyOn(saved, "add").mockReturnValue(Effect.die("disk full"))
      yield* Effect.addFinalizer(() => Effect.sync(() => add.mockRestore()))
      expect((yield* service.reply({ requestID: request.id, reply: "always" }).pipe(Effect.exit))._tag).toBe("Failure")
      yield* Fiber.join(fiber)
      expect(yield* service.list()).toEqual([])
    }),
  )

  it.effect("cancels remaining pending requests when close fails to publish a reply", () =>
    Effect.gen(function* () {
      yield* setup()
      const first = yield* waitForRequest({ id: Permission.ID.create("per_first") })
      const second = yield* waitForRequest({ id: Permission.ID.create("per_second") })
      const bus = yield* Bus.Service
      let failed = false
      const unsubscribe = yield* bus.listen((event) => {
        if (event.type !== Permission.Event.Replied.type || failed) return Effect.void
        failed = true
        return Effect.die("reply listener failed")
      })
      yield* Effect.addFinalizer(() => unsubscribe)
      expect((yield* first.service.close.pipe(Effect.exit))._tag).toBe("Failure")
      expect(yield* first.service.list()).toEqual([])
      for (const fiber of [first.fiber, second.fiber]) {
        const exit = yield* Fiber.await(fiber)
        expect(exit._tag === "Failure" && Cause.squash(exit.cause)).toBeInstanceOf(Permission.CancelledError)
      }
    }),
  )

  it.effect("shows a nested call's request on its parent's row until the scope closes", () =>
    Effect.gen(function* () {
      yield* setup()
      const service = yield* Permission.Service
      const source = { type: "tool" as const, messageID: "msg_test", id: "call_child" }
      const ask = (id: string) => service.ask(assertion({ id: Permission.ID.create(id), source }))
      yield* service
        .nested(Tool.CallID.make("call_child"), Tool.CallID.make("call_parent"))
        .pipe(Effect.andThen(ask("per_nested")), Effect.scoped)
      yield* ask("per_after")
      expect((yield* service.get(Permission.ID.create("per_nested")))?.source).toEqual({ ...source, id: "call_parent" })
      expect((yield* service.get(Permission.ID.create("per_after")))?.source).toEqual(source)
    }),
  )

  it.effect("shows a call nested two deep on the outermost call's row", () =>
    Effect.gen(function* () {
      yield* setup()
      const service = yield* Permission.Service
      const source = { type: "tool" as const, messageID: "msg_test", id: "call_grandchild" }
      yield* service
        .nested(Tool.CallID.make("call_child"), Tool.CallID.make("call_parent"))
        .pipe(
          Effect.andThen(service.nested(Tool.CallID.make("call_grandchild"), Tool.CallID.make("call_child"))),
          Effect.andThen(service.ask(assertion({ id: Permission.ID.create("per_deep"), source }))),
          Effect.scoped,
        )
      expect((yield* service.get(Permission.ID.create("per_deep")))?.source).toEqual({ ...source, id: "call_parent" })
    }),
  )

  it.effect("drops undefined metadata values so pending requests encode as JSON", () =>
    Effect.gen(function* () {
      yield* setup()
      // Tools copy optional model inputs straight into metadata, so omitted inputs arrive as undefined values.
      const { service, request } = yield* waitForRequest({
        action: "glob",
        resources: ["/project"],
        metadata: {
          root: "/project",
          path: undefined,
          hidden: undefined,
          limit: undefined,
          trigger: { type: "at", at: "2026-11-25T12:00:00.000Z", tz: undefined },
        },
      })
      expect(request.metadata).toStrictEqual({
        root: "/project",
        trigger: { type: "at", at: "2026-11-25T12:00:00.000Z" },
      })
      expect(yield* service.forSession(request.sessionID)).toEqual([request])
      // HttpApi encodes JSON success bodies through Schema.toCodecJson, which rejects undefined values in Unknown.
      const encode = Schema.encodeEffect(Schema.toCodecJson(Schema.Struct({ data: Schema.Array(Permission.Request) })))
      expect(yield* encode({ data: yield* service.forSession(request.sessionID) })).toEqual({
        data: [
          {
            id: request.id,
            sessionID: request.sessionID,
            action: "glob",
            resources: ["/project"],
            metadata: {
              root: "/project",
              trigger: { type: "at", at: "2026-11-25T12:00:00.000Z" },
            },
          },
        ],
      })
    }),
  )

  it.effect("rejects a duplicate pending request ID without replacing the original", () =>
    Effect.gen(function* () {
      yield* setup()
      const service = yield* Permission.Service
      const first = yield* service.ask(assertion({ id: Permission.ID.create("per_duplicate") }))
      expect(first).toEqual({ id: Permission.ID.create("per_duplicate"), effect: "ask" })
      const duplicate = yield* Effect.flip(service.ask(assertion({ id: Permission.ID.create("per_duplicate") })))
      expect(duplicate).toMatchObject({
        _tag: "Permission.AlreadyExistsError",
        requestID: "per_duplicate",
      })
      expect((yield* service.list()).map((request) => request.id)).toEqual([Permission.ID.create("per_duplicate")])
      expect((yield* service.get(Permission.ID.create("per_duplicate")))?.id).toBe(
        Permission.ID.create("per_duplicate"),
      )
    }),
  )

  it.effect("keeps evaluating allow and deny rules after closing prompts", () =>
    Effect.gen(function* () {
      yield* setup([
        { action: "read", resource: "*", effect: "allow" },
        { action: "read", resource: "private", effect: "deny" },
      ])
      const service = yield* Permission.Service
      yield* service.close
      yield* service.assert(assertion())
      expect(yield* service.allows(assertion())).toBe(true)
      const denied = assertion({ resources: ["private"] })
      expect(yield* service.allows(denied)).toBe(false)
      expect(yield* service.assert(denied).pipe(Effect.flip)).toBeInstanceOf(Permission.BlockedError)
    }),
  )

  it.effect("cancels pending and new prompts on location shutdown", () =>
    Effect.gen(function* () {
      yield* setup()
      const { service, fiber } = yield* waitForRequest()
      yield* service.close
      const pending = yield* Fiber.await(fiber)
      const late = yield* service.assert(assertion()).pipe(Effect.exit)
      for (const exit of [pending, late]) {
        expect(exit._tag).toBe("Failure")
        if (exit._tag === "Failure")
          expect(
            exit.cause.reasons.some(
              (reason) => Cause.isDieReason(reason) && reason.defect instanceof Permission.CancelledError,
            ),
          ).toBe(true)
      }
      expect(yield* service.list()).toEqual([])
      expect(yield* service.ask(assertion())).toMatchObject({ effect: "deny" })
    }),
  )

  it.effect("defects when an asked permission is declined", () =>
    Effect.gen(function* () {
      yield* setup()
      const { service, fiber, request } = yield* waitForRequest()
      yield* service.reply({ requestID: request.id, reply: "reject" })
      const exit = yield* Fiber.await(fiber)

      expect(exit._tag).toBe("Failure")
      if (exit._tag === "Failure")
        expect(
          exit.cause.reasons.some(
            (reason) => Cause.isDieReason(reason) && reason.defect instanceof Permission.DeclinedError,
          ),
        ).toBe(true)
      expect(yield* service.list()).toEqual([])
    }),
  )

  it.effect("rejects sibling requests in the same step and leaves another step's request pending", () =>
    Effect.gen(function* () {
      yield* setup()
      const service = yield* Permission.Service
      const ask = (call: string, messageID: string) =>
        service.ask(
          assertion({
            id: Permission.ID.create(`per_${call}`),
            source: { type: "tool", messageID, id: `call_${call}` },
          }),
        )
      const first = yield* ask("first", "msg_one")
      yield* ask("sibling", "msg_one")
      const other = yield* ask("other", "msg_two")
      yield* service.reply({ requestID: first.id, reply: "reject" })
      expect((yield* service.list()).map((request) => request.id)).toEqual([other.id])
    }),
  )

  it.effect("rejecting a request without a source leaves other sourceless requests pending", () =>
    Effect.gen(function* () {
      yield* setup()
      const service = yield* Permission.Service
      const first = yield* service.ask(assertion({ id: Permission.ID.create("per_first") }))
      const other = yield* service.ask(assertion({ id: Permission.ID.create("per_other") }))
      yield* service.reply({ requestID: first.id, reply: "reject" })
      expect((yield* service.list()).map((request) => request.id)).toEqual([other.id])
    }),
  )

  it.effect("stores and removes saved resources for a project", () =>
    Effect.gen(function* () {
      yield* setup()
      const service = yield* Permission.Service
      const asked = yield* Deferred.make<Permission.Request>()
      const bus = yield* Bus.Service
      const unsubscribe = yield* bus.listen((event) =>
        event.type === Permission.Event.Asked.type
          ? Deferred.succeed(asked, event.data as Permission.Request).pipe(Effect.asVoid)
          : Effect.void,
      )
      yield* Effect.addFinalizer(() => unsubscribe)
      const fiber = yield* service.assert(assertion({ save: ["src/*"] })).pipe(Effect.forkScoped)
      const request = yield* Deferred.await(asked)
      yield* service.reply({ requestID: request.id, reply: "always" })
      yield* Fiber.join(fiber)

      const { db } = yield* Database.Service
      expect(
        yield* db.select().from(PermissionTable).where(eq(PermissionTable.project_id, Project.ID.global)).all(),
      ).toMatchObject([{ action: "read", resource: "src/*" }])
      const saved = yield* PermissionSaved.Service
      const id = (yield* saved.list())[0]!.id
      expect(yield* saved.list()).toMatchObject([
        { id, projectID: Project.ID.global, action: "read", resource: "src/*" },
      ])
      yield* service.assert(assertion({ id: Permission.ID.create("per_next"), resources: ["src/next.ts"] }))
      yield* saved.remove(id)
      expect(yield* saved.list()).toEqual([])
    }),
  )

  it.effect("edits saved approvals and enforces the edited rule", () =>
    Effect.gen(function* () {
      yield* setup()
      const saved = yield* PermissionSaved.Service
      const service = yield* Permission.Service
      yield* saved.add({ projectID: Project.ID.global, action: "read", resources: ["src/*", "docs/*"] })
      const src = (yield* saved.list()).find((item) => item.resource === "src/*")

      expect(yield* saved.update({ id: src!.id, resource: "src/allowed.ts" })).toMatchObject({
        id: src!.id,
        projectID: Project.ID.global,
        action: "read",
        resource: "src/allowed.ts",
      })
      expect(
        yield* service.ask(assertion({ id: Permission.ID.create("per_allowed"), resources: ["src/allowed.ts"] })),
      ).toMatchObject({ effect: "allow" })
      expect(
        yield* service.ask(assertion({ id: Permission.ID.create("per_other"), resources: ["src/other.ts"] })),
      ).toMatchObject({ effect: "ask" })

      expect(yield* saved.update({ id: src!.id, resource: "docs/*" }).pipe(Effect.flip)).toMatchObject({
        _tag: "PermissionSaved.ConflictError",
        id: src!.id,
        resource: "docs/*",
      })
      expect(
        yield* saved.update({ id: PermissionSaved.ID.make("psv_missing"), action: "edit" }).pipe(Effect.flip),
      ).toMatchObject({ _tag: "PermissionSaved.NotFoundError" })
    }),
  )

  for (const guard of ["configured deny", "missing Session"] as const) {
    it.effect(`skips pending auto-approval after always for ${guard}`, () =>
      Effect.gen(function* () {
        yield* setup()
        yield* setup([], Session.ID.make("ses_other"))
        const agents = yield* Agent.Service
        yield* agents.transform((editor) =>
          editor.update(Agent.ID.make("reviewer"), (agent) => {
            agent.permissions = []
          }),
        )
        const selected = yield* waitForRequest({ save: ["src/*"] })
        const other = yield* waitForRequest({
          id: Permission.ID.create("per_other"),
          sessionID: Session.ID.make("ses_other"),
          agent: Agent.ID.make("reviewer"),
        })
        if (guard === "configured deny") {
          yield* agents.transform((editor) =>
            editor.update(Agent.ID.make("reviewer"), (agent) => {
              agent.permissions = [{ action: "read", resource: "*", effect: "deny" }]
            }),
          )
        }
        if (guard === "missing Session") {
          const { db } = yield* Database.Service
          yield* db.delete(SessionTable).where(eq(SessionTable.id, other.request.sessionID)).run().pipe(Effect.orDie)
        }
        yield* selected.service.reply({ requestID: selected.request.id, reply: "always" })
        yield* Fiber.join(selected.fiber)
        expect(yield* selected.service.list()).toEqual([other.request])
        expect(other.fiber.pollUnsafe()).toBeUndefined()
        yield* Fiber.interrupt(other.fiber)
        expect(yield* selected.service.list()).toEqual([])
      }),
    )
  }
})

describe("shell scanner permission impact", () => {
  // Fixed cases require matching outcomes; remaining differences are investigation snapshots, not contracts.
  // These service-level cases all have command resources; tool tests cover skipped checks and directories.
  // Outcome pairs are [legacy, native].
  for (const fixture of [
    {
      name: "timed command preserves wrapper approvals",
      shell: "bash",
      command: "time -p git status",
      approved: ["time *"],
      exact: ["time -p git status"],
      denied: "time -p git status",
      savedEffect: ["allow", "allow"],
      exactEffect: ["allow", "allow"],
      deniedEffect: ["deny", "deny"],
    },
    {
      name: "coprocess command preserves wrapper approvals",
      shell: "bash",
      command: "coproc git status",
      approved: ["coproc *"],
      exact: ["coproc git status"],
      denied: "coproc git status",
      savedEffect: ["allow", "allow"],
      exactEffect: ["allow", "allow"],
      deniedEffect: ["deny", "deny"],
    },
    {
      name: "declarations and unset",
      shell: "bash",
      command: "export X=value; unset X; git status",
      approved: ["git status *"],
      exact: ["git status"],
      denied: "export *",
      savedEffect: ["allow", "allow"],
      exactEffect: ["allow", "allow"],
      deniedEffect: ["allow", "allow"],
    },
    {
      name: "export with an approved command substitution",
      shell: "bash",
      command: "export VERSION=$(git describe --tags); npm run build",
      approved: ["git describe *", "npm run build *"],
      exact: ["git describe --tags", "npm run build"],
      denied: "export *",
      savedEffect: ["allow", "allow"],
      exactEffect: ["allow", "allow"],
      deniedEffect: ["allow", "allow"],
    },
    {
      name: "export retains checks on the command substitution",
      shell: "bash",
      command: "export VERSION=$(git describe --tags); npm run build",
      approved: ["git describe *", "npm run build *"],
      exact: ["git describe --tags", "npm run build"],
      denied: "git describe *",
      savedEffect: ["allow", "allow"],
      exactEffect: ["allow", "allow"],
      deniedEffect: ["deny", "deny"],
    },
    {
      name: "redirect after a conditional list",
      shell: "bash",
      command: "printf ok && git status > output",
      approved: ["printf *", "git status *"],
      exact: ["printf ok", "git status"],
      denied: "git status *",
      savedEffect: ["allow", "allow"],
      exactEffect: ["allow", "ask"],
      deniedEffect: ["deny", "deny"],
    },
    {
      name: "redirect after a pipeline",
      shell: "bash",
      command: "printf ok | cat < input > output",
      approved: ["printf *", "cat *"],
      exact: ["printf ok", "cat"],
      denied: "cat *",
      savedEffect: ["allow", "allow"],
      exactEffect: ["allow", "ask"],
      deniedEffect: ["deny", "deny"],
    },
    {
      name: "assignment redirect followed by a command",
      shell: "bash",
      command: "FOO=bar > output; printf done",
      approved: ["printf *"],
      exact: ["printf done"],
      denied: "FOO=bar > output",
      savedEffect: ["ask", "ask"],
      exactEffect: ["ask", "ask"],
      deniedEffect: ["deny", "deny"],
    },
    {
      name: "assignment redirect with an approved command substitution",
      shell: "bash",
      command: "VERSION=$(git describe --tags) > build/version.txt",
      approved: ["git describe *"],
      exact: ["git describe --tags"],
      denied: "VERSION=$(git describe --tags) > build/version.txt",
      savedEffect: ["ask", "ask"],
      exactEffect: ["ask", "ask"],
      deniedEffect: ["deny", "deny"],
    },
    {
      name: "substitution in a saved prefix",
      shell: "bash",
      command: "git $(printf diff) --stat",
      approved: ["git *", "printf *"],
      exact: ["git $(printf diff) --stat", "printf diff"],
      denied: "git $(printf diff) --stat",
      savedEffect: ["allow", "allow"],
      exactEffect: ["allow", "allow"],
      deniedEffect: ["deny", "deny"],
    },
    {
      name: "standalone PowerShell scriptblock caller",
      shell: "pwsh",
      command: "ForEach-Object { Write-Output value }",
      approved: ["Write-Output *"],
      exact: ["Write-Output value"],
      denied: "ForEach-Object *",
      savedEffect: ["allow", "allow"],
      exactEffect: ["allow", "allow"],
      deniedEffect: ["allow", "allow"],
    },
    {
      name: "tab-separated PowerShell command",
      shell: "pwsh",
      command: "git\tstatus; Write-Output done",
      approved: ["git status *", "Write-Output *"],
      exact: ["git status", "Write-Output done"],
      denied: "git\tstatus",
      savedEffect: ["allow", "ask"],
      exactEffect: ["allow", "ask"],
      deniedEffect: ["allow", "deny"],
    },
    {
      name: "PowerShell equals-joined argument",
      shell: "pwsh",
      command: "git --work-tree=src status",
      approved: ["git --work-tree *"],
      exact: ["git --work-tree"],
      denied: "git --work-tree",
      savedEffect: ["allow", "ask"],
      exactEffect: ["allow", "ask"],
      deniedEffect: ["deny", "allow"],
    },
    {
      name: "trailing redirect after list operator",
      shell: "bash",
      command: "true && cat > secret",
      approved: ["true *", "cat *"],
      exact: ["true", "cat"],
      denied: "* > secret*",
      savedEffect: ["allow", "allow"],
      exactEffect: ["allow", "ask"],
      deniedEffect: ["allow", "deny"],
    },
    {
      name: "commandless redirect write",
      shell: "zsh",
      command: ">> ~/.zshrc <<< 'x'",
      approved: [">> *"],
      exact: [">> ~/.zshrc <<< 'x'"],
      denied: ">> *",
      savedEffect: ["allow", "allow"],
      exactEffect: ["allow", "allow"],
      deniedEffect: ["deny", "deny"],
    },
    {
      name: "PowerShell .NET method invocation",
      shell: "pwsh",
      command: '[IO.File]::Delete("C:\\victim")',
      approved: ["[IO.File]::Delete(*"],
      exact: ['[IO.File]::Delete("C:\\victim")'],
      denied: "*Delete(*",
      savedEffect: ["allow", "allow"],
      exactEffect: ["allow", "allow"],
      deniedEffect: ["deny", "deny"],
    },
  ] as const) {
    for (const scenario of [
      { name: "no approval", saved: [], rules: [], expected: ["ask", "ask"] },
      { name: "saved wildcard", saved: ["*"], rules: [], expected: ["allow", "allow"] },
      { name: "saved command approvals", saved: fixture.approved, rules: [], expected: fixture.savedEffect },
      {
        name: "exact configured approvals",
        saved: [],
        rules: fixture.exact.map((resource): Permission.Rule => ({ action: "shell", resource, effect: "allow" })),
        expected: fixture.exactEffect,
      },
      {
        name: "exact saved approvals",
        saved: fixture.exact,
        rules: [],
        expected: fixture.exactEffect,
      },
      {
        name: "configured deny despite saved wildcard",
        saved: ["*"],
        rules: [{ action: "shell", resource: fixture.denied, effect: "deny" }] satisfies Permission.Ruleset,
        expected: fixture.deniedEffect,
      },
    ] as const) {
      it.live(`${fixture.name}: ${scenario.name}`, () =>
        Effect.gen(function* () {
          yield* setup(scenario.rules)
          const saved = yield* PermissionSaved.Service
          yield* saved.add({ projectID: Project.ID.global, action: "shell", resources: scenario.saved })
          const service = yield* Permission.Service

          const parsed = yield* ShellParse.scan(fixture.command, fixture.shell, "/project")
          expect(parsed.commands.length).toBeGreaterThan(0)
          expect(parsed.directories).toEqual([])
          const result = yield* service.ask(
            assertion({
              action: "shell",
              resources: parsed.commands.map((command) => command.resource),
              save: parsed.commands.map((command) => command.save),
            }),
          )
          expect(result.effect).toBe(scenario.expected[1])
          const pending = yield* service.list()
          expect(pending).toHaveLength(result.effect === "ask" ? 1 : 0)
          if (result.effect === "ask") {
            expect(pending[0]?.resources).toEqual(parsed.commands.map((command) => command.resource))
            expect(pending[0]?.save).toEqual(parsed.commands.map((command) => command.save))
            yield* service.reply({ requestID: result.id, reply: "once" })
            expect(yield* service.list()).toEqual([])
          }
        }),
      )
    }
  }

  // Grant/repeat rows select the granting parser; repeat columns select the parser used afterwards.
  for (const fixture of [
    {
      name: "numeric npm script prefix",
      shell: "bash",
      command: "npm run 123",
      grants: [["npm run *"], ["npm run 123 *"]],
      repeat: [
        ["allow", "allow"],
        ["allow", "allow"],
      ],
      next: "npm run build",
      nextEffect: ["allow", "ask"],
    },
    {
      name: "numeric AWS option prefix",
      shell: "bash",
      command: "aws --cli-read-timeout 60 s3 ls",
      grants: [["aws --cli-read-timeout s3 *"], ["aws --cli-read-timeout 60 *"]],
      repeat: [
        ["ask", "ask"],
        ["allow", "allow"],
      ],
      next: "aws --cli-read-timeout 60 ec2 describe-instances",
      nextEffect: ["ask", "allow"],
    },
    {
      name: "substitution prefix",
      shell: "bash",
      command: "git $(printf diff) --stat",
      grants: [
        ["git --stat *", "printf *"],
        ["git $(printf diff) *", "printf *"],
      ],
      repeat: [
        ["ask", "ask"],
        ["allow", "allow"],
      ],
      next: "git --stat",
      nextEffect: ["allow", "ask"],
    },
    {
      name: "redirect prefix",
      shell: "bash",
      command: "printf ok && git status > output",
      grants: [
        ["printf *", "git status *"],
        ["printf *", "git status *"],
      ],
      repeat: [
        ["allow", "allow"],
        ["allow", "allow"],
      ],
      next: "git status --short",
      nextEffect: ["allow", "allow"],
    },
    {
      name: "assignment redirect prefix",
      shell: "bash",
      command: "FOO=bar > output; printf done",
      grants: [["printf *"], ["FOO=bar > *", "printf *"]],
      repeat: [
        ["ask", "allow"],
        ["ask", "allow"],
      ],
      next: "FOO=bar rm -rf /",
      nextEffect: ["ask", "ask"],
    },
    {
      name: "PowerShell method prefix",
      shell: "pwsh",
      command: '[IO.File]::Delete("C:\\first")',
      grants: [["[IO.File]::Delete(*"], ["[IO.File]::Delete(*"]],
      repeat: [
        ["allow", "allow"],
        ["allow", "allow"],
      ],
      next: '[IO.File]::WriteAllText("C:\\first", "x")',
      nextEffect: ["ask", "ask"],
    },
    {
      name: "PowerShell tab prefix",
      shell: "pwsh",
      command: "git\tstatus; Write-Output done",
      grants: [["Write-Output *"], ["git\tstatus *", "Write-Output *"]],
      repeat: [
        ["allow", "ask"],
        ["allow", "allow"],
      ],
      next: "git status",
      nextEffect: ["ask", "ask"],
    },
  ] as const) {
    it.live(`${fixture.name}: always allow covers repeat execution and narrows prefix scope`, () =>
      Effect.gen(function* () {
        yield* setup()
        const service = yield* Permission.Service
        const saved = yield* PermissionSaved.Service
        const parsed = yield* ShellParse.scan(fixture.command, fixture.shell, "/project")
        const first = yield* service.ask(
          assertion({
            action: "shell",
            resources: parsed.commands.map((command) => command.resource),
            save: parsed.commands.map((command) => command.save),
          }),
        )
        expect(first.effect).toBe("ask")
        expect(yield* service.list()).toHaveLength(1)
        yield* service.reply({ requestID: first.id, reply: "always" })
        expect(yield* service.list()).toEqual([])
        expect((yield* saved.list({ projectID: Project.ID.global })).map((rule) => rule.resource).sort()).toEqual(
          [...fixture.grants[1]].sort(),
        )

        for (const command of [fixture.command, fixture.next]) {
          const parsed = yield* ShellParse.scan(command, fixture.shell, "/project")
          const result = yield* service.ask(
            assertion({
              action: "shell",
              resources: parsed.commands.map((command) => command.resource),
              save: parsed.commands.map((command) => command.save),
            }),
          )
          expect(result.effect, command).toBe(command === fixture.next ? fixture.nextEffect[1] : fixture.repeat[1]?.[1])
          if (result.effect === "ask") yield* service.reply({ requestID: result.id, reply: "once" })
          expect(yield* service.list()).toEqual([])
        }
      }),
    )
  }

  it.live("experimental.tool.auto deny requires a fresh decision and cannot be saved or auto-settled", () =>
    Effect.gen(function* () {
      yield* setup([
        { action: "*", resource: "*", effect: "allow" },
        { action: "read", resource: ".env", effect: "ask" },
      ])
      const service = yield* Permission.Service
      const saved = yield* PermissionSaved.Service
      yield* saved.add({ projectID: Project.ID.global, action: "shell", resources: ["git push *"] })
      yield* setPolicies(
        { action: "tool.use", resource: "shell:git push --force*", effect: "deny" },
        { action: "tool.use", resource: "shell:git *", effect: "allow" },
        { action: "experimental.tool.auto", resource: "shell:git push *", effect: "deny" },
        { action: "experimental.tool.auto", resource: "shell:git push --dry-run*", effect: "allow" },
      )

      // Allowed exception lifts experimental.tool.auto deny.
      expect((yield* service.ask(assertion({ action: "shell", resources: ["git push --dry-run"] }))).effect).toBe(
        "allow",
      )
      // Earlier tool.use deny is never weakened by a later experimental.tool.auto deny.
      yield* setPolicies(
        { action: "tool.use", resource: "shell:git push --force*", effect: "deny" },
        { action: "experimental.tool.auto", resource: "shell:git push *", effect: "deny" },
        { action: "experimental.tool.auto", resource: "shell:git push --dry-run*", effect: "allow" },
        { action: "tool.use", resource: "shell:git push origin*", effect: "allow" },
      )
      expect((yield* service.ask(assertion({ action: "shell", resources: ["git push --force"] }))).effect).toBe("deny")

      // Matching command forces a required ask with save stripped, ignoring saved approvals.
      const asked = yield* service.ask(
        assertion({
          id: Permission.ID.create("per_req"),
          action: "shell",
          resources: ["git push origin main"],
          save: ["git push *"],
        }),
      )
      expect(asked.effect).toBe("ask")
      const pending = yield* service.get(Permission.ID.create("per_req"))
      expect(pending?.metadata?.required).toBe(true)
      expect(pending?.save).toBeUndefined()

      // Required asks are not settled by another request's Always allow batch.
      const other = yield* service.ask(
        assertion({ id: Permission.ID.create("per_other"), action: "read", resources: [".env"], save: ["*"] }),
      )
      yield* service.reply({ requestID: other.id, reply: "always" })
      expect(yield* service.get(Permission.ID.create("per_req"))).toBeDefined()
      yield* service.reply({ requestID: asked.id, reply: "once" })

      // assertNotDenied only checks hard denies; Unattended still blocks required calls.
      yield* service.assertNotDenied(assertion({ action: "shell", resources: ["git push origin main"] }))
      const unattended = yield* service
        .ask(assertion({ action: "shell", resources: ["git push origin main"] }))
        .pipe(Effect.provideService(Permission.Unattended, [{ action: "*", resource: "*", effect: "allow" }]))
      expect(unattended.effect).toBe("deny")

      // Unanalyzable shell commands also require approval when a shell experimental.tool.auto deny exists.
      const opaque = yield* service.ask(
        assertion({
          id: Permission.ID.create("per_opaque"),
          action: "shell",
          resources: ["eval $CMD"],
          metadata: { reason: "dynamic command" },
        }),
      )
      expect(opaque.effect).toBe("ask")
      expect((yield* service.get(Permission.ID.create("per_opaque")))?.metadata?.required).toBe(true)
      yield* service.reply({ requestID: opaque.id, reply: "once" })

      // Unanalyzable shell commands also require approval when only a shell deny policy exists.
      yield* setPolicies({ action: "tool.use", resource: "shell:rm -rf *", effect: "deny" })
      const opaqueDeny = yield* service.ask(
        assertion({
          id: Permission.ID.create("per_opaque_deny"),
          action: "shell",
          resources: ["eval $CMD"],
          metadata: { reason: "dynamic command" },
        }),
      )
      expect(opaqueDeny.effect).toBe("ask")
      expect((yield* service.get(Permission.ID.create("per_opaque_deny")))?.metadata?.required).toBe(true)
      yield* service.reply({ requestID: opaqueDeny.id, reply: "once" })

      // A later broad allow lifts earlier shell denies for opaque commands too.
      yield* setPolicies(
        { action: "tool.use", resource: "shell:rm -rf *", effect: "deny" },
        { action: "tool.use", resource: "shell:*", effect: "allow" },
      )
      expect(
        (yield* service.ask(
          assertion({ action: "shell", resources: ["eval $CMD"], metadata: { reason: "dynamic command" } }),
        )).effect,
      ).toBe("allow")
    }),
  )

  it.live("experimental.permission.save deny blocks saving and saved replays without prompting allowed tools", () =>
    Effect.gen(function* () {
      yield* setup([
        { action: "*", resource: "*", effect: "allow" },
        { action: "shell", resource: "*", effect: "ask" },
        { action: "external_directory", resource: "*", effect: "ask" },
      ])
      const service = yield* Permission.Service
      const saved = yield* PermissionSaved.Service
      yield* saved.add({ projectID: Project.ID.global, action: "shell", resources: ["ls *"] })
      yield* saved.add({ projectID: Project.ID.global, action: "external_directory", resources: ["/other/*"] })
      yield* setPolicies(
        { action: "experimental.permission.save", resource: "*", effect: "deny" },
        { action: "experimental.permission.save", resource: "external_directory:*", effect: "allow" },
      )

      // Already-allowed tools stay allowed silently.
      expect((yield* service.ask(assertion({ action: "read", resources: ["src/index.ts"] }))).effect).toBe("allow")
      // Scoped allow lets external_directory keep its saved replay.
      expect(
        (yield* service.ask(assertion({ action: "external_directory", resources: ["/other/file.ts"] }))).effect,
      ).toBe("allow")
      // Denied shell ignores prior saved approval and strips save, without marking required.
      const asked = yield* service.ask(
        assertion({ id: Permission.ID.create("per_nosave"), action: "shell", resources: ["ls -la"], save: ["ls *"] }),
      )
      expect(asked.effect).toBe("ask")
      const pending = yield* service.get(Permission.ID.create("per_nosave"))
      expect(pending?.save).toBeUndefined()
      expect(pending?.metadata?.required).toBeUndefined()
      yield* service.reply({ requestID: asked.id, reply: "once" })
    }),
  )
})

describe("Permission path rules", () => {
  const posixEnv = Environment.bare()
  const runner = (opts: { machines?: boolean; id?: string; dir?: string; rules?: path.PlatformPath } = {}) => {
    const config = Config.testLayer()
    const workspaceID = opts.id ? Workspace.ID.make(opts.id) : undefined
    const driver = Environment.makeMemoryDriver()
    const env = workspaceID
      ? Environment.workspace(workspaceID, opts.rules ? { ...driver, options: { path: opts.rules } } : driver)
      : posixEnv
    const dir = AbsolutePath.make(opts.dir ?? "/project")
    const ref: Location.Ref = workspaceID ? { directory: dir, workspaceID } : { directory: dir }
    const base = [Database.node, Devices.node, PermissionSaved.node, Agent.node, Machines.node, FileAccess.node] as const
    return testEffect(
      Layer.merge(
        AppNodeBuilder.build(LayerNode.group([...base, FileWrite.node, Permission.node]), [
          Location.node.replace(Layer.succeed(Location.Service, Location.Service.of(location(ref)))),
          Environment.node.replace(Layer.succeed(Environment.Service, env)),
          Config.node.replace(config),
        ]),
        config,
      ).pipe(Layer.provide(Layer.succeed(Flag.Overrides, opts.machines === false ? "-devices" : "devices"))),
    )
  }
  const posix = runner()
  type Input = Partial<Permission.AssertInput>
  type Action = ConfigPolicy.Info["action"]
  type Decision = "allow" | "deny" | "ask"
  const rule = (action: string, resource: string, effect: Decision) => ({ action, resource, effect })
  const allowAll = rule("*", "*", "allow")
  const pol = (action: Action, resource: string, effect: "allow" | "deny" = "deny") => ({ action, resource, effect })
  const tool = (resource: string, effect: "allow" | "deny" = "deny") => pol("tool.use", resource, effect)
  const deny = (...resources: string[]) => resources.map((resource) => tool(resource))
  const check = (action: string, expected: Decision, ...resources: string[]) =>
    Effect.gen(function* () {
      const service = yield* Permission.Service
      const got = yield* Effect.forEach(resources, (r) => service.ask(assertion({ action, resources: [r] })))
      expect(got.map((r, i) => [resources[i], r.effect])).toEqual(resources.map((r) => [r, expected]))
    })
  const askOnce = (input: Input, opts?: Permission.AssertOptions) =>
    Effect.gen(function* () {
      const service = yield* Permission.Service
      const res = yield* service.ask(assertion({ id: Permission.ID.create(), ...input }), opts)
      expect(res.effect).toBe("ask")
      const pending = yield* service.get(res.id)
      yield* service.reply({ requestID: res.id, reply: "once" })
      return pending
    })
  const call = { ...toolIdentity, sessionID: Session.ID.make("ses_test"), id: Tool.CallID.make("call_path") }
  const local = ["./gpu:/work/a", "ab://secret.json", "wrk_other:C:/a", "\\secret.json", "C:/secret.json", "*", "*.env"]
  const checkBlocked = (paths: readonly string[], opts?: { read?: boolean; fallback?: "read" | "edit" }) =>
    Effect.gen(function* () {
      const access = yield* FileAccess.Service
      const write = yield* FileWrite.Service
      yield* Effect.forEach(paths, (raw) =>
        Effect.gen(function* () {
          const target = yield* access.resolve({ path: raw, kind: "file" })
          const err = yield* write.authorize(target, call).pipe(Effect.flip)
          expect(err instanceof Permission.BlockedError ? err.resources : err._tag, raw).toEqual([target.resource])
          const readErr = opts?.read ? yield* access.authorizeRead(raw, call).pipe(Effect.flip) : undefined
          if (readErr) expect(readErr._tag, raw).toBe("Permission.BlockedError")
          if (opts?.fallback && raw !== "*") yield* check(opts.fallback, "deny", target.resource)
        }),
      )
    })

  posix.effect("matches absolute and wildcard policies while keeping requests relative", () =>
    Effect.gen(function* () {
      yield* setup([rule("read", "*", "allow"), rule("edit", "*", "ask")])
      const service = yield* Permission.Service
      const saved = yield* PermissionSaved.Service
      yield* saved.add({ projectID: Project.ID.global, action: "edit", resources: ["*"] })
      yield* setPolicies(
        ...deny("read:/project/secret.json", "edit:/project/sub/*", "read:/other/secret.json", "read:*/project/wild/*"),
        pol("experimental.tool.auto", "edit:/project/auto.json"),
        pol("experimental.tool.auto", "read:*/project/auto/*"),
        pol("experimental.permission.save", "edit:/project/nosave.json"),
        pol("experimental.permission.save", "edit:../other/nosave.json", "allow"),
        pol("experimental.permission.save", "edit:/other/nosave.json"),
      )
      const blocked = yield* service.assert(assertion({ resources: ["secret.json"] })).pipe(Effect.flip)
      expect(blocked instanceof Permission.BlockedError ? blocked.resources : blocked._tag).toEqual(["secret.json"])
      yield* check("read", "deny", "../other/secret.json", "wild/key")
      yield* check("edit", "deny", "sub/secret.json")
      yield* check("read", "allow", "public.json")
      yield* check("edit", "allow", "public.json")
      const askEdit = (resource: string) => askOnce({ action: "edit", resources: [resource], save: ["*"] })
      const shape = (p: Permission.Request | undefined) => [p?.resources, p?.save, p?.metadata?.required]
      expect(shape(yield* askEdit("auto.json"))).toEqual([["auto.json"], undefined, true])
      expect((yield* askOnce({ resources: ["auto/item.txt"] }))?.resources).toEqual(["auto/item.txt"])
      expect(shape(yield* askEdit("nosave.json"))).toEqual([["nosave.json"], undefined, undefined])
      expect((yield* askEdit("../other/nosave.json"))?.save).toBeUndefined()
    }),
  )

  posix.effect("preserves last-match precedence, policy ordering, and unattended rules", () =>
    Effect.gen(function* () {
      yield* setup([
        rule("edit", "*", "deny"),
        rule("edit", "/project/plan/*", "allow"),
        rule("read", "*", "allow"),
        rule("read", "/project/secret.json", "ask"),
        rule("read", "/project/private/*", "deny"),
        rule("read", "/project/private/public.txt", "allow"),
        rule("read", "private/public.txt", "deny"),
      ])
      yield* check("edit", "allow", "plan/work.md")
      yield* check("edit", "deny", "other.md")
      yield* check("read", "deny", "private/a.txt", "private/public.txt")
      expect((yield* askOnce({ resources: ["secret.json"] }))?.resources).toEqual(["secret.json"])
      yield* setRules([rule("edit", "*", "allow")])
      yield* setPolicies(tool("edit:/project/*"), tool("edit:/project/public/*", "allow"))
      yield* check("edit", "allow", "public/ok.txt")
      yield* check("edit", "deny", "secret.json")
      const config = yield* Config.Test
      const allows = [tool("edit:secret.json", "allow"), tool("edit:/project/secret.json", "allow")]
      yield* config.setEntries([
        organizationPolicy(deny("edit:/project/*"), "Acme"),
        new Document({ type: "document", info: decodeConfig({ policies: allows }) }),
      ])
      yield* check("edit", "deny", "secret.json")
      yield* setPolicies()
      yield* setRules([rule("read", "*", "ask")])
      yield* check("read", "allow", "docs/guide.md").pipe(
        Effect.provideService(Permission.Unattended, [rule("read", "/project/docs/*", "allow")]),
      )
    }),
  )

  posix.effect("resolves against CurrentWorkingDirectory, directory override, and reply aliases", () =>
    Effect.gen(function* () {
      yield* setup([rule("read", "*", "allow"), rule("read", "/other/secret.json", "deny")])
      const service = yield* Permission.Service
      const localCwd = { absolute: AbsolutePath.make("/other"), environment: posixEnv }
      const remote = Environment.workspace(Workspace.ID.make("wrk_remote"), Environment.makeMemoryDriver())
      const open = (input: Input, opts?: Permission.AssertOptions, cwd?: Environment.Place) => {
        const eff = service.ask(assertion({ id: Permission.ID.create(), ...input }), opts)
        return cwd ? eff.pipe(Effect.provideService(Environment.CurrentWorkingDirectory, cwd)) : eff
      }
      const askSecret = (opts?: Permission.AssertOptions, cwd?: Environment.Place) =>
        Effect.map(open({ resources: ["secret.json"] }, opts, cwd), (res) => res.effect)
      expect([
        yield* askSecret(),
        yield* askSecret(undefined, localCwd),
        yield* askSecret({ directory: AbsolutePath.make("/project") }, localCwd),
        yield* askSecret(undefined, { absolute: AbsolutePath.make("/other"), environment: remote }),
      ]).toEqual(["allow", "deny", "allow", "allow"])
      yield* setRules([rule("read", "*", "ask")])
      const first = yield* open({ resources: ["a.txt"] }, undefined, localCwd)
      const second = yield* open({ resources: ["b.txt"] }, undefined, localCwd)
      const pattern = yield* open({ resources: ["*", "*.env"] }, { aliases: {} })
      expect([first.effect, second.effect, pattern.effect]).toEqual(["ask", "ask", "ask"])
      const pending = () => Effect.forEach([first, second, pattern], (r) => Effect.map(service.get(r.id), Boolean))
      const always = (resources: string[], save: string[]) =>
        Effect.flatMap(open({ resources, save }), (req) => service.reply({ requestID: req.id, reply: "always" }))
      yield* always(["c.txt"], ["/project/*"])
      expect(yield* pending()).toEqual([true, true, true])
      yield* setPolicies(pol("experimental.permission.save", "read:/other/b.txt"))
      yield* always(["/other/d.txt"], ["/other/*"])
      expect(yield* pending()).toEqual([false, true, true])
      yield* Effect.forEach([second.id, pattern.id], (requestID) => service.reply({ requestID, reply: "once" }))
    }),
  )

  posix.effect("keeps original save patterns when re-evaluating pending requests under save policies", () =>
    Effect.gen(function* () {
      yield* setup()
      const service = yield* Permission.Service
      const saved = yield* PermissionSaved.Service
      yield* saved.add({ projectID: Project.ID.global, action: "read", resources: ["*"] })
      yield* setPolicies(
        pol("experimental.permission.save", "read:*"),
        pol("experimental.permission.save", "read:/project/src/*", "allow"),
      )
      const guarded = yield* service.ask(
        assertion({ id: Permission.ID.create(), resources: ["src/index.ts"], save: ["*"] }),
      )
      expect([guarded.effect, (yield* service.get(guarded.id))?.save]).toEqual(["ask", undefined])
      const other = yield* service.ask(
        assertion({ id: Permission.ID.create(), action: "edit", resources: ["README.md"], save: ["*"] }),
      )
      yield* service.reply({ requestID: other.id, reply: "always" })
      expect((yield* service.list()).map((item) => item.id)).toEqual([guarded.id])
      yield* service.reply({ requestID: guarded.id, reply: "once" })
    }),
  )

  posix.effect("skips non-relative and cross-environment resources while resolving local POSIX paths", () =>
    Effect.gen(function* () {
      yield* setup([
        allowAll,
        rule("read", "/project/*", "deny"),
        rule("read", "gpu:*", "ask"),
        rule("edit", "*", "ask"),
        rule("shell", "/project/*", "deny"),
      ])
      yield* setPolicies(pol("experimental.permission.save", "edit:/project/*"))
      yield* check("read", "allow", "", "*", "skill://guide/ref.md", "/a", "wrk_abc:C:/a", "wrk_abc:/a", "local:/a")
      yield* check("read", "deny", "\\secret.json", "C:/secret.json", "D:secret.json", "./gpu:/work/a", "wrk_other:*")
      yield* check("read", "deny", "docs:v2/secret.ts", "wrk_other:\\a", "local:\\a")
      yield* check("shell", "allow", "secret.json")
      yield* askOnce({ resources: ["gpu:/work/a"] })
      const gpu = yield* askOnce({ action: "edit", resources: ["gpu:/work/a"], save: ["gpu:*"] })
      const wrk = yield* askOnce({ action: "edit", resources: ["wrk_abc:/workspace/a"], save: ["wrk_abc:*"] })
      expect([gpu?.save, wrk?.save]).toEqual([["gpu:*"], ["wrk_abc:*"]])
      yield* setRules([rule("read", "*", "allow"), rule("read", "gpu:*", "deny")])
      yield* check("read", "allow", "./gpu:/work/a")
    }),
  )

  runner({ machines: false }).effect("resolves local POSIX paths through FileAccess when machines is off", () =>
    Effect.gen(function* () {
      yield* setup([allowAll])
      yield* setPolicies(...deny("edit:/project/*", "read:/project/*"))
      const paths = ["gpu:/work/a", "gpu:~/a", "gpu:C:/a", "gpu:\\a", "gpu:*", "__proto__", ...local]
      yield* checkBlocked(paths, { read: true, fallback: "read" })
    }),
  )

  posix.effect("matches FileAccess targets with machines on while keeping paired machines separate", () =>
    Effect.gen(function* () {
      yield* setup([allowAll, rule("edit", "gpu:*", "ask"), rule("edit", "win:*", "ask")])
      yield* setPolicies(tool("edit:/project/*"), pol("experimental.permission.save", "edit:/project/*"))
      const access = yield* FileAccess.Service
      const machines = yield* Machines.Service
      const peers = [
        ["gpu", "linux", "/home/u", "gpu:/work/a", "gpu:*"],
        ["win", "win32", "C:\\Users\\u", "win:C:\\a", "win:*"],
      ] as const
      yield* Effect.forEach(peers, ([name, os, home, raw, save]) =>
        Effect.gen(function* () {
          const id = yield* enrollWorker(name)
          const worker = yield* makeWorker({ connect: (c) => machines.connect(id, c) }, { os, home })
          yield* worker.restore
          const target = yield* access.resolve({ path: raw, kind: "file" })
          const aliases = FileAccess.aliases([target])
          const asked = yield* askOnce({ action: "edit", resources: [target.resource], save: [save] }, { aliases })
          expect([aliases, FileAccess.always(target), asked?.save], raw).toEqual([{}, save, [save]])
        }),
      )
      yield* checkBlocked(["box:*", "wrk_other:*", ...local])
    }),
  )

  runner({ id: "wrk_sandbox" }).effect("resolves prefixed local paths inside a POSIX workspace sandbox", () =>
    Effect.gen(function* () {
      yield* setup([allowAll])
      yield* setPolicies(tool("edit:/project/*"))
      const paths = ["local:C:/a", "local:\\a", "local:*", "gpu:/work/a", "wrk_other:C:/a", "\\a", "C:/a"]
      yield* checkBlocked(paths, { fallback: "edit" })
    }),
  )

  const win = runner({ id: "wrk_win", dir: "C:\\project", rules: path.win32 })
  win.effect("matches absolute Windows rules and skips absolute or drive-relative inputs", () =>
    Effect.gen(function* () {
      yield* setup([allowAll, rule("read", "C:\\project\\ask.txt", "ask")])
      yield* setPolicies(
        ...deny("read:C:/project/secret.json", "edit:C:\\project\\sub\\*", "read:c:/OTHER/secret.json"),
        tool("read:*/project/wild/*"),
      )
      yield* check("read", "deny", "secret.json", "SECRET.JSON", "../other/secret.json", "wild/key")
      yield* check("edit", "deny", "sub/secret.json", "sub\\secret.json")
      yield* check("read", "allow", "public.json")
      expect((yield* askOnce({ resources: ["ask.txt"] }))?.resources).toEqual(["ask.txt"])
      yield* setPolicies(...deny("read:C:/project/*", "read:*/project/*"))
      yield* check("read", "allow", "\\a", "/a", "C:/a", "C:\\a", "D:secret.json", "C:secret.json")
    }),
  )
})
