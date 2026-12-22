export * as SessionCompaction from "./compaction.js"

import {
  AI,
  ai,
  AIError,
  type ContentPart,
  type LLMRequest,
  Message,
  type ToolEntry,
  type Usage,
} from "@opencode/ai/effect"
import type { SessionCompactionResult } from "@opencode/plugin/effect/session"
import type { SessionError } from "@opencode/schema/session-error"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Cause, Clock, Context, DateTime, Effect, Exit, Fiber, Layer, Result, Scope, Stream } from "effect"
import { Agent } from "../agent.js"
import { Bus } from "../bus.js"
import { Database } from "../database/database.js"
import { aiClient } from "../effect/app-node-platform.js"
import { Flag } from "../flag.js"
import { Job } from "../job.js"
import { Model } from "../model.js"
import { State } from "../state.js"
import { Token } from "../util/token.js"
import { SessionCompactionBackground } from "./compaction-background.js"
import { SessionCompactionSubagents } from "./compaction-subagents.js"
import type { SessionContext } from "./context.js"
import { SessionEvent } from "./event.js"
import { SessionHistory } from "./history.js"
import type { SessionMessage } from "./message.js"
import { SessionModelRequest } from "./model-request.js"
import { SessionRunnerModel } from "./runner/model.js"
import { SessionRunnerRetry } from "./runner/retry.js"
import { toLLMMessages } from "./runner/to-llm-message.js"
import { SessionRecentText } from "./recent-text.js"
import { SessionStore } from "./store.js"
import { contentFilterError, toSessionError } from "./to-session-error.js"
import { SessionUsage } from "./usage.js"

export type Settings = {
  auto: boolean
  /** Room kept free below the model's limits before compacting: a share such as "20%", or tokens. Unset keeps 15%, and at least 16k, free. */
  buffer?: number | string
  /** Tokens of recent conversation kept verbatim beside the summary. */
  keep: number
  /** Summarize in the background as the context nears the threshold, so automatic compaction can swap it in. */
  background: boolean
}

export type Editor = {
  configure: (settings: Partial<Settings>) => void
}

/** A prompt's size: `measured` is what the provider reported at the latest response, `estimated` is the text since. */
export type Estimate = { readonly measured: number; readonly estimated: number }

export type Trigger =
  /** `overflow`: the provider just rejected this context as too long. `estimate` is `estimatePrompt(context)`. */
  | { readonly reason: "auto" | "overflow"; readonly context: SessionContext.Loaded; readonly estimate?: Estimate }
  /** `inputID` is the `/compact` inbox item, whose message shows the outcome. */
  | { readonly reason: "manual"; readonly context: SessionContext.Loaded; readonly inputID: SessionMessage.ID }

export type Outcome =
  /** Only `auto` skips: the context fits, or automatic compaction is off. */
  | { readonly status: "skipped" }
  | { readonly status: "completed" }
  | { readonly status: "failed"; readonly error: SessionError.Error }

export interface Interface extends State.Transformable<Editor> {
  readonly compact: (trigger: Trigger) => Effect.Effect<Outcome>
  /**
   * Starts a background summary when the context nears the threshold. Never waits for it. Loads `context` only when
   * background summaries are on. `estimate`, when given, is `estimatePrompt` of the loaded context.
   */
  readonly precompute: <E>(
    context: Effect.Effect<SessionContext.Loaded, E>,
    estimate?: Estimate,
  ) => Effect.Effect<void, E>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/SessionCompaction") {}

/**
 * A summary fills `text`, and references the messages it keeps verbatim with `metadata.keepID`; history
 * rebuilds their text from that. A native compaction fills `native.messages` with its replacement window.
 */
type Result = {
  readonly text: string
  readonly native?: SessionMessage.Native
  readonly metadata?: Record<string, unknown>
}

type Failure = {
  readonly error: SessionError.Error
}

type Prepared = Effect.Success<ReturnType<SessionModelRequest.Interface["compaction"]>>

type Streamed = {
  readonly text: string
}

/** A summary run off the critical path: it covers only `messages`, streams no deltas, and bills into `usage`. */
type Background = {
  readonly messages: ReadonlyArray<SessionMessage.Info>
  readonly usage: (usage: SessionUsage.Recorded) => void
}

/** A background summary of everything before `keepID`, held until automatic compaction is due. */
type Precomputed = {
  readonly firstID: SessionMessage.ID | undefined
  readonly keepID: SessionMessage.ID
  /** The longest tail since `keepID` that compaction still accepts beside this summary. */
  readonly tailLimit: number
  /** Background summaries that failed since the last compaction, this one included once it has. */
  readonly failures: number
  readonly usage: SessionUsage.Recorded[]
  readonly fiber: Fiber.Fiber<Result, Failure>
}

const NOTHING_TO_COMPACT: Failure = { error: { type: "compaction.unavailable", message: "Nothing to compact yet" } }
/** Returned before any chunk is sent when a history cannot be folded; callers fall back to the single-pass request. */
const FOLD_UNAVAILABLE: Failure = {
  error: { type: "compaction.failed", message: "The history cannot be split into foldable chunks" },
}
/** Returned after at least one chunk has already been folded when no room remains; callers must fail loudly. */
const FOLD_SEED_OVERFLOW: Failure = {
  error: {
    type: "compaction.failed",
    message: "Compaction summary seed filled the model window before all chunks could be folded",
  },
}
/** After each "too long" rejection, the next attempt aims at this share of the first rejected request's size. */
const SHRINK_STEPS = [0.85, 0.7, 0.5, 0.35]
// The least of the window kept free for the last reply before compaction and for the summary itself.
const RESERVE_MIN = 16_000
/**
 * Share of the window kept free before automatic compaction. Above `RESERVE_MIN`, the margin between it and
 * `summaryRoom` absorbs a large step past the trigger, so the whole conversation still goes out unchanged and reuses
 * the cache. Single steps grew by up to ~22k tokens at p99 in real sessions.
 */
const RESERVE_SHARE = 0.15
/** A common window size, assumed for the compaction request when the model's window is unknown. */
const UNKNOWN_WINDOW = 200_000
/** A summary gets at least this much output, or the room left if less, even when the estimate margin leaves less. */
const SUMMARY_OUTPUT_FLOOR = 32_000
/**
 * How far one exchange of a summary transcript is shortened, in the order the levels apply: whole; tool outputs cut;
 * tool outputs left out and tool inputs cut; only the user's text, cut; omitted.
 */
const OUTPUTS_CLIPPED = 1
const OUTPUTS_REMOVED = 2
const USER_ONLY = 3
const OMITTED = 4
const TRANSCRIPT_LEVELS = [0, OUTPUTS_CLIPPED, OUTPUTS_REMOVED, USER_ONLY, OMITTED]
/** Characters kept, from the start and end, of a cut tool input, tool output, or user message. */
const TRANSCRIPT_CLIP = 2_000
const IMAGE_TOKEN_ESTIMATE = 1_500
const PDF_TOKEN_ESTIMATE = 2_000
// Gemini spends about 300 tokens a second on video and 32 on audio. A 1 Mbit/s video is about 167 KB of base64 a
// second, and 128 kbit/s audio about 21 KB, so each token is about 500 or 650 base64 characters. Uncompressed audio
// estimates high, which only compacts early; a request past the window fails.
const VIDEO_BASE64_PER_TOKEN = 500
const AUDIO_BASE64_PER_TOKEN = 650
/**
 * Tokens before the ceiling at which a background summary starts. Writing one takes 30–60 s, and in that time the
 * conversation grows by a few thousand tokens at the median but by 25k or more one time in twenty, when large file
 * reads arrive together. How far ahead to start depends on that growth, not on the window, so the lead is fixed.
 */
const PRECOMPUTE_LEAD = 60_000
/** Prompt caches expire this long after their last use unless the model sets `cache.ttl`. */
const CACHE_LIFETIME = 5 * 60_000
/** A background summary starts only while this much of the latest response's cache lifetime is left. */
const CACHE_MARGIN = 30_000
/**
 * The most text a swapped-in summary keeps verbatim beside it, and the tail at which a held summary is replaced, as a
 * share of the budget. Tails are usually far shorter; the limit is there for bursts of large tool inputs or pasted
 * text. At 40%, a swapped-in context stays under about two thirds of the budget even with Claude's tokenizer, so the
 * next cycle keeps room; a longer tail makes compaction summarize from scratch instead.
 */
const PRECOMPUTED_TAIL_SHARE = 0.4
/** Failed background summaries after which no new one starts until the next compaction. */
const PRECOMPUTE_MAX_FAILURES = 2

const SUMMARY_TEMPLATE = `You MUST use this format for your response (you may omit sections that aren't applicable). Do not include the <template> tags in your response.
<template>
## Objective
- [one or two brief sentences describing what the user is trying to accomplish]

## Requirements
- [constraints, preferences, requirements, and scope boundaries stated by the user, or "(none)"]

## Decisions
- [decisions already made and why, or "(none)"]

## Work State
Break the objective into smaller goals and report which are completed, which are being worked on, and which are blocked.
### Completed
- [goals that have been completed; otherwise "(none)"]

### Active
- [goals currently being worked on; otherwise "(none)"]

### Blocked
- [anything blocking progress, and why; otherwise "(none)"]

## Next Move
1. [ordered list of next actions, or "(none)"]

## Relevant Files
List the files and directories, other than the current working directory, that another agent would need to open to continue this work. Include at most 15, most important first. Do not list every file that was read or changed. Include paths outside the current working directory when relevant. If none, write "(none)".
- \`[file or directory path]\`: [brief reason it matters]

## Important Context
- [facts the next agent cannot continue without and cannot easily find on its own; or "(none)"]
</template>`

const SUMMARY_RULES = `Rules:
- Keep each section concise. Use terse, single-line bullets, not prose paragraphs or nested lists.
- Prefer short references over detailed restatement. It is fine to leave out information the next agent can recover from the code or the files listed above.
- Preserve exact file paths, symbols, commands, error strings, URLs, and identifiers.
- Carry forward only user questions or requests that remain unanswered or require further action. Do not repeat ones that newer history has answered or resolved. Preserve exact wording when carrying one forward.
- Preserve consequential workflow state, including whether changes are uncommitted, committed, pushed, under review, or merged.
- Do not mention the summary process or that context was compacted.`

/** `jobs`: the `compaction_jobs` flag, under which the checkpoint lists the session's subagents and background jobs itself. */
export const buildPrompt = (update: boolean, legacy = false, jobs = false) => {
  const shared = [
    `Summarize only what the user and the assistant said and did. Leave out instructions and setup the assistant was given rather than told by the user: repository conventions, instruction files such as AGENTS.md, and environment details like ${jobs ? "this session's ID" : "the session ID"}. The next agent receives current versions of all of these separately.`,
    SUMMARY_TEMPLATE,
    SUMMARY_RULES,
    "Do not continue the task or call tools.",
    "Return only the structured summary in the requested format. Do not include a preamble, explanation, or other commentary.",
  ]
  if (!update) {
    return [
      "You MUST summarize the conversation above into a structured summary that will be given to another agent to resume the work.",
      ...shared,
    ].join("\n\n")
  }
  return [
    "Update the existing checkpoint in the conversation above into one consolidated summary.",
    // Before #48058 (Sep 2026), summaries kept nearly everything: every file touched, per-edit changelogs,
    // restated AGENTS.md conventions, and an "Additional Context" section that grew on every update. The
    // preserve-first update prompt would carry that detail forward indefinitely, so a checkpoint from that
    // template is rewritten once at the current level of detail. The rewrite uses the new headings, so later
    // updates skip this. Remove once no session still in use has a latest checkpoint older than #48058.
    ...(legacy
      ? [
          "The existing checkpoint was written with an earlier format that recorded far more detail than this one asks for. Rewrite it at the level of detail described below rather than carrying its detail forward. Keep its requirements, decisions, and open questions; they came from earlier conversation with the user.",
        ]
      : []),
    "Newer history always takes precedence over the existing checkpoint. Preserve previous information unless newer history clearly contradicts, supersedes, resolves, or makes it stale. If something is no longer relevant to continuing the work, you may remove it.",
    "Incorporate newer requirements, decisions, progress, and context. Reconcile Work State and Next Move: move completed work out of Active, remove resolved blockers and answered questions, and preserve unresolved or pending work.",
    `Return only the updated Markdown sections. Do not reproduce the ${jobs ? "`<conversation-checkpoint>`, `<summary>`, `<recent-context>`, `<subagents>`, or `<background-work>`" : "`<conversation-checkpoint>`, `<summary>`, or `<recent-context>`"} wrapper tags from the previous checkpoint.`,
    ...shared,
  ].join("\n\n")
}

const NUDGE =
  "The previous response did not fill in the required summary template. Do not call tools. Return the summary as text using the exact section headings from the template."

/** Summaries written with the previous template carry this catch-all heading. */
const LEGACY_HEADING = "## Additional Context"

export const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const agents = yield* Agent.Service
    const bus = yield* Bus.Service
    const flags = yield* Flag.Service
    const jobs = yield* Job.Service
    const llm = yield* AI.Service
    const catalog = yield* Model.Service
    const models = yield* SessionRunnerModel.Service
    const db = (yield* Database.Service).db
    const requests = yield* SessionModelRequest.Service
    const store = yield* SessionStore.Service

