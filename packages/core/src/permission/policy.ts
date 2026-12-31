export * as PermissionPolicy from "./policy.js"

import { Machine } from "@opencode/schema/machine"
import type { Permission } from "@opencode/schema/permission"
import { Workspace } from "@opencode/schema/workspace"
import { Data, Schema } from "effect"
import { Wildcard } from "../util/wildcard.js"

/** Actions whose resources are file paths. */
export const pathActions = ["external_directory", "read", "edit"] as const

export interface EvaluateOptions {
  /** Whether unprefixed and `local:` file paths in the current Location ignore case by default. */
  readonly caseInsensitive?: boolean
  /** Whether file paths on a paired machine ignore case by default, when known from its worker's hello. */
  readonly machineCaseInsensitive?: (machine: string) => boolean | undefined
  /** Additional forms of a resource matched alongside it, such as an absolute path for a relative file resource. */
  readonly aliases?: (resource: string) => readonly string[]
}

/** macOS and Windows volumes ignore case by default, so `.OPENCODE/x` opens `.opencode/x`; rules for file paths must match it too. */
export function ignoresCase(action: string, resource?: string, options?: EvaluateOptions) {
  if (!pathActions.some((item) => item === action)) return process.platform === "win32"
  if (resource !== undefined) {
    // Windows paths ignore case on any host: local server paths (`C:/…`, `//server/…`, `\\server\…`),
    // machine/local-prefixed paths (`win:C:/…`, `win:\\server\…`, `win://server/…`, `local:C:/…`), and `wrk_…:C:/…`.
    if (WINDOWS_REST.test(resource)) return true
    const prefixed = splitEnvironment(resource)
    if (prefixed) {
      if (WINDOWS_REST.test(prefixed.rest)) return true
      // POSIX workspace sandboxes (`wrk_…:/…`, after `WINDOWS_REST` handled `wrk_…:C:/…`) are case-sensitive on every host.
      if (isWorkspaceID(prefixed.prefix)) return false
      if (isMachineName(prefixed.prefix) && MACHINE_REST.test(prefixed.rest))
        return (
          options?.machineCaseInsensitive?.(prefixed.prefix) ??
          options?.caseInsensitive ??
          (process.platform === "darwin" || process.platform === "win32")
        )
    }
  }
  if (options?.caseInsensitive !== undefined) return options.caseInsensitive
  return process.platform === "darwin" || process.platform === "win32"
}

const isMachineName = Schema.is(Machine.Name)
const isWorkspaceID = Schema.is(Workspace.ID)
const WINDOWS_REST = /^(?:[A-Za-z]:[\\/]|\/\/|\\\\)/
const MACHINE_REST = /^(?:\/(?!\/)|~|[A-Za-z]:[\\/]|\\|\*$)/

function splitEnvironment(resource: string) {
  const colon = resource.indexOf(":")
  if (colon <= 1) return undefined
  const prefix = resource.slice(0, colon)
  if (prefix !== "local" && !isMachineName(prefix) && !isWorkspaceID(prefix)) return undefined
  return { prefix, rest: resource.slice(colon + 1) }
}

/** True when `resource` has a `local:`, `wrk_…:`, or machine-name prefix followed by a rooted Windows or UNC path. */
export function isWindowsEnvironmentResource(resource: string): boolean {
  const prefixed = splitEnvironment(resource)
  return prefixed !== undefined && WINDOWS_REST.test(prefixed.rest)
}

/** Resource and any configured aliases paired with each candidate's case-sensitivity setting. */
export function candidates(action: string, resource: string, options?: EvaluateOptions) {
  return [resource, ...(options?.aliases?.(resource) ?? [])].map((value) => ({
    value,
    ignoreCase: ignoresCase(action, value, options),
  }))
}

/**
 * True when `pattern` matches every possible string under `Wildcard.match`:
 * one or more `*`, optionally followed by trailing ` *` (which compiles to `( .*)?`).
 */
export function isUniversalPattern(pattern: string): boolean {
  return /^\*+(?: \*)?$/.test(pattern)
}

