import { Message } from "@opencode/ai/effect"
import { define } from "@opencode/plugin/effect/plugin"
import type { SessionRequest } from "@opencode/plugin/effect/session"
import { Clock, Effect, Option, Schema, Stream } from "effect"
import { Model } from "../model.js"
import { Provider } from "../provider.js"
import { ProviderPackages } from "../provider-packages.js"
import { Session } from "../session.js"
import { SessionMessage } from "../session/message.js"
import { Variant } from "../variant.js"

// Persistent mode is a session instruction, so turning it on or off reaches the model as a durable, in-order update.
const PERSISTENT_KEY = "openai.persistent-mode"
const PERSISTENT_INSTRUCTIONS = `<persistent_mode>
Persistent mode is active until a later update disables it. Follow the user's goals through to a verified result. Respect explicit time limits, scope, pauses and stop requests.
Before finishing, consider what you would do if the user said "keep going". If another in-scope step would materially improve or verify the result, do it now. Try another approach when blocked. Share progress on long tasks. Finish when the goal is met or you need the user's help; do not invent busywork.
</persistent_mode>`

// HACK: Persistent mode's deadline and clock are recorded as hidden synthetic messages, then rewritten to developer
// messages on the way out. A proper mechanism replaces this later this week; do not copy it.
const PERSISTENT_REMINDER = "openai.persistent-reminder"
// OpenAI's turn budget for gpt-6.3-astra, minus its pointer to a clock tool opencode doesn't have.
const PERSISTENT_BUDGET = `# Instructions

Be extremely persistent. Use your 24-hour time budget fully to produce the best answer you can. Keep improving and verifying your work before submitting your final answer.

Before ending your turn, ask yourself what you would do next if the user simply replied “keep going.” If that would meaningfully improve, complete, or verify the requested result and is within scope, do it now and reassess.

You will be given a deadline to complete your task. Make sure to be as thorough as possible within that time budget.`
const PERSISTENT_BUDGET_MS = 86_400_000
const PERSISTENT_RENEWAL_MS = 43_200_000
const PERSISTENT_CLOCK_MS = 1_000
const PersistentReminder = Schema.Struct({
  clock: Schema.Number,
  budget: Schema.optionalKey(Schema.Struct({ deadline: Schema.Number, renewed: Schema.Number })),
})
const decodeReminder = Schema.decodeUnknownOption(PersistentReminder)

const utc = (at: number) => `${new Date(at).toISOString().slice(0, 19).replace("T", " ")} UTC`