    const scope = yield* Scope.Scope
    const precomputed = new Map<SessionContext.Loaded["session"]["id"], Precomputed>()

    const state = State.create<Settings, Editor>({
      name: "session-compaction",
      initial: () => ({ auto: true, keep: 15_000, background: true }),
      editor: (settings) => ({
        configure: (update) => {
          Object.assign(settings, update)
        },
      }),
    })

    /** The model that writes the summary, and the request size it aims for. */
    const selectModel = Effect.fnUntraced(function* (
      context: SessionContext.Loaded,
      buffer: Settings["buffer"],
      native: boolean,
    ) {
      const agent = native ? undefined : yield* agents.get(Agent.ID.make("compaction"))
      const model =
        (agent?.model &&
          (yield* models
            .resolve({ ...context.session, model: agent.model }, catalog.available, {
              kind: "compaction",
              agent: agent.id,
            })
            .pipe(Effect.orElseSucceed(() => undefined)))) ??
        context.model
      const ceiling = calculateCeiling(model.limit, buffer)
      // An unknown window never triggers auto compaction, but the compaction request still needs a size to aim for.
      const cap = Number.isFinite(ceiling)
        ? ceiling
        : calculateCeiling({ ...model.limit, context: UNKNOWN_WINDOW }, buffer)
      return { context: model === context.model ? context : { ...context, model }, cap }
    })

    const compact = Effect.fn("SessionCompaction.compact")(function* (trigger: Trigger): Effect.fn.Return<Outcome> {
      const settings = state.get()
      const context = trigger.context

      // Only the user compacts when automatic compaction is off, overflow included.
      if (trigger.reason !== "manual" && !settings.auto) return { status: "skipped" }
      if (
        trigger.reason === "auto" &&
        !due(context, calculateCeiling(context.model.limit, settings.buffer), trigger.estimate)
      )
        return { status: "skipped" }
      const held = precomputed.get(context.session.id)
      precomputed.delete(context.session.id)
      const native = context.model.compaction?.type === "native"
      const model = yield* selectModel(context, settings.buffer, native)
      // The provider just rejected this context, so the estimate ran low; the first attempt already aims below it.
      const budget =
        trigger.reason === "overflow"
          ? Math.min(model.cap, Math.floor(total(trigger.estimate ?? estimatePrompt(context)) * SHRINK_STEPS[0]))
          : model.cap

      const selected = model.context === context ? trigger : { ...trigger, context: model.context }
      // The runner opened the manual compaction's message when it delivered the `/compact` item. An automatic one
      // opens here, before any wait, so a background summary still being written shows as a running compaction.
      if (trigger.reason !== "manual")
        yield* bus.publish(SessionEvent.Compaction.Started, { sessionID: context.session.id, reason: "auto" })
      const swapped = held ? yield* usePrecomputed(selected, held, budget, native) : undefined
      const compaction = swapped
        ? Effect.succeed(swapped)
        : native
          ? compactNatively(selected, budget, settings.keep)
          : summarize(selected, budget, settings.keep)
      return yield* compaction.pipe(
        Effect.matchEffect({
          // A window replays only on the model it is stamped with. One a hook supplied for a summary was not written by
          // the compaction agent's model, so it belongs to the session's model.
          onSuccess: (result) => publish(result.native === undefined ? selected : trigger, result),
          onFailure: (failure) => publish(selected, failure),
        }),
      )
    })

