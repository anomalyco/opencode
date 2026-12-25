export * as SessionSkillAdherence from "./skill-adherence.js"

import { isRecord } from "@opencode/util/record"
import { Token } from "../util/token.js"

/**
 * Why: pure contract of skill adherence after compaction.
 * Kept free of Effect/Database so config normalization, the runner and deterministic tests share one
 * definition. Backend decisions never fall back to prompt phrasing.
 */
export type Mode = "off" | "big" | "custom"
export type Warn = { readonly notice: number; readonly strong: number; readonly stop: number }
export type Settings = {
  readonly mode: Mode
  readonly include?: ReadonlyArray<string>
  readonly followup: boolean
  readonly warn: Warn
  readonly agents?: Readonly<Record<string, boolean>>
}
export type LoadedSkill = { readonly id: string; readonly name: string; readonly text: string }
export type Level = "none" | "notice" | "strong" | "stop" | "ceiling"
export type Measurement = {
  readonly skillTokens: number
  readonly baseTokens: number
  readonly total: number
  readonly share: number
  readonly ceiling: number
  readonly level: Level
  readonly inject: boolean
}
export type DecodeResult = { readonly ok: true; readonly value: Settings } | { readonly ok: false; readonly path: string[] }

export const DEFAULT_WARN: Warn = { notice: 10, strong: 25, stop: 50 }

/** WHY: invalid ordering would make a louder warning unreachable; reject instead of silently clamping. */
export const validWarn = (warn: Warn): boolean =>
  Number.isInteger(warn.notice) &&
  Number.isInteger(warn.strong) &&
  Number.isInteger(warn.stop) &&
  warn.notice >= 1 &&
  warn.notice < warn.strong &&
  warn.strong < warn.stop &&
  warn.stop <= 100

/** WHY: config is the single source of truth (Sebastian); no per-skill frontmatter is read. */
export const decode = (input: unknown): DecodeResult => {
  const root = ["compaction", "skills"]
  if (input === undefined) return { ok: true, value: { mode: "off", followup: true, warn: DEFAULT_WARN } }
  if (!isRecord(input) || input.mode !== "off" && input.mode !== "big" && input.mode !== "custom")
    return { ok: false, path: input === undefined ? root : [...root, "mode"] }

  const mode: Mode = input.mode
  let include: ReadonlyArray<string> | undefined
  if (mode === "custom") {
    if (!Array.isArray(input.custom) && (!isRecord(input.custom) || !Array.isArray(input.custom.include)))
      return { ok: false, path: [...root, "custom", "include"] }
    const raw: unknown = Array.isArray(input.custom) ? input.custom : (input.custom as Record<string, unknown>).include
    if (!Array.isArray(raw) || raw.length === 0 || !raw.every((item) => typeof item === "string" && item.length > 0))
      return { ok: false, path: [...root, "custom", "include"] }
    include = raw as ReadonlyArray<string>
  }

  const warn = input.warn === undefined ? DEFAULT_WARN : (input.warn as Warn)
  if (!validWarn(warn)) return { ok: false, path: [...root, "warn"] }

  let agents: Readonly<Record<string, boolean>> | undefined
  if (input.agents !== undefined) {
    if (!isRecord(input.agents) || !Object.values(input.agents).every((v) => typeof v === "boolean"))
      return { ok: false, path: [...root, "agents"] }
    agents = input.agents as Readonly<Record<string, boolean>>
  }
  return { ok: true, value: { mode, include, followup: true, warn, agents } }
}

/** WHY: an unknown include ID is a load error (C3), never silently ignored. */
export const validateInclude = (
  settings: Settings,
  known: ReadonlyArray<string>,
): { readonly ok: true } | { readonly ok: false; readonly unknown: ReadonlyArray<string>; readonly path: string[] } => {
  if (settings.mode !== "custom") return { ok: true }
  const available = new Set(known)
  const unknown = [...new Set((settings.include ?? []).filter((id) => !available.has(id)))]
  return unknown.length === 0
    ? { ok: true }
    : { ok: false, unknown, path: ["compaction", "skills", "custom", "include"] }
}