export const PersistentPlugin = define({
  id: "opencode.provider.openai.persistent-reminders",
  effect: Effect.fn(function* (ctx) {
    // Older catalogs predate API-specific effort support. Keep the original OpenAI picker until they refresh.
    yield* ctx.model.transform((models) => {
      for (const model of models.list(Provider.ID.openai)) {
        if ((model.modelID ?? model.id) !== "gpt-6.3-astra" || model.variants.some((v) => v.id === "persistent"))
          continue
        const specifier = model.package ?? models.provider.get(model.providerID)?.provider.package
        if (ProviderPackages.get(specifier)?.api === "chat-completions") continue
        models.update(model.providerID, model.id, (draft) => {
          draft.variants.push(Variant.persistent())
        })
      }
    })

    const models = yield* Model.Service
    const isPersistent = Effect.fnUntraced(function* (ref: Model.Ref | undefined) {
      if (ref?.variant !== "persistent") return false
      if (ref.providerID === Provider.ID.openai) return true
      const model = yield* models.get(ref.providerID, ref.id)
      return model?.variants.some((v) => v.id === ref.variant && v.settings?.reasoningEffort === "disabled") ?? false
    })

    // A session without its own model runs its agent's, so the agent decides then.
    const syncPersistent = (sessionID: Session.ID) =>
      Effect.gen(function* () {
        const session = yield* ctx.session.get({ sessionID })
        // The default agent comes first.
        const agents = session.model ? [] : (yield* ctx.agent.list()).data
        const agent = session.agent === undefined ? agents[0] : agents.find((item) => item.id === session.agent)
        const active = yield* isPersistent(session.model ?? agent?.model)
        const entries = yield* ctx.session.instructions.entry.list({ sessionID })
        const present = entries.some((entry) => entry.key === PERSISTENT_KEY)
        if (active && !present)
          yield* ctx.session.instructions.entry.put({ sessionID, key: PERSISTENT_KEY, value: PERSISTENT_INSTRUCTIONS })
        if (!active && present) yield* ctx.session.instructions.entry.remove({ sessionID, key: PERSISTENT_KEY })
      }).pipe(Effect.catchCause((cause) => Effect.logWarning("failed to sync Persistent mode", { sessionID, cause })))
    // A prompt is admitted before its step reads instructions, so the first Persistent step already sees them.
    yield* ctx.session.hook("prompt", (event) => syncPersistent(event.sessionID))
    // Switching mid-turn applies from the next step.
    yield* ctx.event.subscribe({ types: ["session.model.selected", "session.agent.selected"] }).pipe(
      Stream.runForEach((event) => syncPersistent(event.data.sessionID)),
      Effect.forkScoped({ startImmediately: true }),
    )

    // HACK: core's own session service, until plugins can read history (planned with this hack's replacement). Every
    // reminder carries the state after it, so the newest one survives compaction, restarts and reloads.
    const sessions = yield* Session.Service
    const reminderOf = (message: SessionMessage.Info) =>
      message.type === "synthetic" ? decodeReminder(message.metadata?.[PERSISTENT_REMINDER]) : Option.none()
    const lastReminder = Effect.fn("Persistent.last")(function* (sessionID: Session.ID, pages: number) {
      let cursor: SessionMessage.ID | undefined
      for (let page = 0; page < pages; page++) {
        const messages = yield* sessions.messages({
          sessionID,
          type: "synthetic",
          order: "desc",
          limit: 20,
          cursor: cursor === undefined ? undefined : { id: cursor, direction: "next" },
        })
        const found = Option.firstSomeOf(messages.map(reminderOf))
        if (Option.isSome(found) || messages.length < 20) return Option.getOrUndefined(found)
        cursor = messages.at(-1)?.id
      }
      return undefined
    })
    yield* ctx.session.hook("experimental.step", (event) =>
      Effect.gen(function* () {
        const remind = (texts: ReadonlyArray<string>, state: typeof PersistentReminder.Type) =>
          texts.forEach((text) => event.messages.push({ text, metadata: { [PERSISTENT_REMINDER]: state } }))
        const entries = yield* ctx.session.instructions.entry.list({ sessionID: event.sessionID })
        const active =
          entries.some((entry) => entry.key === PERSISTENT_KEY) &&
          !(yield* ctx.session.get({ sessionID: event.sessionID })).parentID
        if (!active) {
          // Persistent steps each leave a reminder, so a live budget is among the newest synthetic messages.
          const last = yield* lastReminder(event.sessionID, 1)
          if (last?.budget)
            remind(["The previous reasoning budget and deadline no longer apply."], { clock: last.clock })
          return
        }
        // The newest reminder in the window since the last compaction is the session's newest one.
        const window = yield* sessions.context(event.sessionID)
        const shown = Option.getOrUndefined(Option.firstSomeOf(window.toReversed().map(reminderOf)))
        const last = shown ?? (yield* lastReminder(event.sessionID, Number.POSITIVE_INFINITY))
        const now = yield* Clock.currentTimeMillis
        // Nothing happened since the last reminders, as when a control or a move takes over the boundary: no new turn.
        const idle = window.length > 0 && Option.isSome(reminderOf(window[window.length - 1]))
        const budget = event.first && !idle ? undefined : last?.budget
        const renew = budget === undefined || now - budget.renewed >= PERSISTENT_RENEWAL_MS
        const renewed = renew ? now : budget.renewed
        const deadline = renew ? now + PERSISTENT_BUDGET_MS : budget.deadline
        // A compacted window no longer shows the budget, even while its deadline carries on.
        const full = budget === undefined || shown?.budget === undefined
        const tick = full || shown === undefined || now - shown.clock >= PERSISTENT_CLOCK_MS
        remind(
          [
            ...(full
              ? [
                  `<developer_instructions>${PERSISTENT_BUDGET}</developer_instructions>\n\nThe task deadline is ${utc(deadline)}.`,
                ]
              : renew
                ? [
                    `<developer_instructions>The task deadline is ${utc(deadline)}. This replaces the previous task deadline.</developer_instructions>`,
                  ]
                : []),
            ...(tick ? [`<current_time_reminder>It is ${utc(now)}.</current_time_reminder>`] : []),
          ],
          { clock: tick ? now : (shown?.clock ?? now), budget: { deadline, renewed } },
        )
      }).pipe(
        Effect.catchCause((cause) =>
          Effect.logWarning("failed to remind Persistent mode", { sessionID: event.sessionID, cause }),
        ),
      ),
    )
    const asDeveloper = (event: SessionRequest) =>
      Effect.sync(() => {
        if (!event.messages.some((message) => message.metadata?.[PERSISTENT_REMINDER] !== undefined)) return
        event.messages = event.messages.map((message) =>
          message.metadata?.[PERSISTENT_REMINDER] === undefined
            ? message
            : Message.make({
                id: message.id,
                role: "system",
                content: message.content.flatMap((part) => (part.type === "text" ? [part] : [])),
              }),
        )
      })
    for (const name of ["context", "compaction", "generate"] as const) yield* ctx.session.hook(name, asDeveloper)
  }),
})
