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
  // Why: skill adherence is an additive global policy next to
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
}) {}
