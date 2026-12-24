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
 * One context-size class: for a model window up to `context` input tokens, automatic compaction
 * triggers at `percent` of that window.
 *
 * WHY (pQp): one fixed share fits no model fleet - a multi-million window can run at a low share
 * before the context is expensive, while a small window needs a high share to use what it has.
 * Classes let one configuration group models by window size instead of repeating a rule per model.
 */
export class Threshold extends Schema.Class<Threshold>("Config.Compaction.Threshold")({
  // WHY (pQp): a share only means something for a positive window; 0 would silently disable the
  // class and a negative size is nonsense. Both fail with the field path instead of falling through.
  context: PositiveInt,
  percent: Percent,
}) {}

export const SkillMode = Schema.Literals(["off", "big", "custom"]).annotate({
  identifier: "Config.Compaction.SkillMode",
})

export const SkillID = Schema.String.check(Schema.isNonEmpty()).annotate({
  identifier: "Config.Compaction.SkillID",
})

export class SkillWarn extends Schema.Class<SkillWarn>("Config.Compaction.SkillWarn")({
  notice: PositiveInt,
  strong: PositiveInt,
  stop: PositiveInt,
}) {}

export class SkillSettings extends Schema.Class<SkillSettings>("Config.Compaction.SkillSettings")({
  mode: SkillMode,
  custom: Schema.Struct({ include: Schema.Array(SkillID).check(Schema.isNonEmpty()) }).pipe(optional),
  big: Schema.Struct({ followup: Schema.Boolean }).pipe(optional),
  warn: SkillWarn.pipe(optional),
  agents: Schema.Record(Schema.String, Schema.Boolean).pipe(optional),
}) {}

export class Info extends Schema.Class<Info>("Config.Compaction")({
  // WHY (pQp/Skill-Adherence-Plan.md §04): skill adherence is an additive global policy next to
  // the trigger settings; `off` (the default when absent) keeps the original compaction behavior.
  skills: SkillSettings.pipe(optional),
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
  // WHY (pQp): the trigger share depends on the window size - a large window can run at a much
  // lower share before the context is expensive, a small one needs a high share to use what it has.
  // The list is unordered on purpose: the smallest class that covers the window wins.
  thresholds: Schema.Array(Threshold).pipe(optional).annotate({
    description:
      'Context-size classes for automatic compaction, such as [{ "context": 250000, "percent": "80%" }, { "context": 500000, "percent": "50%" }]. The smallest class whose context covers the model window applies; above the last class the last one applies. A per-model percentage or token threshold takes precedence.',
  }),
}) {}