/**
 * Actions only an allow rule naming them grants, such as one saved by "Allow always". A blanket allow, like
 * `"permission": "allow"`, asks for them instead; a deny or ask by any pattern still applies.
 */
const explicitActions = ["artifact_publish", "handoff"]

function matchesAction(rule: Permission.Rule, action: string) {
  if (rule.effect === "allow" && rule.action !== action && explicitActions.includes(action)) return false
  return Wildcard.match(action, rule.action)
}

/**
 * Composable permission policy separating two distinct semantics:
 * - `override`: ordered last-match-wins layers (defaults -> agent -> session)
 * - `fallback`: ask-settling layers (e.g. saved approvals), never overrides `deny` or `allow`
 */
export type Policy = Data.TaggedEnum<{
  rules: { readonly rules: Permission.Ruleset }
  override: { readonly base: Policy; readonly next: Permission.Ruleset }
  fallback: { readonly base: Policy; readonly secondary: Policy }
}>
const Policy = Data.taggedEnum<Policy>()

export const empty: Policy = Policy.rules({ rules: [] })

function isEmpty(policy: Policy): boolean {
  return policy._tag === "rules" && policy.rules.length === 0
}

export function fromRules(...rulesets: Permission.Ruleset[]): Policy {
  return Policy.rules({ rules: rulesets.flat() })
}

/** Last-match-wins layer on top of `base`. */
export function override(base: Policy, ...rulesets: Permission.Ruleset[]): Policy {
  const next = rulesets.flat()
  if (next.length === 0) return base
  if (base._tag === "rules") return Policy.rules({ rules: [...base.rules, ...next] })
  return Policy.override({ base, next })
}

/** Settles `ask` results using `secondary`; `deny` and `allow` from `base` are preserved unchanged. */
export function fallback(base: Policy, secondary: Policy): Policy {
  if (isEmpty(base)) return secondary
  if (isEmpty(secondary)) return base
  return Policy.fallback({ base, secondary })
}

interface Selection {
  readonly rules: Permission.Ruleset
  reachable?: ReadonlySet<Permission.Effect>
}

interface Index {
  readonly rules: Permission.Ruleset
  /** Positions of the rules naming each exact action. */
  readonly exact: Map<string, number[]>
  /** Positions of the rules using each wildcard action. */
  readonly wild: [string, number[]][]
  readonly byAction: Map<string, Selection>
  /** Actions that select the same groups share one result. */
  readonly byGroups: Map<string, Selection>
}

const MIN_INDEXED = 16
const SCANS_BEFORE_INDEX = 3
const MEMO_LIMIT = 8192
// Each index lives and dies with its policy. A number counts the lookups scanned so far: building waits until a
// policy is reused, so policies made for one request skip the cost.
const indexes = new WeakMap<Policy, Index | number>()

function indexOf(policy: Policy): Index | undefined {
  if (policy._tag === "fallback") return undefined
  const rules = policy._tag === "rules" ? policy.rules : policy.next
  if (rules.length < MIN_INDEXED) return undefined
  const index = indexes.get(policy)
  if (typeof index === "object") return index
  if ((index ?? 0) < SCANS_BEFORE_INDEX) {
    indexes.set(policy, (index ?? 0) + 1)
    return undefined
  }
  const exact = new Map<string, number[]>()
  const wild = new Map<string, number[]>()
  for (let position = 0; position < rules.length; position++) {
    const action = rules[position].action
    const groups = action.includes("*") || action.includes("?") ? wild : exact
    const key = groups === wild ? action : Wildcard.normalize(action)
    const group = groups.get(key)
    if (group) group.push(position)
    else groups.set(key, [position])
  }
  const built: Index = { rules, exact, wild: Array.from(wild), byAction: new Map(), byGroups: new Map() }
  indexes.set(policy, built)
  return built
}