    /**
     * Once the context is within `PRECOMPUTE_LEAD` of the ceiling, summarizes everything before the latest response
     * in the background. That is the prefix the provider just processed, so the summary request reads it from the
     * prompt cache. The summary is held, not applied: swapping it in now would rewrite the prefix and throw away the
     * cache for every step until compaction is actually due. One summary is held per Session until compaction takes
     * it, or until it fails or falls too far behind, when a newer response replaces it.
     *
     * On a small window the lead is at most half the room the cycle started with, so the summary still covers more
     * than the previous one.
     */
    const precompute = Effect.fn("SessionCompaction.precompute")(function* <E>(
      load: Effect.Effect<SessionContext.Loaded, E>,
      given?: Estimate,
    ) {
      const settings = state.get()
      if (!settings.background || !settings.auto) return
      const context = yield* load
      if (context.model.compaction?.type === "native") return
      // An unknown window has an infinite ceiling, which this never reaches. Past the ceiling it still starts: at the
      // end of a turn, the next prompt then swaps it in instead of waiting for a summary.
      const ceiling = calculateCeiling(context.model.limit, settings.buffer)
      const estimate = given ?? estimatePrompt(context)
      const first = context.messages.find((message) => hasMeasuredPrompt(message, context.model.ref))
      const cycleStart = first?.type === "assistant" && first.tokens ? promptTokens(first.tokens) : 0
      if (total(estimate) < ceiling - Math.min(PRECOMPUTE_LEAD, (ceiling - cycleStart) / 2)) return
      yield* startSummary(context)
    })

    const startSummary = Effect.fnUntraced(function* (context: SessionContext.Loaded) {
      const settings = state.get()
      const anchorIndex = context.messages.findLastIndex((message) => hasMeasuredPrompt(message, context.model.ref))
      const anchor = context.messages[anchorIndex]
      if (anchorIndex <= 0 || anchor?.type !== "assistant" || !anchor.tokens) return

      const sessionID = context.session.id
      const existing = precomputed.get(sessionID)
      const exit = existing?.fiber.pollUnsafe()
      const failed = exit !== undefined && Exit.isFailure(exit)
      const failures = (existing?.failures ?? 0) + (failed ? 1 : 0)
      if (existing) {
        const index = heldIndex(existing, context)
        if (index >= 0 && !failed && tailTokens(context, index) <= existing.tailLimit) return
        // Summarizing up to the same response again would repeat the same request.
        if (index >= 0 && (existing.keepID === anchor.id || failures >= PRECOMPUTE_MAX_FAILURES)) return
        yield* Effect.logInfo("background compaction replaced", {
          sessionID,
          keepID: existing.keepID,
          reason: index < 0 ? "history changed" : failed ? "failed" : "fell behind",
        })
        yield* Fiber.interrupt(existing.fiber)
        precomputed.delete(sessionID)
      }
      // After a model switch nothing is cached for the new model yet; wait until its first response has written it.
      if (
        anchor.model.providerID !== context.model.ref.providerID ||
        anchor.model.id !== context.model.ref.id ||
        anchor.model.variant !== context.model.ref.variant
      )
        return
      // The same once the latest response is older than the cache lifetime, as when the user comes back from a
      // break: the summary would write the whole prefix again, at the same time as the next request.
      const age = (yield* Clock.currentTimeMillis) - DateTime.toEpochMillis(anchor.time.created)
      if (age > cacheLifetime(context.model.cache?.ttl) - CACHE_MARGIN) return

      const model = yield* selectModel(context, settings.buffer, false)
      const usage: SessionUsage.Recorded[] = []
      const fiber = yield* summarize({ reason: "auto", context: model.context }, model.cap, settings.keep, {
        messages: context.messages.slice(0, anchorIndex),
        usage: (recorded) => usage.push(recorded),
      }).pipe(
        Effect.tapCause((cause) =>
          Cause.hasInterruptsOnly(cause)
            ? Effect.void
            : Effect.logWarning("background compaction failed", { sessionID, keepID: anchor.id, cause }),
        ),
        Effect.withSpan("SessionCompaction.background", {
          attributes: { "session.id": sessionID, "compaction.keep_id": anchor.id },
        }),
        Effect.forkIn(scope),
      )
      precomputed.set(sessionID, {
        firstID: context.messages[0]?.id,
        keepID: anchor.id,
        tailLimit: tailLimit(model.cap),
        failures,
        usage,
        fiber,
      })
    })

    /**
     * The held summary plus everything since it, kept verbatim, when it still describes this conversation and that
     * tail is short. Waits for a summary still being written. Undefined, after stopping the background work, when it
     * cannot be used; compaction then summarizes as usual. A summary is plain text, so it serves any model, but a
     * session that switched to native compaction compacts natively.
     */
    const usePrecomputed = Effect.fnUntraced(function* (
      trigger: Trigger,
      held: Precomputed,
      budget: number,
      native: boolean,
    ): Effect.fn.Return<Result | undefined> {
      const context = trigger.context
      const index = heldIndex(held, context)
      if (native || index < 0 || tailTokens(context, index) > tailLimit(budget)) {
        yield* Effect.logInfo("background compaction discarded", {
          sessionID: context.session.id,
          keepID: held.keepID,
          reason: native ? "native compaction" : index < 0 ? "history changed" : "tail too long",
        })
        yield* Fiber.interrupt(held.fiber)
        return undefined
      }

      const pending = held.fiber.pollUnsafe() === undefined
      const waitStarted = yield* Clock.currentTimeMillis
      const exit = yield* Fiber.await(held.fiber).pipe(Effect.onInterrupt(() => Fiber.interrupt(held.fiber)))
      yield* Effect.annotateCurrentSpan({
        "compaction.background.pending": pending,
        "compaction.background.wait_ms": (yield* Clock.currentTimeMillis) - waitStarted,
        "compaction.background.failed": Exit.isFailure(exit),
      })
      if (Exit.isFailure(exit)) return undefined
      // Background calls were billed as they finished; the compaction's message still shows what it cost.
      held.usage.forEach((usage) => addSpent(context.session.id, usage))
      return { ...exit.value, metadata: { keepID: held.keepID, ...exit.value.metadata } }
    })

    const due = (context: SessionContext.Loaded, ceiling: number, estimate?: Estimate) => {
      const messages = context.messages
      // A compaction just completed; let the runner rebuild the request from it first.
      const last = messages.at(-1)
      if (last?.type === "compaction" && last.status === "completed") return false
      // An encrypted native window estimates as nothing, so wait for a response to measure it.
      const measured = messages.findLastIndex((message) => hasMeasuredPrompt(message, context.model.ref))
      if (measured < messages.findLastIndex(SessionHistory.isNativeCompaction)) return false
      return total(estimate ?? estimatePrompt(context)) >= ceiling
    }

