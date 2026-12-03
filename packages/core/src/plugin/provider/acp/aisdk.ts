export * as AcpAISDK from "./aisdk.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { SessionID } from "@opencode/schema/session-id"
import { Effect } from "effect"
import { Agent } from "../../../agent.js"
import { HiveHarness } from "../../../hive/harness.js"
import type { Hive } from "@opencode/schema/hive"
import { AcpConnection } from "./connection.js"
import { AcpLanguageModel } from "./language-model.js"
import { AcpMcp } from "./mcp.js"
import { AcpPermission } from "./permission.js"
import { AcpProvider } from "./provider.js"
import type { AcpSessions } from "./sessions.js"

const REPROBE_MS = 5_000

export const register = Effect.fn("AcpAISDK.register")(function* (
  ctx: Context,
  harnesses: HiveHarness.Interface,
  sessions: AcpSessions.Interface,
  subagent: AcpMcp.Dispatch,
) {
  const agents = yield* Agent.Service
  const context = yield* Effect.context<never>()
  const run = Effect.runPromiseWith(context)

  // Probing starts a process, so a burst of failing prompts probes once.
  const probed = { at: 0 }
  const reprobe = Effect.suspend(() => {
    if (Date.now() - probed.at < REPROBE_MS) return harnesses.list()
    probed.at = Date.now()
    return harnesses.refresh()
  })

  const prepare = Effect.fn("AcpAISDK.prepare")(function* (providerID: string, call: AcpLanguageModel.Call) {
    const find = (list: ReadonlyArray<Hive.Harness>) => list.find((item) => item.providerID === providerID && item.found)
    const cached = find(yield* harnesses.list())
    // The cached sign-in state may be stale (the user may have signed in since), so a signed-out harness is probed again.
    const harness = cached?.signedIn === false ? find(yield* reprobe) : cached
    if (!harness) return yield* Effect.die(new Error(`ACP harness not found for provider ${providerID}`))
    if (harness.signedIn === false) return yield* Effect.die(new AcpConnection.AuthRequired(harness.problem ?? "Not signed in"))
    const command = yield* Effect.promise(() => HiveHarness.locate(harness.command))
    if (!command) return yield* Effect.die(new Error(`${harness.command} is no longer installed`))
    const agent = call.agentID === undefined ? undefined : yield* agents.resolve(call.agentID)
    const orchestrator = agent !== undefined && agent.id.startsWith("hive/") && agent.mode === "primary"
    return { target: { id: harness.id, command, args: harness.args }, orchestrator, permissions: agent?.permissions }
  })

  yield* ctx.aisdk.hook("sdk", (evt) =>
    Effect.sync(() => {
      if (evt.package !== AcpProvider.PACKAGE) return
      const providerID: string = evt.model.providerID
      const dependencies: AcpLanguageModel.Dependencies = {
        run: async (call, signal) => {
          const { target, orchestrator, permissions } = await run(prepare(providerID, call), { signal })
          const sessionID = call.sessionID
          return sessions
            .run(
            {
              target,
              sessionID,
              directory: ctx.location.directory,
              model: call.modelID,
              system: call.system,
              text: call.text,
              carryover: call.carryover,
              permissions,
              bridge: orchestrator && sessionID ? () => AcpMcp.serve(sessionID, subagent) : undefined,
              emit: call.emit,
              decide: (request) =>
                AcpPermission.decide(request, async (mapped) => {
                  if (sessionID === undefined) return false
                  return run(
                    ctx.permission
                      .assert({
                        sessionID: SessionID.make(sessionID),
                        ...(call.agentID === undefined ? {} : { agent: Agent.ID.make(call.agentID) }),
                        ...mapped,
                      })
                      .pipe(
                        Effect.as(true),
                        Effect.catch(() => Effect.succeed(false)),
                      ),
                    { signal },
                  )
                }),
            },
            signal,
            )
            .catch((error: unknown) => {
              // The harness may have been signed in when it was probed and signed out since.
              if (AcpConnection.isAuthError(error)) {
                probed.at = Date.now()
                void run(harnesses.refresh()).catch(() => undefined)
              }
              throw error
            })
        },
      }
      evt.sdk = { languageModel: (modelID: string) => new AcpLanguageModel.Model(providerID, modelID, dependencies) }
    }),
  )
})
