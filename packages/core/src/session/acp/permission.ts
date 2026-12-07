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
import { fetchURL } from "../../tool/plugin/webfetch.js"
import { SessionStore } from "../store.js"
import type { ToolPermission } from "./tool.js"

/**
 * Evaluates ACP permission requests emitted by the agent using OpenCode's native permission policy
 * (rules, external-directory approvals, and saved "always" answers). Operations that the agent executes
 * without requesting client permission remain governed by the agent's own permission and sandbox settings.
 */
export const make = Effect.gen(function* () {
  const permission = yield* Permission.Service
  const access = yield* FileAccess.Service
  const environment = yield* Environment.Service
  const select = yield* ShellSelect.Service
  const agents = yield* Agent.Service
  const store = yield* SessionStore.Service

  /** Fails when OpenCode rejects the request. */
  return Effect.fn("SessionAcpPermission.authorize")(function* (
    request: ToolPermission,
    tool: ToolCallUpdate,
    backendID: string,
    context: FileAccess.Invocation,
    cwd: string,
  ) {
    const metadata = { [backendID]: true, title: tool.title, input: tool.rawInput }
    const base = { absolute: AbsolutePath.make(cwd), environment }
    const assert = (input: Omit<Permission.AssertInput, "sessionID" | "agent" | "source">) =>
      permission.assert({ ...input, ...Permission.invocation(context) }, { notifyOnInterrupt: true })

    if (request.action === "webfetch") {
      const url = yield* Effect.try({ try: () => fetchURL(request.url).href, catch: (error) => error })
      // Respect rules written for either the submitted URL or the parsed request target.
      const written = request.url.trim().split("#")[0]
      yield* assert({
        action: "webfetch",
        resources: written === url ? [url] : [written, url],
        save: Permission.site(url),
        metadata: { ...metadata, url },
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

    const targets = yield* Effect.forEach(request.paths, (path) =>
      access.resolve({ path, base, kind: request.action === "edit" ? "file" : undefined }),
    )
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