    /**
     *   first:  [E1 … E8][E9 E10]                  →  [S1 + "E9 E10"]
     *   again:  [S1 + "E9 E10"][E11 … E18][E19]    →  [S2 + "E19"]      S2 covers the whole current conversation
     *
     * The model is sent the whole conversation, including the tail kept beside the summary, then the summary prompt.
     * Keeping the normal request's prefix intact lets the summary reuse its prompt cache:
     *
     *   [system][S1 + "E9 E10"][E11 … E18][E19][prompt]    plus one nudge if the reply skips the template
     *
     * Later requests open with the checkpoint as one user message:
     *
     *   <conversation-checkpoint>
     *     <summary>S2</summary>
     *     <recent-context>E19</recent-context>
     *   </conversation-checkpoint>
     *   [new messages…]
     *
     * E = one exchange: a user message and the replies to it. S = a summary. [S + "…"] = one checkpoint: a summary
     * plus the newest `keep` tokens of messages, referenced by their first message and sent as text.
     */
    const summarize = Effect.fnUntraced(function* (
      trigger: Trigger,
      budget: number,
      keep: number,
      background?: Background,
    ): Effect.fn.Return<Result, Failure> {
      const context = trigger.context
      const messages = background?.messages ?? context.messages
      const split = splitConversation(messages, keep)
      if (split === undefined) return yield* Effect.fail(NOTHING_TO_COMPACT)
      // A background summary covers all of its messages; what follows them is kept when it is swapped in.
      const keepID = background ? undefined : split.keepID

      const previous = previousCompaction(messages)
      const jobs = yield* flags.enabled("compaction_jobs")
      const legacy = previous?.summary.includes(LEGACY_HEADING) ?? false
      const prompt = buildPrompt(previous !== undefined, legacy, jobs)
      const updatePrompt = buildPrompt(true, false, jobs)
      const headings = SUMMARY_TEMPLATE.split("\n").filter((line) => line.startsWith("##"))
      const filled = (text: string) => text.split("\n").some((line) => headings.includes(line.trim()))
      const prepared = yield* prepare(context, messages, budget)
      // Size the unchanged request with the number that decided to compact: the last response's count plus an
      // estimate of what came after it. Characters overstate a conversation whose old reasoning the provider drops.
      // A hook can still make this request larger than that count; the provider then rejects it and it is resent as
      // text. An overflow already proved the count low, so it keeps the character estimate.
      const measured = trigger.reason === "overflow" ? undefined : measuredPrompt({ ...context, messages })

      // Hooks saw the request without the summary prompt, so it is appended here. A reply that ignores the
      // template gets one reminder before it counts as a failure. `override` lets folded chunks ask for an update
      // of the running seed instead of a fresh summary; `emitDelta` suppresses intermediate chunk output.
      const send = (request: LLMRequest, size?: Estimate, override?: string, emitDelta = true) => {
        const instruction = override ?? prompt
        return Effect.gen(function* () {
          const prompted = fitOutput(
            { ...request, messages: [...request.messages, Message.user(instruction)] },
            context.model.limit,
            size && { ...size, estimated: size.estimated + Token.estimate(instruction) },
          )
          const reply = yield* stream(context, prompted, prepared, background, emitDelta)
          if (filled(reply.text)) return reply

          const nudged = fitOutput(
            { ...prompted, messages: [...prompted.messages, Message.user(NUDGE)] },
            context.model.limit,
            size && { ...size, estimated: size.estimated + Token.estimate(instruction) + Token.estimate(NUDGE) },
          )
          const retry = yield* stream(context, nudged, prepared, background, emitDelta)
          if (filled(retry.text)) return retry
          return yield* Effect.fail<Failure>({
            error: {
              type: "compaction.failed",
              message: retry.text.trim()
                ? "Compaction summary did not match the required template"
                : "Compaction produced no summary",
            },
          })
        })
      }

      const overhead = Token.estimate(prompt) + Token.estimate(NUDGE)
      const foldOverhead = Math.max(Token.estimate(prompt), Token.estimate(updatePrompt)) + Token.estimate(NUDGE)
      // Only foreground summaries fold: background precompute stays on the critical path's shortcut and never
      // spawns nested compactions of its own.
      const fold =
        background === undefined && keepID !== undefined
          ? () => foldChunks(trigger, prepared, budget, keepID, updatePrompt, foldOverhead, send)
          : undefined
      // Automatic compaction starts past the ceiling, so the whole conversation is sent unchanged while the window can
      // still fit the summary. Below that, the history before the tail is sent instead, as before: unchanged when it fits,
      // which still reuses the cache for that shorter prefix, and as text otherwise. Dropping exchanges to make room
      // for the tail would leave them in neither the summary nor the tail. Where 15% of the window is under
      // `RESERVE_MIN`, the ceiling equals `summaryRoom`, so automatic compaction always takes this fallback.
      const fit =
        trigger.reason === "overflow"
          ? budget
          : Math.max(budget, summaryRoom(context.model.limit, prepared.request.maxTokens))
      const result = yield* deliver(
        trigger,
        prepared,
        budget - overhead,
        send,
        {
          fit: fit - overhead,
          history: withoutTail(prepared.request, keepID),
          measured,
          // The provider just rejected this conversation, so sending it unchanged again would be rejected too.
          text: trigger.reason === "overflow",
          proactiveFold: fold,
          recover: fold
            ? (error) =>
                fold().pipe(
                  Effect.catchIf(
                    (failure) => failure.error === FOLD_UNAVAILABLE.error,
                    () => Effect.fail<Failure>({ error }),
                  ),
                )
            : undefined,
        },
        background,
      )
      if (!keepID) return result
      // A compaction hook may choose its own kept range.
      return { ...result, metadata: { keepID, ...result.metadata } }
    })

    /**
     *   endpoint:  [window]                      →  [U U][item]    the provider picks which messages to keep
     *   trigger:   [window][compaction_trigger]  →  [item]
     *                                            →  [U U][item]    we add the newest user messages within `keep`
     *
     * Later requests open with that replacement window in place of the history it covers:
     *
     *   [U U][item][new messages…]
     *
     * window = the previous compaction and everything since. item = one encrypted compaction item, which only
     * replays on the model that made it. U = a user message or automation task.
     */
    const compactNatively = Effect.fnUntraced(function* (
      trigger: Trigger,
      budget: number,
      keep: number,
    ): Effect.fn.Return<Result, Failure> {
      const context = trigger.context
      if (!context.messages.some(SessionRecentText.messageToText)) return yield* Effect.fail(NOTHING_TO_COMPACT)
      const unsupported = (message: string) =>
        Effect.fail<Failure>({ error: { type: "provider.unsupported-operation", message } })
      const prepared = yield* prepare(context, context.messages, budget, "session")

      const toResult = (window: ReadonlyArray<Message>, usage: Usage | undefined) =>
        spend(context.session.id, usage && SessionUsage.record(usage, context.model.cost)).pipe(
          Effect.as<Result>({
            text: "",
            // Plain JSON, not the schema encoder: provider metadata can hold undefined entries, which it rejects.
            native: { messages: JSON.parse(JSON.stringify(window)) },
          }),
        )

      const send = (request: LLMRequest) => {
        if (ai.canCompact(request, { mechanism: "trigger" })) {
          return Effect.gen(function* () {
            const history = yield* SessionHistory.load(db, context.session.id, "local").pipe(Effect.orDie)
            const retained = recentUserMessages(history, context.model, keep)
            const response = yield* llm
              .compact(request, { ...prepared.options, mechanism: "trigger" })
              .pipe(Effect.provideContext(prepared.context ?? Context.empty()))
            return yield* toResult([...retained, Message.assistant(response.checkpoint)], response.usage)
          })
        }
        if (ai.canCompact(request)) {
          return llm
            .compact(request, { mechanism: "endpoint", http: prepared.options.http })
            .pipe(Effect.flatMap((response) => toResult(response.replacement, response.usage)))
        }
        return unsupported(`Native compaction is not supported for ${request.model.provider}/${request.model.api.name}`)
      }

      return yield* deliver(trigger, prepared, budget, send)
    })

    /**
     * Sends the request as-is if it is estimated to fit `shrink.fit`, else `shrink.history` as-is if it fits `target`,
     * and otherwise `shrink.history` as text aimed at `target` (see `flattenAndDropOldest`). `shrink.measured`, when
     * given, sizes the unchanged request until the provider rejects it; after that it is only sent as text.
     * Limits and estimates can be wrong, so until the provider rejects something as too long, a request that cannot
     * be made to fit is sent whole: unchanged, or as text once its media has to go. A "too long" rejection means the
     * estimate ran low, so the next attempts aim at 85%, 70%, 50%, then 35% of the first rejected request's estimate,
     * each shortening the transcript again from scratch, and a rejection after those gives up. A "payload too large"
     * rejection is about bytes, which inline media almost always accounts for, so one on the unchanged request resends
     * it as text, which carries no media, without counting; one on text counts as "too long". Other provider errors
     * resend the same request under the session's retry policy. A `Failure` from `send` is a reply that cannot be
     * used, and is never retried.
     *
     * On a model with a known window, `shrink.proactiveFold` replaces a single-pass transcript that would omit older
     * exchanges with iterative chunked folding, and `shrink.recover` falls back to the same folding when an oversized
     * request cannot be reduced any further. `shrink.pinned` protects leading messages (such as a running fold seed)
     * from ever being shortened or omitted during overflow retries. Neither runs on retryable provider errors: those
     * stay on the retry policy.
     */
    const deliver = Effect.fnUntraced(function* (
      trigger: Trigger,
      prepared: Prepared,
      target: number,
      send: (request: LLMRequest, size?: Estimate) => Effect.Effect<Result, AIError | Failure>,
      shrink: {
        readonly fit: number
        readonly history: LLMRequest
        readonly measured?: Estimate
        readonly text?: boolean
        readonly pinned?: number
        readonly proactiveFold?: () => Effect.Effect<Result, Failure>
        readonly recover?: (error: SessionError.Error) => Effect.Effect<Result, Failure>
      } = {
        fit: target,
        history: prepared.request,
      },
      background?: Background,
    ): Effect.fn.Return<Result, Failure> {
      const context = trigger.context
      if (prepared.event.result) return yield* fromHook(context, prepared.event.result, background)

      const window = inputWindow(context.model.limit)
      const foldable = Number.isFinite(window) && window > 0
      const policy = yield* SessionRunnerRetry.policy(context.session.id)
      let rejections = 0
      let rejected: number | undefined
      let asText = shrink.text ?? false
      let fit = shrink.fit
      let foldAttempted = false

      while (true) {
        const measured = rejections === 0 ? shrink.measured : undefined
        const unchanged = asText
          ? undefined
          : (measured ? total(measured) : estimateRequest(prepared.request)) <= fit
            ? prepared.request
            : estimateRequest(shrink.history) <= target
              ? shrink.history
              : undefined
        const flattened = unchanged
          ? undefined
          : flattenAndDropOldest(shrink.history, context, target, shrink.pinned)
        // Option B: fold before silently dropping older exchanges from a single-pass transcript, including on overflow
        // retries. Only a pre-flight `FOLD_UNAVAILABLE` falls through; mid-fold failures propagate directly.
        if (
          unchanged === undefined &&
          !foldAttempted &&
          foldable &&
          shrink.proactiveFold &&
          flattened &&
          flattened.omitted > 0
        ) {
          foldAttempted = true
          const folded = yield* Effect.result(shrink.proactiveFold())
          if (Result.isSuccess(folded)) return folded.success
          if (folded.failure.error !== FOLD_UNAVAILABLE.error) return yield* Effect.fail(folded.failure)
        }
        const request =
          unchanged ??
          flattened?.request ??
          (rejections > 0
            ? undefined
            : asText
              ? flattenAndDropOldest(shrink.history, context, Number.POSITIVE_INFINITY, shrink.pinned)?.request
              : shrink.history)
        if (!request) {
          const error: SessionError.Error = {
            type: "compaction.failed",
            message:
              "The compaction request cannot be reduced further without losing the latest exchange or checkpoint",
          }
          const size = estimateRequest(prepared.request)
          if (!foldAttempted && foldable && shrink.recover && size > window) {
            foldAttempted = true
            return yield* shrink.recover(error)
          }
          return yield* Effect.fail<Failure>({ error })
        }

        const size = request === prepared.request ? measured : undefined
        const attempt = yield* Effect.result(send(request, size))
        if (Result.isSuccess(attempt)) return attempt.success
        const cause = attempt.failure
        if (!(cause instanceof AIError)) return yield* Effect.fail(cause)
        const error = toSessionError(cause)
        const tooLarge = cause.reason._tag === "PayloadTooLarge"

        if (
          (tooLarge || cause.reason._tag === "MediaLimit") &&
          (request === prepared.request || request === shrink.history)
        ) {
          asText = true
          continue
        }

        if (tooLarge || cause.reason._tag === "ContextOverflow") {
          const step = SHRINK_STEPS[rejections]
          if (step === undefined) {
            const size = rejected ?? estimateRequest(request)
            if (!foldAttempted && foldable && shrink.recover && size > window) {
              foldAttempted = true
              return yield* shrink.recover(error)
            }
            return yield* Effect.fail<Failure>({ error })
          }
          rejected ??= size ? total(size) : estimateRequest(request)
          // The characters can still say a rejected request fits, so the conversation or the history before the tail
          // only goes out again as text.
          if (size || request === shrink.history) asText = true
          target = Math.floor(rejected * step)
          fit = target
          rejections++
          continue
        }

        const decision = yield* policy({
          cause,
          error,
          agent: context.agent.id,
          model: context.model.ref,
          hook: prepared.retry,
          retry: cause.isRetryable,
        })
        if (!decision.retry) return yield* Effect.fail<Failure>({ error })
        yield* Effect.sleep(decision.delay)
      }
    })

