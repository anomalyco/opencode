export * as ConfigCompaction from "./compaction.js"

import { Schema } from "effect"
import { NonNegativeInt, optional, PositiveInt } from "../schema.js"

export class Keep extends Schema.Class<Keep>("Config.Compaction.Keep")({
  tokens: NonNegativeInt.pipe(optional),
}) {}

/** A share of the model's window such as "20%" or "12.5%", from 1% up to but not including 100%. */
export const Percent = Schema.String.check(Schema.isPattern(/^([1-9]\d?(\.\d+)?)%$/u)).annotate({
  identifier: "Config.Compaction.Percent",
})
export type Percent = typeof Percent.Type

/**
 * Effective context window for automatic compaction: "extended" (full model window), "standard" (capped at the
 * model's standard-pricing context window), or an explicit positive token ceiling (clamped to the model's window).
 */
export const Window = Schema.Union([Schema.Literals(["standard", "extended"]), PositiveInt]).annotate({
  identifier: "Config.Compaction.Window",
})
export type Window = typeof Window.Type

export class Info extends Schema.Class<Info>("Config.Compaction")({
  auto: Schema.Boolean.pipe(optional),
  background: Schema.Boolean.pipe(optional).annotate({
    description:
      "Write the summary in the background as the session nears automatic compaction, so it does not wait for one (default: true). A summary that is never used still costs tokens.",
  }),
  keep: Keep.pipe(optional),
  buffer: Schema.Union([Percent, NonNegativeInt]).pipe(optional).annotate({
    description:
      'Room kept free below the model\'s context window before automatic compaction, as a share of the window from "1%" to "99%", such as "20%" to compact at 80% full. A token count is also accepted.',
  }),
  window: Window.pipe(optional).annotate({
    description:
      'Effective context window for automatic compaction: "extended" (default) uses the model\'s full context window, "standard" caps it at the model\'s standard-pricing window before long-context pricing tiers apply, or a positive integer token ceiling (clamped to the model\'s context window).',
  }),
}) {}
