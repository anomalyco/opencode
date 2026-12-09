export * as ClaudeIntegration from "./integration.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { Effect, Equal, Stream, SubscriptionRef } from "effect"
import { Credential } from "../../../credential.js"
import { Integration } from "../../../integration.js"
import type { IntegrationConnection } from "../../../integration/connection.js"
import { storedCredential } from "../credential-settings.js"
import { ProviderRefresh } from "../refresh.js"
import { ClaudeProbe } from "./claude/probe.js"
import type { ClaudeStatus } from "./claude/status.js"
import { ClaudeProvider } from "./provider.js"

export const METHOD_ID = "claude-login"

// Claude Agent is one of Anthropic's login methods, next to the API key. `source` is Anthropic's active connection
// while that is the Claude Code login, and the plugin leaves Anthropic alone while it is not.
type Connection = Effect.Success<ReturnType<Context["integration"]["connection"]["active"]>>
export type Login = { source: Extract<Connection, { type: "credential" }> | undefined }

const active = Effect.fn("ClaudeIntegration.active")(function* (ctx: Context) {
  const stored = yield* storedCredential(ctx, ClaudeProvider.ID)
  if (stored.connection?.type !== "credential") return undefined
  if (stored.credential?.type !== "external" || stored.credential.methodID !== METHOD_ID) return undefined
  return stored.connection
})

// The login method only records that the user chose Claude Code. The login itself belongs to `claude`, and the plugin
// never sees a token (specs/v2/claude-agent-provider.md, "Login").
export const register = Effect.fn("ClaudeIntegration.register")(function* (
  ctx: Context,
  status: ClaudeStatus.Interface,
) {
  const integrations = yield* Integration.Service
  const credentials = yield* Credential.Service
  const login: Login = { source: yield* active(ctx) }
  yield* integrations.transform((editor) => {
    editor.method.update({
      integrationID: Integration.ID.make(ClaudeProvider.ID),
      method: { id: Integration.MethodID.make(METHOD_ID), type: "external", label: "Claude Agent" },
      check: Effect.gen(function* () {
        yield* status.refresh()
        const found = problem(yield* SubscriptionRef.get(status.state))
        if (found) return yield* Effect.fail(new Error(found.message))
      }),
    })
  })

  yield* SubscriptionRef.changes(status.state).pipe(
    Stream.runForEach((state) =>
      Effect.gen(function* () {
        if (state.type === "checking") return
        if (!login.source) return
        yield* ctx.integration.connection.status({
          integrationID: ClaudeProvider.ID,
          connection: login.source,
          status: problem(state),
        })
      }),
    ),
    Effect.forkScoped,
  )

  yield* ProviderRefresh.onSwitch(
    ClaudeProvider.ID,
    Effect.gen(function* () {
      const previous = login.source
      login.source = yield* active(ctx)
      if (!Equal.equals(previous, login.source)) yield* Effect.andThen(ctx.provider.reload(), ctx.websearch.reload())
      // Every login is the same `claude`, so connecting again replaces the earlier ones.
      const current = login.source
      if (current)
        yield* Effect.forEach(
          (yield* credentials.list(Integration.ID.make(ClaudeProvider.ID))).filter(
            (entry) => entry.id !== current.id && entry.value.type === "external" && entry.value.methodID === METHOD_ID,
          ),
          (entry) => credentials.remove(entry.id),
          { discard: true },
        )
      // Check again when the user connects. opencode keeps a problem per connection, so a new connection starts with
      // none, and the user may have just run `claude auth login`.
      if (current) yield* status.refresh()
    }),
  )
  return login
})

function problem(state: ClaudeStatus.State): IntegrationConnection.Status | undefined {
  if (state.type === "missing")
    return {
      status: "needs_auth",
      message: "Claude Code is not installed. Install it, then run `claude auth login`.",
      url: "https://code.claude.com/docs/en/setup",
    }
  // The message already says what went wrong with Claude Code.
  if (state.type === "failed") return { status: "needs_auth", message: state.message }
  if (state.type === "ready" && !ClaudeProbe.isLoggedIn(state.probe.account))
    return { status: "needs_auth", message: ClaudeProbe.loginMessage(state.configDir) }
  return undefined
}