    /** Shared prefix and exchange-grouping helper for `flattenAndDropOldest` and `foldChunks`. */
    const transcriptParts = (request: LLMRequest, context: SessionContext.Loaded, pinned = 0) => {
      const previous = previousCompaction(context.messages)
      const end =
        request.messages.findLastIndex(
          (message) =>
            (previous !== undefined && message.id === previous.id) ||
            message.content.some((part) => part.type === "compaction"),
        ) + 1
      const summary = previous !== undefined && !SessionHistory.isNativeCompaction(previous) ? previous : undefined
      // TODO: Read the previous summary from the hooked request once it no longer merges summary and recent into one
      // message. Until then it is rebuilt from storage, which drops a compaction hook's edits to that message.
      // `pinned > 0` means the running fold seed already subsumed any prior text checkpoint, so do not replay it.
      const baseLead =
        summary && pinned === 0
          ? toLLMMessages([{ ...summary, metadata: { ...summary.metadata, recent: "" } }], context.model.ref)
          : request.messages.slice(0, end)
      // `pinned` protects leading non-compaction messages (such as a running fold seed) from being shortened or omitted.
      const pinnedLead = pinned > 0 ? request.messages.slice(end, end + pinned) : []
      const lead = pinnedLead.length > 0 ? [...baseLead, ...pinnedLead] : baseLead
      const recent = summary && pinned === 0 ? SessionRecentText.kept(summary) : ""
      const groups = request.messages.slice(end + pinned).reduce<Message[][]>((acc, message) => {
        if (message.role === "user" || acc.length === 0) acc.push([message])
        else acc[acc.length - 1].push(message)
        return acc
      }, [])
      return { summary, lead, recent, groups }
    }

    /**
     * Summarizes a history too large for one request by folding it in order: `[chunk 1] -> seed 1`,
     * `[seed 1, chunk 2] -> seed 2`, ... Each chunk is sized dynamically from the actual remaining room after the
     * previous chunk's summary seed, and the seed is pinned inside `deliver` so overflow retries can shrink only the
     * current chunk and never silently drop prior summaries. Every chunk runs through `deliver` without `recover` or
     * `proactiveFold`, preventing recursion and inheriting the retry policy, output fitting, template check, and usage
     * accounting.
     */
    const foldChunks = (
      trigger: Trigger,
      prepared: Prepared,
      budget: number,
      keepID: SessionMessage.ID,
      updatePrompt: string,
      overhead: number,
      send: (
        request: LLMRequest,
        size?: Estimate,
        override?: string,
        emitDelta?: boolean,
      ) => Effect.Effect<Result, AIError | Failure>,
    ): Effect.Effect<Result, Failure> =>
      Effect.gen(function* () {
        const context = trigger.context
        const history = withoutTail(prepared.request, keepID)
        const { summary, lead, recent, groups } = transcriptParts(history, context)
        const base = estimateRequest({ system: history.system, tools: [], messages: lead })
        const systemTokens = estimateRequest({ system: history.system, tools: [], messages: [] })
        const room = Math.min(budget, summaryRoom(context.model.limit, prepared.request.maxTokens)) - overhead
        if (room <= base) return yield* Effect.fail(FOLD_UNAVAILABLE)

        const entries: Array<{ readonly recent?: string; readonly messages?: ReadonlyArray<Message> }> = [
          ...(recent ? [{ recent }] : []),
          ...groups
            .filter((group) => group.some((message) => flattenMessage(message, 0)))
            .map((messages) => ({ messages })),
        ]
        if (entries.length <= 1) return yield* Effect.fail(FOLD_UNAVAILABLE)

        const size = (text: string) => (text ? Token.estimate(text) + 1 : 0)
        const fitClip = (text: string, limit: number) => {
          if (size(text) <= limit) return text
          let cap = Math.max(1, limit * 3 - 64)
          for (let attempt = 0; attempt < 6; attempt++) {
            const clipped = clipTo(text, cap)
            if (size(clipped) <= limit || cap <= 1) return clipped
            cap = Math.max(1, Math.floor(((cap * limit) / Math.max(1, size(clipped))) * 0.9))
          }
          return clipTo(text, 1)
        }
        const render = (entry: (typeof entries)[number], limit: number) => {
          if (entry.recent !== undefined) return fitClip(entry.recent, limit)
          const messages = entry.messages ?? []
          let fallback = ""
          for (const level of TRANSCRIPT_LEVELS.slice(0, OMITTED)) {
            const text = messages
              .map((message) => flattenMessage(message, level))
              .filter(Boolean)
              .join("\n")
            if (!text) continue
            if (size(text) <= limit) return text
            fallback = text
          }
          return fallback ? fitClip(fallback, limit) : ""
        }

        const preparedSize = estimateRequest(prepared.request)
        let cursor = 0
        let seed: string | undefined
        let last: Result | undefined
        while (cursor < entries.length) {
          // Once chunk 1 has absorbed a prior text checkpoint into `seed`, stop replaying the stale `lead`.
          const prefix = seed !== undefined && summary !== undefined ? [] : lead
          const prefixTokens = seed !== undefined && summary !== undefined ? systemTokens : base
          const seedTokens = seed === undefined ? 0 : size(seed)
          const available = room - prefixTokens - seedTokens
          if (available <= 0) return yield* Effect.fail(seed === undefined ? FOLD_UNAVAILABLE : FOLD_SEED_OVERFLOW)

          // Reserve room for the summary seed only on the first chunk; later chunks adapt to the actual seed length.
          const chunkRoom =
            seed === undefined ? Math.max(1, available - Math.min(RESERVE_MIN, Math.floor(available / 4))) : available
          let chunk = ""
          while (cursor < entries.length) {
            const text = render(entries[cursor], chunkRoom)
            if (!text) {
              cursor++
              continue
            }
            const next = chunk ? `${chunk}\n\n${text}` : text
            if (chunk && size(next) > chunkRoom) break
            chunk = next
            cursor++
          }
          if (!chunk) {
            if (cursor >= entries.length) break
            return yield* Effect.fail(FOLD_UNAVAILABLE)
          }
          // Everything fit inside a single chunk before any fold call; let the caller stay on the single-pass path.
          if (seed === undefined && cursor >= entries.length) return yield* Effect.fail(FOLD_UNAVAILABLE)

          const isFinal = cursor >= entries.length
          const messages =
            seed === undefined ? [...prefix, Message.user(chunk)] : [...prefix, Message.user(seed), Message.user(chunk)]
          const request: LLMRequest = { ...history, tools: [], messages }
          const chunkTarget = Math.min(room, Math.max(0, estimateRequest(request)))
          // Keep `prepared.request` out of `deliver`'s unchanged check so the fold never sends the whole history.
          const fit = Math.min(chunkTarget, preparedSize - 1)
          const override = seed === undefined ? undefined : updatePrompt
          const pinned = seed === undefined ? 0 : 1
          last = yield* deliver(
            trigger,
            prepared,
            chunkTarget,
            (req, requestSize) => send(req, requestSize, override, isFinal),
            {
              fit,
              history: request,
              pinned,
            },
          )
          seed = last.text
        }
        if (!last) return yield* Effect.fail(FOLD_UNAVAILABLE)
        return last
      })