/** WHY (C6): subagents are driven by a parent agent and default to off; an explicit agent entry wins. */
export const agentEnabled = (settings: Settings, agent: { readonly id: string; readonly mode: string }) => {
  if (settings.mode === "off") return false
  const explicit = settings.agents?.[agent.id]
  return explicit !== undefined ? explicit : agent.mode !== "subagent"
}

/** WHY (C8/03.2): in `big` the skill enumeration in compaction output is omitted, Liste A stays. */
export const omitListB = (settings: Settings, agent: { readonly id: string; readonly mode: string }) =>
  settings.mode === "big" && agentEnabled(settings, agent)

/** WHY (03.1): the fixed wrapper keeps a retained skill from re-triggering setup or changing state. */
export const WRAPPER: string =
  "This skill is already active and remains in effect. Do not restart it, do not run setup steps, do not change state."

export const wrap = (skill: LoadedSkill) => `${WRAPPER}\n\n${skill.text.trim()}`

/** WHY (03.5): loaded skills are detected from durable history, not a parallel in-memory tracker. */
export const candidates = (
  settings: Settings,
  loaded: ReadonlyArray<LoadedSkill>,
  excluded: ReadonlySet<string>,
): ReadonlyArray<LoadedSkill> => {
  if (settings.mode === "off") return []
  if (settings.mode === "custom") {
    const seen = new Set<string>()
    return (settings.include ?? []).flatMap((id) => {
      if (seen.has(id) || excluded.has(id)) return []
      const found = loaded.find((skill) => skill.id === id)
      if (!found) return []
      seen.add(id)
      return [found]
    })
  }
  return loaded.filter((skill) => !excluded.has(skill.id))
}

export const tokenEstimate = (text: string) => Token.estimate(text)

/**
 * WHY (03.3): one denominator (`total`, including planned skills) drives all three ladder levels;
 * `total >= ceiling` is the second, absolute loop guard so a small share near E cannot loop.
 */
export const measure = (
  skills: ReadonlyArray<LoadedSkill>,
  baseTokens: number,
  ceiling: number,
  warn: Warn = DEFAULT_WARN,
): Measurement => {
  const skillTokens = skills.reduce((sum, skill) => sum + tokenEstimate(wrap(skill)), 0)
  const total = baseTokens + skillTokens
  const share = total > 0 ? (skillTokens / total) * 100 : 0
  const level: Level =
    total >= ceiling
      ? "ceiling"
      : share >= warn.stop
        ? "stop"
        : share >= warn.strong
          ? "strong"
          : share > warn.notice
            ? "notice"
            : "none"
  return { skillTokens, baseTokens, total, share, ceiling, level, inject: level !== "ceiling" && level !== "stop" }
}

/** WHY (03.2/03.3): compact visible notice replacing Liste B in `big`, with full math for developers. */
export const notice = (m: Measurement, names: ReadonlyArray<string>): string => {
  const label =
    m.level === "ceiling"
      ? "STOP: projected context reaches the compaction ceiling E; skipping re-injection to avoid a loop."
      : m.level === "stop"
        ? // WHY (K06): the shared notice must not instruct a question call; the service
          // appends that instruction only in the permitted branch, never when denied.
          "STOP: skills reach the hard share limit; skipping re-injection."
        : m.level === "strong"
          ? "WARNING: skills take a large share of the context; consider removing unneeded skills for the next compaction."
          : m.level === "notice"
            ? "WARNING: skills take a noticeable share of the context."
            : ""
  return [
    "Skill adherence after compaction:",
    `Skills: ${names.join(", ") || "(none)"}`,
    `Context: ${m.total} tokens; skills: ${m.skillTokens} tokens (${Math.round(m.share)}%); E: ${m.ceiling} tokens.`,
    ...(label ? [label] : []),
  ].join("\n")
}

/** WHY (03.6): a halt without `question` permission must fail closed instead of silently skipping. */
export const haltOutcome = (questionAllowed: boolean): "question" | "fail-closed" =>
  questionAllowed ? "question" : "fail-closed"

/** WHY (05.7): deterministic key prevents duplicate injection on event replay. */
export const injectionKey = (compactionSeq: number, skillID: string) => `${compactionSeq}:${skillID}`
