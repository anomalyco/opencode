export * as SessionAcpPermission from "./permission.js"

import type { ToolCallUpdate } from "@agentclientprotocol/sdk"
import { Array, Effect } from "effect"
import { Agent } from "../../agent.js"
import { Environment } from "../../environment/index.js"
import { FileAccess } from "../../file-access.js"
import { Permission } from "../../permission.js"
import { ShellPermissions } from "../../shell/permissions.js"
import { ShellSelect } from "../../shell/select.js"
import { AbsolutePath } from "../../schema.js"
import { SessionStore } from "../store.js"
import { permissionRequest } from "./output.js"

/**
 * Evaluates ACP permission requests emitted by Antigravity using OpenCode's native permission policy
 * (rules, external-directory approvals, and saved "always" answers). Operations that Antigravity executes
 * without requesting client permission remain governed by Antigravity's own permission and sandbox settings.
 */
export const make = Effect.gen(function* () {
  const permission = yield* Permission.Service
  const access = yield* FileAccess.Service
  const environment = yield* Environment.Service
  const select = yield* ShellSelect.Service
  const agents = yield* Agent.Service
  const store = yield* SessionStore.Service

  /** Fails when OpenCode rejects the request; "unsupported" when it maps to no OpenCode permission. */
  return Effect.fn("SessionAcpPermission.authorize")(function* (
    tool: ToolCallUpdate,
    context: FileAccess.Invocation,
    cwd: string,
  ) {
    const request = permissionRequest(tool, cwd)
    if (!request) {
      yield* Effect.logWarning("ACP permission request has no OpenCode permission and was rejected", {
        kind: tool.kind,
        title: tool.title,
      })
      return "unsupported" as const
    }
    const metadata = { antigravity: true, title: tool.title, input: tool.rawInput }
    const base = { absolute: AbsolutePath.make(cwd), environment }
    const assert = (input: Omit<Permission.AssertInput, "sessionID" | "agent" | "source">) =>
      permission.assert({ ...input, ...Permission.invocation(context) }, { notifyOnInterrupt: true })

    if (request.action === "webfetch") {
      yield* assert({
        action: "webfetch",
        resources: [request.url],
        save: Permission.site(request.url),
        metadata: { ...metadata, url: request.url },
      })
      return true
    }

    if (request.action === "shell") {
      const target = yield* access.resolve({ path: request.cwd ?? ".", base, kind: "directory" })
      const requests = yield* ShellPermissions.requests(access, {
        command: request.command,
        program: yield* select.resolve({ priority: "compat" }),
        target,
        policy: Effect.gen(function* () {
          const session = yield* store.get(context.sessionID)
          const agent = yield* agents.resolve(context.agent)
          return Permission.Policy.fromRules(agent?.permissions ?? [], session?.permissions ?? [])
        }),
      })
      yield* Effect.forEach(
        requests,
        (item) => assert({ ...item, metadata: { ...("metadata" in item ? item.metadata : {}), ...metadata } }),
        {
          discard: true,
        },
      )
      return true
    }

    const targets = yield* Effect.forEach(request.paths, (path) => access.resolve({ path, base, kind: "file" }))
    yield* access.authorizeExternal(targets, context, metadata, { notifyOnInterrupt: true })
    yield* assert({
      action: request.action,
      resources: targets.map((target) => target.resource),
      save: Array.dedupe(targets.map(FileAccess.always)),
      metadata: request.action === "edit" && request.files.length ? { ...metadata, files: request.files } : metadata,
    })
    return true
  })
})
