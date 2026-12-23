export * as ClaudeIntegration from "./integration.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { Effect, Stream, SubscriptionRef } from "effect"
import { Integration } from "../../../integration.js"
import { ClaudeStatus } from "./claude/status.js"
import { ClaudeProvider } from "./provider.js"

export const METHOD_ID = "claude-login"

export const register = Effect.fn("ClaudeIntegration.register")(function* (
  ctx: Context,
  status: ClaudeStatus.Interface,
) {
  const integrations = yield* Integration.Service
  const integrationID = Integration.ID.make(ClaudeProvider.ID)
  let configDir = yield* status.configDir()
  yield* ctx.event.subscribe({ types: ["provider.updated"] }).pipe(
    Stream.runForEach(() =>
      Effect.gen(function* () {
        const next = yield* status.configDir()
        if (next === configDir) return
        configDir = next
        yield* integrations.reload()
      }),
    ),
    Effect.forkScoped({ startImmediately: true }),
  )
  yield* integrations.transform((editor) => {
    editor.update(integrationID, (integration) => {
      integration.name = "Claude Agent"
      if (configDir)
        integration.metadata = {
          ...integration.metadata,
          configDir,
          shell: process.platform === "win32" ? "powershell" : "posix",
        }
    })
    editor.method.update({
      integrationID,
      method: {
        id: Integration.MethodID.make(METHOD_ID),
        type: "external",
        label: "Claude Agent",
        form: [{ type: "string", key: "credentialID", hidden: true, minLength: 1 }],
      },
      check: status.check,
    })
  })

  yield* SubscriptionRef.changes(status.state).pipe(
    Stream.runForEach((state) =>
      Effect.gen(function* () {
        if (state.type === "checking") return
        const connection = yield* ctx.integration.connection.active(ClaudeProvider.ID)
        if (!connection) return
        if (state.credentialID && (connection.type !== "credential" || connection.id !== state.credentialID)) return
        yield* ctx.integration.connection.status({
          integrationID: ClaudeProvider.ID,
          connection,
          status: ClaudeStatus.problem(state),
        })
      }),
    ),
    Effect.forkScoped,
  )

  // Compare the actual switch with the verified login. Reactivating the same account emits no switch.
  yield* ctx.event.subscribe({ types: ["credential.switched"] }).pipe(
    Stream.filter((event) => String(event.data.integrationID) === ClaudeProvider.ID),
    Stream.runForEach((event) =>
      Effect.gen(function* () {
        const id = event.data.credentialID
        if (!id) return yield* SubscriptionRef.set(status.state, { type: "checking" })
        const state = yield* SubscriptionRef.get(status.state)
        if (state.type === "ready" && state.credentialID === id) return
        yield* status.refresh(id)
      }),
    ),
    Effect.forkScoped({ startImmediately: true }),
  )
})