    /**
     * History that has to change is sent as text rather than as edited messages: `[previous compaction][transcript]`,
     * the conversation since that compaction as one text message. A previous summary always stays in front, while
     * its verbatim recent part becomes the oldest transcript entry; a previous native window stays exactly as the
     * provider made it. The transcript has no tool definitions, which the summary does not need and which no longer
     * share a cached prefix, and leaves out reasoning, media, and instruction updates.
     *
     * When the whole transcript does not fit, exchanges are shortened oldest first, one level at a time, until it
     * does (see `flattenMessage` for the levels): every exchange reaches a level before any reaches the next, so
     * detail is lost from the oldest history first and whole exchanges are omitted only as a last resort. The newest
     * exchange is never omitted; undefined when the transcript cannot fit even so.
     */
    const flattenAndDropOldest = (
      request: LLMRequest,
      context: SessionContext.Loaded,
      target: number,
      pinned = 0,
    ): { readonly request: LLMRequest; readonly omitted: number } | undefined => {
      const { lead, recent, groups } = transcriptParts(request, context, pinned)

      // A user message and everything after it, up to the next one, is one exchange. Each is rendered at every level
      // once, so shortening is running arithmetic over these sizes. The previous summary's recent part is already
      // shortened text: whole until it is omitted.
      const exchanges = [
        ...(recent ? [TRANSCRIPT_LEVELS.map((level) => (level === OMITTED ? "" : recent))] : []),
        ...groups
          .map((group) =>
            TRANSCRIPT_LEVELS.map((level) =>
              group
                .map((message) => flattenMessage(message, level))
                .filter(Boolean)
                .join("\n"),
            ),
          )
          .filter((renders) => renders[0]),
      ]
      if (exchanges.length === 0) return undefined
      const note = (omitted: number) =>
        omitted ? `[${omitted} older ${omitted === 1 ? "exchange" : "exchanges"} omitted]\n\n` : ""
      const size = (text: string) => (text ? Token.estimate(text) + 1 : 0)
      // Room for the longest possible note is set aside before choosing what to keep.
      const room =
        target -
        estimateRequest({ system: request.system, tools: [], messages: lead }) -
        Token.estimate(note(exchanges.length))

      const levels = exchanges.map(() => 0)
      let total = exchanges.reduce((sum, renders) => sum + size(renders[0]), 0)
      const newest = exchanges.length - 1
      for (const level of TRANSCRIPT_LEVELS.slice(1)) {
        for (let index = 0; index < exchanges.length && total > room; index++) {
          // The newest exchange is what the summary most needs; it is shortened but never left out.
          if (index === newest && !exchanges[index][level]) continue
          total += size(exchanges[index][level]) - size(exchanges[index][levels[index]])
          levels[index] = level
        }
      }
      if (total > room) return undefined

      // Includes exchanges with no user text, which are already gone at `USER_ONLY`.
      const omitted = levels.filter((level, index) => !exchanges[index][level]).length
      const text = exchanges
        .map((renders, index) => renders[levels[index]])
        .filter(Boolean)
        .join("\n\n")
      return { request: { ...request, tools: [], messages: [...lead, Message.user(note(omitted) + text)] }, omitted }
    }

    const stream = (
      context: SessionContext.Loaded,
      request: LLMRequest,
      prepared: Pick<SessionModelRequest.Prepared, "options" | "context">,
      background?: Background,
      emitDelta = true,
    ) => {
      const sessionID = context.session.id
      const unusable = (error: SessionError.Error) => Effect.fail<Failure>({ error })

      return llm.stream(request, prepared.options).pipe(
        Stream.provideContext(prepared.context ?? Context.empty()),
        Stream.runFoldEffect(
          (): Streamed => ({ text: "" }),
          (streamed, event): Effect.Effect<Streamed, AIError | Failure> => {
            if (event.type === "text-delta") {
              const next = { ...streamed, text: streamed.text + event.text }
              if (background || !emitDelta) return Effect.succeed(next)
              return bus.publish(SessionEvent.Compaction.Delta, { sessionID, text: event.text }).pipe(Effect.as(next))
            }

            if (event.type !== "finish") return Effect.succeed(streamed)
            return spend(sessionID, SessionUsage.record(event.usage, context.model.cost), background?.usage).pipe(
              Effect.andThen((): Effect.Effect<Streamed, AIError | Failure> => {
                switch (event.reason) {
                  case "unknown":
                    return Effect.fail(
                      new AIError({
                        reason: new AIError.Provider({
                          message: "The provider response ended with an unknown finish reason.",
                          problem: "incomplete-stream",
                        }),
                      }),
                    )
                  case "error":
                    return Effect.fail(
                      new AIError({
                        reason: new AIError.Provider({ message: "Compaction generation failed", problem: "unknown" }),
                      }),
                    )
                  case "length":
                    return unusable({
                      type: "compaction.failed",
                      message: "Compaction summary reached the output token limit",
                    })
                  case "content-filter":
                    return unusable(contentFilterError("Compaction summary was blocked by the provider", event.detail))
                  default:
                    return Effect.succeed(streamed)
                }
              }),
            )
          },
        ),
      )
    }

    /**
     * The conversation as the runner would send it, after request hooks.
     *
     * The output limit leaves room for `budget`, the most `deliver` sends. The request prepared here can be larger
     * when the conversation overshot the threshold, and is only shrunk to fit after hooks have seen it, so sizing the
     * output to it would leave next to no room. A prompt the estimate undersells is rejected and shrunk like any
     * other.
     */
    const prepare = (
      context: SessionContext.Loaded,
      messages: ReadonlyArray<SessionMessage.Info>,
      budget: number,
      webSocket?: "session",
    ) => {
      const base = transcript(context, messages)
      return requests.compaction({
        session: context.session,
        agent: context.agent.id,
        model: context.model,
        tools: context.tools,
        system: base.system,
        messages: base.messages,
        webSocket,
        inputTokens: { measured: budget, estimated: 0 },
      })
    }

    /** A request hook supplied the summary itself, so no model call happens. */
    const fromHook = (context: SessionContext.Loaded, supplied: SessionCompactionResult, background?: Background) => {
      const usage = supplied.tokens && {
        tokens: supplied.tokens,
        cost: SessionUsage.calculateCost(context.model.cost, supplied.tokens),
      }
      return spend(context.session.id, usage, background?.usage).pipe(
        Effect.as<Result>({
          text: supplied.summary,
          native: supplied.native,
          metadata: supplied.metadata,
        }),
      )
    }

    /**
     * Each model call is billed as soon as it finishes, so failed and interrupted compactions are billed too. The
     * compaction's message shows the total across all of its calls. A session never runs two compactions at once;
     * a background summary keeps its own total until a compaction takes it.
     */
    const spent = new Map<SessionContext.Loaded["session"]["id"], SessionUsage.Recorded>()
    const addSpent = (sessionID: SessionContext.Loaded["session"]["id"], usage: SessionUsage.Recorded) => {
      const total = spent.get(sessionID)
      spent.set(sessionID, total ? SessionUsage.add(total, usage) : usage)
    }
    const spend = (
      sessionID: SessionContext.Loaded["session"]["id"],
      usage: SessionUsage.Recorded | undefined,
      record = (recorded: SessionUsage.Recorded) => addSpent(sessionID, recorded),
    ) =>
      Effect.gen(function* () {
        if (!usage) return
        record(usage)
        yield* bus.publish(SessionEvent.UsageRecorded, { sessionID, source: "compaction", ...usage })
      })

