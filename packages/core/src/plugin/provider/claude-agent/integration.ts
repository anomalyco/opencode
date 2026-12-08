export * as ClaudeIntegration from "./integration.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { Effect, Equal, Stream, SubscriptionRef } from "effect"
import type { IntegrationConnection } from "../../../integration/connection.js"
import { storedCredential } from "../credential-settings.js"
import { ProviderRefresh } from "../refresh.js"
import { ClaudeProbe } from "./claude/probe.js"
import type { ClaudeStatus } from "./claude/status.js"
import { ClaudeProvider } from "./provider.js"

export const METHOD_ID = "claude-login"

type Connection = Effect.Success<ReturnType<Context["integration"]["connection"]["active"]>>

// Claude Agent is one of Anthropic's login methods, next to the API key. `source` is Anthropic's active connection
// while that is the Claude Code login, and the plugin leaves Anthropic alone while it is not.
export type Login = Effect.Success<ReturnType<typeof login>>

export const active = Effect.fn("ClaudeIntegration.active")(function* (ctx: Context) {
  const stored = yield* storedCredential(ctx, ClaudeProvider.ID)
  if (stored.credential?.type !== "external" || stored.credential.methodID !== METHOD_ID) return undefined
  return stored.connection
})

export const login = Effect.fn("ClaudeIntegration.login")(function* (ctx: Context) {
  const state: { source: Connection } = { source: yield* active(ctx) }
  const load = Effect.fn("ClaudeIntegration.load")(function* () {
    const previous = state.source
    state.source = yield* active(ctx)
    return !Equal.equals(previous, state.source)
  })
  return {
    get source() {
      return state.source
    },
    load,
  }
})

// The login method only records that the user chose Claude Code. The login itself belongs to `claude`, and the plugin
// never sees a token (specs/v2/claude-agent-provider.md, "Login").
export const register = Effect.fn("ClaudeIntegration.register")(function* (
  ctx: Context,
  status: ClaudeStatus.Interface,
  login: Login,
) {
  yield* ctx.integration.transform((editor) => {
    editor.method.update({
      integrationID: ClaudeProvider.ID,
      method: { id: METHOD_ID, type: "external", label: "Claude Agent (claude auth login)" },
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

  // Check again when the user connects. opencode keeps a problem per connection, so a new connection starts with
  // none, and the user may have just run `claude auth login`.
  yield* ProviderRefresh.onSwitch(
    ClaudeProvider.ID,
    Effect.gen(function* () {
      if (yield* login.load()) yield* ctx.provider.reload()
      if (login.source) yield* status.refresh()
    }),
  )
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