/** The rules that apply to `action`, in their original order. */
function select(index: Index, action: string): Selection {
  const known = index.byAction.get(action)
  if (known) return known
  if (index.byAction.size >= MEMO_LIMIT) {
    index.byAction.clear()
    index.byGroups.clear()
  }
  const exact = index.exact.get(Wildcard.normalize(action))
  const groups = exact ? [exact] : []
  for (const [pattern, group] of index.wild) if (Wildcard.match(action, pattern)) groups.push(group)
  // Each group has a distinct first position. Explicit actions depend on the action as written, so they share nothing.
  const key = explicitActions.includes(action) ? undefined : groups.map((group) => group[0]).join()
  let selection = key === undefined ? undefined : index.byGroups.get(key)
  if (!selection) {
    const positions = groups.length > 1 ? groups.flat().sort((a, b) => a - b) : (groups[0] ?? [])
    const rules = positions.map((position) => index.rules[position])
    selection = { rules: key === undefined ? rules.filter((rule) => matchesAction(rule, action)) : rules }
    if (key !== undefined) index.byGroups.set(key, selection)
  }
  index.byAction.set(action, selection)
  return selection
}

function matchLast(
  policy: Policy,
  rules: Permission.Ruleset,
  action: string,
  resource: string,
  options?: EvaluateOptions,
): Permission.Rule | undefined {
  const values = candidates(action, resource, options)
  const index = indexOf(policy)
  if (index)
    return select(index, action).rules.findLast((rule) =>
      values.some((candidate) => Wildcard.match(candidate.value, rule.resource, candidate.ignoreCase)),
    )
  return rules.findLast(
    (rule) =>
      matchesAction(rule, action) &&
      values.some((candidate) => Wildcard.match(candidate.value, rule.resource, candidate.ignoreCase)),
  )
}

function evaluateRule(
  policy: Policy,
  action: string,
  resource: string,
  options?: EvaluateOptions,
): Permission.Rule | undefined {
  switch (policy._tag) {
    case "rules":
      return matchLast(policy, policy.rules, action, resource, options)
    case "override":
      return (
        matchLast(policy, policy.next, action, resource, options) ??
        evaluateRule(policy.base, action, resource, options)
      )
    case "fallback": {
      const primary = evaluateRule(policy.base, action, resource, options)
      if (primary !== undefined && primary.effect !== "ask") return primary
      return evaluateRule(policy.secondary, action, resource, options) ?? primary
    }
  }
}

export function evaluate(policy: Policy, action: string, resource: string, options?: EvaluateOptions): Permission.Rule {
  return evaluateRule(policy, action, resource, options) ?? { action, resource: "*", effect: "ask" }
}

/** Combines resource evaluations under the effect lattice (`deny > ask > allow`). */
export function evaluateAll(
  policy: Policy,
  action: string,
  resources: ReadonlyArray<string>,
  options?: EvaluateOptions,
): Permission.Effect {
  return combine(effectsOf(policy, action, resources, options))
}

/** `evaluateAll`, keeping each resource's effect so `settle` can apply a `fallback` layer without reevaluating `policy`. */
export function evaluateForFallback(
  policy: Policy,
  action: string,
  resources: ReadonlyArray<string>,
  options?: EvaluateOptions,
) {
  const effects = effectsOf(policy, action, resources, options)
  return {
    effect: combine(effects),
    /** Equals `evaluateAll(fallback(policy, secondary), ...)`. */
    settle: (secondary: Policy) =>
      combine(
        effects.map((effect, i) =>
          effect === "ask" ? evaluate(secondary, action, resources[i] ?? "*", options).effect : effect,
        ),
      ),
  }
}

function effectsOf(policy: Policy, action: string, resources: ReadonlyArray<string>, options?: EvaluateOptions) {
  // A request naming no resources is judged by the action's wildcard rules, so blanket rules still apply.
  return (resources.length ? resources : ["*"]).map((resource) => evaluate(policy, action, resource, options).effect)
}

function combine(effects: ReadonlyArray<Permission.Effect>): Permission.Effect {
  if (effects.includes("deny")) return "deny"
  if (effects.includes("ask")) return "ask"
  return "allow"
}