    const publish = Effect.fnUntraced(function* (
      trigger: Trigger,
      outcome: Result | Failure,
    ): Effect.fn.Return<Outcome> {
      const context = trigger.context
      const sessionID = context.session.id
      const reason = trigger.reason === "manual" ? "manual" : "auto"
      const usage = spent.get(sessionID)

      if ("error" in outcome) {
        yield* bus.publish(SessionEvent.Compaction.Failed, {
          sessionID,
          reason,
          inputID: trigger.reason === "manual" ? trigger.inputID : undefined,
          error: outcome.error,
          ...usage,
        })
        return { status: "failed", error: outcome.error }
      }

      // Read when the compaction lands, not when its summary was written: a background summary may predate them.
      const lists = (yield* flags.enabled("compaction_jobs"))
        ? {
            subagents: yield* SessionCompactionSubagents.collect(store, jobs, sessionID),
            background: yield* SessionCompactionBackground.collect(jobs, sessionID),
          }
        : {}
      const listed = Object.fromEntries(Object.entries(lists).filter(([, items]) => items.length > 0))
      const metadata = Object.keys(listed).length > 0 ? { ...listed, ...outcome.metadata } : outcome.metadata

      yield* bus.publish(
        SessionEvent.Compaction.Ended,
        {
          sessionID,
          reason,
          model: context.model.ref,
          credentialID: context.model.credentialID,
          native: outcome.native,
          text: outcome.text,
          ...usage,
        },
        { metadata },
      )
      return { status: "completed" }
    })

    return Service.of({
      transform: state.transform,
      reload: state.reload,
      // A manual compaction settles through its `/compact` inbox item, which the runner owns.
      compact: (trigger) =>
        compact(trigger).pipe(
          Effect.onInterrupt(() =>
            trigger.reason === "manual"
              ? Effect.void
              : publish(trigger, { error: { type: "compaction.interrupted", message: "Compaction was interrupted" } }),
          ),
          Effect.ensuring(Effect.sync(() => spent.delete(trigger.context.session.id))),
        ),
      precompute,
    })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [
    Agent.node,
    Bus.node,
    Database.node,
    Flag.node,
    Job.node,
    aiClient,
    Model.node,
    SessionModelRequest.node,
    SessionRunnerModel.node,
    SessionStore.node,
  ],
})

/**
 * Where the messages kept beside a held summary start, or -1 when the summary no longer describes this
 * conversation: a compaction or revert since replaced its start.
 */
const heldIndex = (held: Precomputed, context: SessionContext.Loaded) => {
  if (held.firstID !== context.messages[0]?.id) return -1
  return context.messages.findIndex((message) => message.id === held.keepID)
}

/** Estimated text a swapped-in summary keeps verbatim: every message from `index` on. */
const tailTokens = (context: SessionContext.Loaded, index: number) =>
  Token.estimate(context.messages.slice(index).map(SessionRecentText.messageToText).filter(Boolean).join("\n\n"))

const tailLimit = (budget: number) => Math.floor(budget * PRECOMPUTED_TAIL_SHARE)

export const promptTokens = (tokens: { input: number; cache: { read: number; write: number } }) =>
  tokens.input + tokens.cache.read + tokens.cache.write

const DURATION_UNITS = { ms: 1, s: 1_000, m: 60_000, h: 3_600_000, d: 86_400_000 }

/** Milliseconds a prompt cache entry lives, from a `cache.ttl` such as "5m" or "1h". */
const cacheLifetime = (ttl: string | undefined) => {
  const match = ttl?.match(/^(\d+)(ms|s|m|h|d)$/)
  return match ? Number(match[1]) * DURATION_UNITS[match[2] as keyof typeof DURATION_UNITS] : CACHE_LIFETIME
}

/** History loads from the latest completed compaction, so a previous one is always the first message. */
const previousCompaction = (messages: ReadonlyArray<SessionMessage.Info>) => {
  const [first] = messages
  return first?.type === "compaction" && first.status === "completed" ? first : undefined
}

const transcript = (context: SessionContext.Loaded, messages: ReadonlyArray<SessionMessage.Info>) =>
  SessionModelRequest.baseTranscript({
    agent: context.agent.info,
    model: context.model,
    tools: context.tools,
    initial: context.initial,
    messages,
    attachmentPaths: context.attachmentPaths,
  })

/**
 * The newest messages within `keep` tokens, from `keepID` on, are kept verbatim beside the summary.
 * Undefined when there is nothing to compact.
 */
const splitConversation = (messages: ReadonlyArray<SessionMessage.Info>, keep: number) => {
  const entries = messages.flatMap((message) => {
    const text = SessionRecentText.messageToText(message)
    return text ? [{ message, text }] : []
  })
  if (entries.length === 0) return undefined

  const first = entries[recentStart(entries, keep, previousCompaction(messages))]
  return {
    keepID: first?.message.id,
  }
}

/** The request without the retained tail, which starts at the message with ID `from`. */
const withoutTail = (request: LLMRequest, from: SessionMessage.ID | undefined) => {
  const index = from === undefined ? -1 : request.messages.findIndex((message) => message.id === from)
  if (index < 0) return request
  return { ...request, messages: request.messages.slice(0, index) }
}

const isTaskInput = (message: SessionMessage.Info) =>
  message.type === "user" || (message.type === "synthetic" && message.metadata?.source === "automation")

const recentStart = (
  entries: ReadonlyArray<{ readonly message: SessionMessage.Info; readonly text: string }>,
  keep: number,
  previous: SessionMessage.CompactionCompleted | undefined,
) => {
  // The tail is sent as text and each message carries its own tool calls and results, so it can start at any
  // message. One token more per message covers the separator between them and rounding, so the joined text stays
  // within `keep`. A newest message larger than `keep` on its own is summarized with the rest.
  const start = oldestToDrop(entries, (entry) => Token.estimate(entry.text) + 1, keep)
  if (start > 0) return start

  // Everything fits. Keep only the latest exchange rather than duplicating the whole conversation beside the summary.
  const latestInput = entries.findLastIndex((entry) => isTaskInput(entry.message))
  if (latestInput > 0) return latestInput

  // One exchange, nothing older. Summarize it all and keep nothing, unless a previous summary already
  // kept recent text, in which case keep everything and summarize only the summary before it.
  return previous && SessionRecentText.kept(previous) ? 0 : entries.length
}

const oldestToDrop = <T>(items: ReadonlyArray<T>, size: (item: T) => number, budget: number) => {
  let total = 0
  let start = items.length
  while (start > 0) {
    const next = total + size(items[start - 1])
    if (next > budget) break
    total = next
    start--
  }
  return start
}

/** One request message as transcript lines at a shortening level. Empty for what that level leaves out. */
const flattenMessage = (message: Message, level: number) => {
  if (message.role === "system" || level === OMITTED) return ""
  if (level >= USER_ONLY && message.role !== "user") return ""
  return message.content
    .flatMap((part) => {
      if (part.type === "text") {
        if (!part.text) return []
        const text = level >= USER_ONLY ? clip(part.text) : part.text
        return [`[${message.role === "user" ? "User" : "Assistant"}]: ${text}`]
      }
      if (level >= USER_ONLY) return []
      if (part.type === "media") return [`[${part.media.mediaType} omitted]`]
      if (part.type === "tool-call") {
        const input = JSON.stringify(part.input) ?? ""
        return [`[Assistant tool call]: ${part.name}(${level >= OUTPUTS_REMOVED ? clip(input) : input})`]
      }
      if (part.type !== "tool-result") return []
      const result = part.result
      const label = result.type === "error" ? "Tool error" : "Tool result"
      if (level >= OUTPUTS_REMOVED) return [`[${label} omitted]`]
      const output =
        result.type === "content"
          ? SessionRecentText.serializeToolContent(result.value)
          : typeof result.value === "string"
            ? result.value
            : (JSON.stringify(result.value) ?? "")
      return [`[${label}]: ${level >= OUTPUTS_CLIPPED ? clip(output) : output}`]
    })
    .join("\n")
}

/** `value` cut to `TRANSCRIPT_CLIP` characters from its start and end, never splitting a surrogate pair. */
const clip = (value: string) => {
  if (value.length <= TRANSCRIPT_CLIP) return value
  const chars = Array.from(value)
  if (chars.length <= TRANSCRIPT_CLIP) return value
  const half = TRANSCRIPT_CLIP / 2
  const omitted = chars.length - TRANSCRIPT_CLIP
  return `${chars.slice(0, half).join("")}\n[… ${omitted} characters omitted …]\n${chars.slice(-half).join("")}`
}

/** `value` cut to at most `chars` code points from its start and end, never splitting a surrogate pair. */
const clipTo = (value: string, chars: number) => {
  if (chars <= 0) return ""
  const codepoints = Array.from(value)
  if (codepoints.length <= chars) return value
  if (chars === 1) return codepoints[0]
  const half = Math.floor(chars / 2)
  const omitted = codepoints.length - half * 2
  const clipped = `${codepoints.slice(0, half).join("")}\n[… ${omitted} characters omitted …]\n${codepoints.slice(-half).join("")}`
  return clipped.length < value.length ? clipped : value
}

