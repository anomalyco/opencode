import { describe, expect } from "bun:test"
import fs from "fs/promises"
import path from "path"
import { Effect, Layer } from "effect"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { FileAccess } from "@opencode/core/file-access"
import { FileWrite } from "@opencode/core/file-write"
import { Location } from "@opencode/core/location"
import { Permission } from "@opencode/core/permission"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { Tool } from "@opencode/core/tool"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { location } from "./fixture/location"
import { withTempDir } from "./fixture/tmpdir"
import { it } from "./lib/effect"
import { toolIdentity } from "./lib/tool"

const sessionID = Session.ID.make("ses_links")
const agentID = Agent.ID.make("test")
const context = { ...toolIdentity, agent: agentID, sessionID, id: Tool.CallID.make("call-links") }
const allow = { action: "*", resource: "*", effect: "allow" } as const
const rule = (action: string, resource: string, effect: Permission.Rule["effect"]) => ({ action, resource, effect })

// project/plan holds links to project/locked.txt, project/locked/ and outside/, next to a real file.
const withLinks = <A, E>(
  rules: Permission.Ruleset,
  body: (
    root: string,
  ) => Effect.Effect<A, E, FileAccess.Service | FileWrite.Service | Permission.Service | Bus.Service>,
  opened = "project",
) =>
  withTempDir(({ path: root }) =>
    Effect.gen(function* () {
      yield* Effect.promise(async () => {
        await Promise.all(
          ["project/plan/ok.txt", "project/locked.txt", "project/locked/a.txt", "outside/ext.txt"].map((file) =>
            Bun.write(path.join(root, file), "keep"),
          ),
        )
        await Promise.all(
          Object.entries({
            "project/plan/file": "../locked.txt",
            "project/plan/chain": "file",
            "project/plan/dir": "../locked",
            "project/plan/new": "../locked/new.txt",
            "project/plan/out": path.join(root, "outside"),
            "project/plan/fine": "ok.txt",
            alias: "project",
          }).map(([link, target]) => fs.symlink(target, path.join(root, link))),
        )
      })
      const directory = AbsolutePath.make(path.join(root, opened))
      const layer = AppNodeBuilder.build(
        LayerNode.group([
          Database.node,
          Bus.node,
          SessionStore.node,
          Agent.node,
          Permission.node,
          FileAccess.node,
          FileWrite.node,
        ]),
        [
          Location.node.replace(
            Layer.succeed(
              Location.Service,
              Location.Service.of(location({ directory }, { projectDirectory: directory })),
            ),
          ),
          Config.node.replace(Config.testLayer()),
        ],
      )
      return yield* Effect.gen(function* () {
        const { db } = yield* Database.Service
        yield* db
          .insert(ProjectTable)
          .values({ id: Project.ID.global, worktree: directory, sandboxes: [] })
          .onConflictDoNothing()
          .run()
        yield* db
          .insert(SessionTable)
          .values({
            id: sessionID,
            project_id: Project.ID.global,
            slug: "test",
            directory,
            title: "test",
            version: "test",
            agent: agentID,
          })
          .run()
        const agents = yield* Agent.Service
        yield* agents.transform((editor) =>
          editor.update(agentID, (agent) => {
            agent.permissions = [...rules]
          }),
        )
        return yield* body(root)
      }).pipe(Effect.provide(layer))
    }),
  )

const write = (file: string) =>
  Effect.gen(function* () {
    const files = yield* FileWrite.Service
    return yield* files.write({ path: file, content: "changed" }, context).pipe(
      Effect.as("written"),
      Effect.catchTag("Permission.BlockedError", (error) => Effect.succeed(`denied ${error.permission}`)),
    )
  })
const read = (file: string) =>
  Effect.gen(function* () {
    const access = yield* FileAccess.Service
    return yield* access.authorizeRead(file, context).pipe(
      Effect.as("read"),
      Effect.catchTag("Permission.BlockedError", (error) => Effect.succeed(`denied ${error.permission}`)),
    )
  })
const text = (...parts: string[]) => Effect.promise(() => Bun.file(path.join(...parts)).text())

describe.skipIf(process.platform === "win32")("deny rules behind symlinks", () => {
  it.live("block writes through links to files, folders, chains and files that do not exist yet", () =>
    withLinks([allow, rule("edit", "locked*", "deny")], (root) =>
      Effect.gen(function* () {
        for (const file of ["plan/file", "plan/chain", "plan/dir/a.txt", "plan/dir/new.txt", "plan/new"])
          expect([file, yield* write(file)]).toEqual([file, "denied edit"])
        expect(yield* text(root, "project/locked.txt")).toBe("keep")
        expect(yield* text(root, "project/locked/a.txt")).toBe("keep")
        expect(yield* Effect.promise(() => fs.readdir(path.join(root, "project/locked")))).toEqual(["a.txt"])
        expect(yield* write("plan/fine")).toBe("written")
        expect(yield* text(root, "project/plan/ok.txt")).toBe("changed")
      }),
    ),
  )

  it.live("block reads, and access to denied external directories", () =>
    withLinks([allow, rule("read", "locked*", "deny"), rule("external_directory", "*", "deny")], () =>
      Effect.gen(function* () {
        expect(yield* read("plan/file")).toBe("denied read")
        expect(yield* read("plan/dir/a.txt")).toBe("denied read")
        expect(yield* read("plan/out/ext.txt")).toBe("denied external_directory")
        expect(yield* write("plan/out/ext.txt")).toBe("denied external_directory")
        expect(yield* read("plan/fine")).toBe("read")
      }),
    ),
  )

  it.live("leave asks to the path as written, also when nobody is present to answer", () =>
    withLinks([allow, rule("external_directory", "*", "ask"), rule("edit", "locked*", "ask")], (root) =>
      Effect.gen(function* () {
        const bus = yield* Bus.Service
        const asked: Permission.Request[] = []
        const unsubscribe = yield* bus.listen((event) =>
          Effect.sync(() => {
            if (event.type === Permission.Event.Asked.type) asked.push(event.data as Permission.Request)
          }),
        )
        yield* Effect.addFinalizer(() => unsubscribe)
        expect(yield* write("plan/file")).toBe("written")
        expect(yield* write("plan/out/ext.txt").pipe(Effect.provideService(Permission.Unattended, []))).toBe("written")
        expect(asked).toEqual([])
        expect(yield* text(root, "outside/ext.txt")).toBe("changed")
      }).pipe(Effect.scoped),
    ),
  )

  it.live("name files as the opened directory does when that directory is itself a link", () =>
    withLinks(
      [allow, rule("edit", "*", "deny"), rule("edit", "plan/*", "allow"), rule("external_directory", "*", "deny")],
      () =>
        Effect.gen(function* () {
          expect(yield* write("plan/fine")).toBe("written")
          expect(yield* write("plan/file")).toBe("denied edit")
        }),
      "alias",
    ),
  )

  it.live("do not follow the link itself when it is the thing being changed", () =>
    withLinks([allow, rule("edit", "locked*", "deny")], () =>
      Effect.gen(function* () {
        const access = yield* FileAccess.Service
        expect((yield* access.resolve({ path: "plan/file", links: "entry" })).real).toBeUndefined()
        expect((yield* access.resolve({ path: "plan/dir/a.txt", links: "entry" })).real?.resource).toBe("locked/a.txt")
      }),
    ),
  )
})