function foldReachable(
  initial: ReadonlySet<Permission.Effect>,
  rules: Permission.Ruleset,
  action: string,
): Set<Permission.Effect> {
  const reachable = new Set<Permission.Effect>(initial)
  for (const rule of rules) {
    if (!matchesAction(rule, action)) continue
    if (isUniversalPattern(rule.resource)) {
      reachable.clear()
      reachable.add(rule.effect)
      continue
    }
    reachable.add(rule.effect)
  }
  return reachable
}

/**
 * Sound over-approximation of effects `evaluate(policy, action, r)` can return for any resource `r`.
 * Every concrete `evaluate` outcome is guaranteed to be a member of the returned set.
 */
export function reachableEffects(policy: Policy, action: string): ReadonlySet<Permission.Effect> {
  const index = indexOf(policy)
  if (!index) return scanReachable(policy, action)
  const selection = select(index, action)
  // An override's result also depends on its base, which can tell apart actions this layer groups together.
  if (policy._tag === "override") return foldReachable(reachableEffects(policy.base, action), selection.rules, action)
  return (selection.reachable ??= foldReachable(new Set<Permission.Effect>(["ask"]), selection.rules, action))
}

function scanReachable(policy: Policy, action: string): ReadonlySet<Permission.Effect> {
  switch (policy._tag) {
    case "rules":
      return foldReachable(new Set<Permission.Effect>(["ask"]), policy.rules, action)
    case "override":
      return foldReachable(reachableEffects(policy.base, action), policy.next, action)
    case "fallback": {
      const base = reachableEffects(policy.base, action)
      if (!base.has("ask")) return base
      const result = new Set<Permission.Effect>(base)
      result.delete("ask")
      for (const effect of reachableEffects(policy.secondary, action)) result.add(effect)
      return result
    }
  }
}

/**
 * Sound whole-action denial check: true only when every resource for `action` is guaranteed `deny`.
 * Narrow denies never undo a blanket deny and never wholly deny an otherwise reachable action.
 */
export function isActionDenied(policy: Policy, action: string): boolean {
  const effects = reachableEffects(policy, action)
  return effects.size === 1 && effects.has("deny")
}

/** Sound check for whether any resource of `action` can evaluate to `deny`. */
export function hasDeny(policy: Policy, action: string): boolean {
  return reachableEffects(policy, action).has("deny")
}

/**
 * Diagnostic list of rules matching `action` for error reporting (`BlockedError.rules`).
 * For `fallback`, lower-precedence `secondary` rules appear before `base` (and are omitted when `base` cannot ask);
 * note that a general `fallback` cannot be losslessly flattened into a last-match-wins ruleset.
 */
export function relevant(policy: Policy, action: string): Permission.Ruleset {
  switch (policy._tag) {
    case "rules":
      return policy.rules.filter((rule) => matchesAction(rule, action))
    case "override":
      return [...relevant(policy.base, action), ...policy.next.filter((rule) => matchesAction(rule, action))]
    case "fallback": {
      const base = relevant(policy.base, action)
      if (!reachableEffects(policy.base, action).has("ask")) return base
      return [...relevant(policy.secondary, action), ...base]
    }
  }
}

function liveScoped(initial: Permission.Ruleset, rules: Permission.Ruleset, action: string): Permission.Ruleset {
  return rules.reduce<Permission.Rule[]>(
    (acc, rule) => {
      if (!matchesAction(rule, action)) return acc
      if (isUniversalPattern(rule.resource)) return []
      acc.push(rule)
      return acc
    },
    [...initial],
  )
}

/**
 * Live non-universal rules matching `action` that have not been superseded by a later universal rule.
 * Used to preserve scoped `ask`/`deny` constraints without resurrecting overridden rules.
 */
export function scopedRules(policy: Policy, action: string): Permission.Ruleset {
  switch (policy._tag) {
    case "rules":
      return liveScoped([], policy.rules, action)
    case "override":
      return liveScoped(scopedRules(policy.base, action), policy.next, action)
    case "fallback": {
      const base = scopedRules(policy.base, action)
      if (!reachableEffects(policy.base, action).has("ask")) return base
      return [...scopedRules(policy.secondary, action), ...base]
    }
  }
}