/** Keep whole user messages and automation tasks within the token budget, excluding other synthetic context. */
export const recentUserMessages = (
  messages: ReadonlyArray<SessionMessage.Info>,
  model: Pick<SessionContext.Loaded["model"], "ref" | "capabilities" | "model">,
  keep: number,
) => {
  const users = messages.filter(isTaskInput).map((message) => ({ ...message, skills: undefined }))
  const sendable = SessionModelRequest.boundMedia(
    SessionModelRequest.unsupportedParts(
      toLLMMessages(users, model.ref),
      model.capabilities,
      model.model.provider,
      model.model.api.name,
    ),
  )
  return sendable.slice(oldestToDrop(sendable, estimateMessage, keep))
}

const total = (estimate: Estimate) => estimate.measured + estimate.estimated

export const estimateContext = (context: SessionContext.Loaded) => total(estimatePrompt(context))

/** The size of the prompt `context` sends. */
export const estimatePrompt = (context: SessionContext.Loaded): Estimate => {
  const anchorIndex = context.messages.findLastIndex((message) => hasMeasuredPrompt(message, context.model.ref))
  const anchor = context.messages[anchorIndex]
  const base = transcript(context, context.messages.slice(Math.max(0, anchorIndex)))
  // TODO: Pass compaction history the runner has already shaped. This and `recentUserMessages` repeat the
  // runner's unsupported-media and image-budget passes; here the image budget only sees images since the anchor,
  // so image-heavy sessions can estimate high.
  const sent = SessionModelRequest.boundMedia(
    SessionModelRequest.unsupportedParts(
      base.messages,
      context.model.capabilities,
      context.model.model.provider,
      context.model.model.api.name,
    ),
  )
  // The anchor's usage covers its own output, but not its local tool results, which the provider never saw.
  const unmeasured = sent.filter((message) => message.role !== "assistant" || message.id !== anchor?.id)

  if (anchor?.type !== "assistant" || !anchor.tokens)
    return {
      measured: 0,
      estimated: estimateRequest({ system: base.system, tools: context.tools.definitions, messages: unmeasured }),
    }

  const tokens = anchor.tokens
  return {
    measured: tokens.input + tokens.cache.read + tokens.cache.write + tokens.output + tokens.reasoning,
    estimated: unmeasured.reduce((sum, message) => sum + estimateMessage(message), 0),
  }
}

/**
 * The largest request the model takes while leaving room for its reply: `RESERVE_SHARE` of the window, or
 * `RESERVE_MIN` when that is more. A summary request that must be shrunk is aimed at the same size. A window too small
 * to give up `RESERVE_MIN` keeps `RESERVE_SHARE`.
 */
export const calculateCeiling = (limit: SessionContext.Loaded["model"]["limit"], buffer: Settings["buffer"]) => {
  // With no window at all, only a provider rejection can limit the request.
  const window = inputWindow(limit)
  if (window <= 0) return Number.POSITIVE_INFINITY
  const tokens = typeof buffer === "string" ? Math.round((window * Number.parseFloat(buffer)) / 100) : buffer
  // A buffer that leaves no room, such as one set for a larger model, is ignored.
  if (tokens !== undefined && tokens < window) return window - tokens
  return window - Math.max(Math.floor(window * RESERVE_SHARE), window >= 2 * RESERVE_MIN ? RESERVE_MIN : 0)
}

/**
 * The largest summary request that leaves `RESERVE_MIN` of the window for the summary, or less when the request
 * cannot generate that much. Zero for an unknown window.
 */
const summaryRoom = (limit: SessionContext.Loaded["model"]["limit"], output = RESERVE_MIN) =>
  Math.max(0, inputWindow(limit) - Math.min(RESERVE_MIN, output))

/**
 * The largest prompt the model takes, or 0 when unknown. Unknown limits are reported as 0, and an unknown input limit
 * falls back to the context window. The context window also holds the reply, so an input limit above it, as some
 * catalogs and config overrides report, cannot be used in full.
 */
export const inputWindow = (limit: SessionContext.Loaded["model"]["limit"]) =>
  limit.input && limit.context ? Math.min(limit.input, limit.context) : limit.input || limit.context

/**
 * Another provider's count may describe a native window this model cannot replay. History then holds the original
 * messages that window stood for, which the count leaves out, so only the current provider's counts are trusted.
 */
const hasMeasuredPrompt = (message: SessionMessage.Info, model: SessionContext.Loaded["model"]["ref"]) =>
  message.type === "assistant" &&
  message.model.providerID === model.providerID &&
  !message.error &&
  message.tokens !== undefined &&
  promptTokens(message.tokens) > 0

/** The prompt size, only while the model, variant and agent that were measured still match; they shape the request. */
const measuredPrompt = (context: SessionContext.Loaded) => {
  const anchor = context.messages.findLast((message) => hasMeasuredPrompt(message, context.model.ref))
  if (
    anchor?.type !== "assistant" ||
    anchor.model.id !== context.model.ref.id ||
    anchor.model.variant !== context.model.ref.variant ||
    anchor.agent !== context.agent.id
  )
    return undefined
  return estimatePrompt(context)
}

/**
 * `prepare` sizes the output limit for a request of `budget` tokens, but `deliver` can send a larger one when it
 * cannot shrink the conversation further. Lower the limit to the room the request being sent leaves in the window,
 * so the input and the requested output never exceed the window by our own estimate.
 *
 * The limit leaves the same margin for a low estimate that primary requests do. `deliver` aims at about 90% of the
 * window, so that margin alone would cut a summary near its target to the minimum; there it still gets up to
 * `SUMMARY_OUTPUT_FLOOR` of the room left without the margin.
 */
const fitOutput = (request: LLMRequest, limit: SessionContext.Loaded["model"]["limit"], size?: Estimate) => {
  const current = request.maxTokens
  if (current === undefined) return request
  const input = size ?? { measured: 0, estimated: estimateRequest(request) }
  const maxTokens = Math.min(
    current,
    Math.max(
      SessionModelRequest.outputLimit(limit, input),
      Math.min(SUMMARY_OUTPUT_FLOOR, SessionModelRequest.outputLimit(limit, { measured: total(input), estimated: 0 })),
    ),
  )
  if (maxTokens === current) return request
  return { ...request, maxTokens }
}

const estimateRequest = (request: Pick<LLMRequest, "system" | "tools" | "messages">) =>
  request.system.reduce((sum, part) => sum + Token.estimate(part.text), 0) +
  request.tools.reduce((sum, tool) => sum + estimateTool(tool), 0) +
  request.messages.reduce((sum, message) => sum + estimateMessage(message), 0)

/** Only what providers receive; `metadata` and `native` stay local. */
const estimateTool = (tool: ToolEntry): number => {
  if (tool.type === "tool") return Token.estimate(tool.name + tool.description + JSON.stringify(tool.inputSchema))
  return (
    Token.estimate(tool.name + (tool.description ?? "")) +
    tool.tools.reduce((sum, entry) => sum + estimateTool(entry), 0)
  )
}

const estimateMessage = (message: Message) => message.content.reduce((sum, part) => sum + estimatePart(part), 0)

export const estimatePart = (part: ContentPart): number => {
  // An encrypted native compaction has no locally measurable size.
  if (part.type === "compaction") return Token.estimate(part.text ?? "")
  if (part.type === "effort") return 0
  if (part.type === "text" || part.type === "reasoning") return Token.estimate(part.text)
  if (part.type === "media") return estimateMedia(part.media.mediaType, SessionModelRequest.mediaBytes(part.media))
  if (part.type === "tool-call") return Token.estimate(part.name + (JSON.stringify(part.input) ?? ""))

  if (part.result.type === "content")
    return part.result.value.reduce(
      (sum, content) =>
        sum +
        (content.type === "text" ? Token.estimate(content.text) : estimateMedia(content.mime, content.uri.length)),
      0,
    )
  const value = part.result.value
  return Token.estimate(typeof value === "string" ? value : (JSON.stringify(value) ?? ""))
}

// Audio and video are counted by their size; a video costs at least what one frame, an image, does.
export const estimateMedia = (mime: string, base64Length: number) => {
  const type = mime.toLowerCase()
  if (type.startsWith("image/")) return IMAGE_TOKEN_ESTIMATE
  if (type === "application/pdf") return PDF_TOKEN_ESTIMATE
  if (type.startsWith("video/")) return Math.max(IMAGE_TOKEN_ESTIMATE, Math.ceil(base64Length / VIDEO_BASE64_PER_TOKEN))
  if (type.startsWith("audio/")) return Math.ceil(base64Length / AUDIO_BASE64_PER_TOKEN)
  return 0
}
