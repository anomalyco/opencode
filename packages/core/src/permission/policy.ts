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

type RuleEntry = {
  readonly order: number
  readonly rule: Permission.Rule
  readonly universal: boolean
  readonly universalAction: boolean
}

type RulesIndex = {
  readonly entries: ReadonlyArray<RuleEntry>
  readonly exact: ReadonlyMap<string, ReadonlyArray<RuleEntry>>
  readonly wild: ReadonlyArray<RuleEntry>
  readonly matches: Map<string, ReadonlyArray<RuleEntry>>
  readonly denied: Map<string, boolean>
}

const indexes = new WeakMap<Permission.Ruleset, RulesIndex>()
/** Longest action list cached per ruleset; a larger catalog starts over instead of growing without bound. */
const ACTION_MATCHES_LIMIT = 8192
const ASCII = /^[\x00-\x7F]*$/
const caseInsensitiveAction = process.platform === "win32"
const normalizeAction = (value: string) => (value.includes("\\") ? value.replaceAll("\\", "/") : value)

// Rule arrays are frozen snapshots created by fromRules/override/empty, so their action buckets stay valid for the life of the array.
function indexFor(rules: Permission.Ruleset) {
  const cached = indexes.get(rules)
  if (cached) return cached
  const exact = new Map<string, RuleEntry[]>()
  const wild: RuleEntry[] = []
  const entries: RuleEntry[] = []
  for (const [order, rule] of rules.entries()) {
    const entry = {
      order,
      rule,
      universal: isUniversalPattern(rule.resource),
      universalAction: isUniversalPattern(rule.action),
    }
    entries.push(entry)
    const pattern = normalizeAction(rule.action)
    if (pattern.includes("*") || pattern.includes("?") || (caseInsensitiveAction && !ASCII.test(pattern))) {
      wild.push(entry)
      continue
    }
    const key = caseInsensitiveAction ? pattern.toLowerCase() : pattern
    const bucket = exact.get(key)
    if (bucket) bucket.push(entry)
    else exact.set(key, [entry])
  }
  const index = {
    entries,
    exact,
    wild,
    matches: new Map<string, ReadonlyArray<RuleEntry>>(),
    denied: new Map<string, boolean>(),
  }
  indexes.set(rules, index)
  return index
}

/** Rules whose action matches `action`, in their original last-match-wins order. */
function rulesForAction(rules: Permission.Ruleset, action: string): ReadonlyArray<RuleEntry> {
  const index = indexFor(rules)
  const normalized = normalizeAction(action)
  const cached = index.matches.get(normalized)
  if (cached) return cached
  const resolved = matchAction(index, action, normalized)
  if (index.matches.size >= ACTION_MATCHES_LIMIT) index.matches.clear()
  index.matches.set(normalized, resolved)
  return resolved
}

function matchAction(index: RulesIndex, action: string, normalized: string): ReadonlyArray<RuleEntry> {
  const explicit = explicitActions.includes(action)
  const matchesWild = (entry: RuleEntry) =>
    entry.universalAction
      ? !(explicit && entry.rule.effect === "allow" && entry.rule.action !== action)
      : matchesAction(entry.rule, action)
  // Case-insensitive lookup only covers ASCII patterns; a non-ASCII action may fold to them under RegExp `i`.
  if (caseInsensitiveAction && !ASCII.test(normalized)) return index.entries.filter((entry) => matchesWild(entry))
  const key = caseInsensitiveAction ? normalized.toLowerCase() : normalized
  const exact = index.exact.get(key)
  const exactMatches = explicit
    ? exact?.filter((entry) => !(entry.rule.effect === "allow" && entry.rule.action !== action))
    : exact
  if (index.wild.length === 0) return exactMatches ?? []
  const wildMatches = index.wild.filter(matchesWild)
  if (!exactMatches || exactMatches.length === 0) return wildMatches
  if (wildMatches.length === 0) return exactMatches
  const merged: RuleEntry[] = []
  let left = 0
  let right = 0
  while (left < exactMatches.length && right < wildMatches.length) {
    if (exactMatches[left]!.order < wildMatches[right]!.order) merged.push(exactMatches[left++]!)
    else merged.push(wildMatches[right++]!)
  }
  while (left < exactMatches.length) merged.push(exactMatches[left++]!)
  while (right < wildMatches.length) merged.push(wildMatches[right++]!)
  return merged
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

export const empty: Policy = freezePolicy(Policy.rules({ rules: freezeRules([]) }))

function freezeRules(rules: Permission.Ruleset): Permission.Ruleset {
  for (const rule of rules) Object.freeze(rule)
  Object.freeze(rules)
  return rules
}

function freezePolicy(policy: Policy): Policy {
  Object.freeze(policy)
  return policy
}

// Copy caller-owned rules into a frozen snapshot so later config or caller mutation cannot invalidate the index.
function snapshotRules(...rulesets: ReadonlyArray<Permission.Ruleset>): Permission.Ruleset {
  return freezeRules(rulesets.flatMap((ruleset) => ruleset.map((rule) => ({ ...rule }))))
}

function isEmpty(policy: Policy): boolean {
  return policy._tag === "rules" && policy.rules.length === 0
}

const FROM_RULES_CACHE_LIMIT = 4
const fromRulesCache: Array<{ readonly policy: Policy; readonly rules: Permission.Ruleset }> = []

// The inputs are the same arrays on each step in the common case; reusing the frozen policy keeps its
// action index and per-action matches warm across snapshots.
function sameRulesInput(rulesets: ReadonlyArray<Permission.Ruleset>, snapshot: Permission.Ruleset) {
  let index = 0
  for (const ruleset of rulesets)
    for (const rule of ruleset) {
      const saved = snapshot[index++]
      if (saved === undefined) return false
      if (rule.action !== saved.action || rule.resource !== saved.resource || rule.effect !== saved.effect) return false
    }
  return index === snapshot.length
}

export function fromRules(...rulesets: Permission.Ruleset[]): Policy {
  const cached = fromRulesCache.find((entry) => sameRulesInput(rulesets, entry.rules))
  if (cached) return cached.policy
  const rules = snapshotRules(...rulesets)
  const policy = freezePolicy(Policy.rules({ rules }))
  fromRulesCache.unshift({ policy, rules })
  if (fromRulesCache.length > FROM_RULES_CACHE_LIMIT) fromRulesCache.pop()
  return policy
}

/** Last-match-wins layer on top of `base`. */
export function override(base: Policy, ...rulesets: Permission.Ruleset[]): Policy {
  const next = snapshotRules(...rulesets)
  if (next.length === 0) return base
  if (base._tag === "rules") return freezePolicy(Policy.rules({ rules: freezeRules([...base.rules, ...next]) }))
  return freezePolicy(Policy.override({ base, next }))
}

/** Settles `ask` results using `secondary`; `deny` and `allow` from `base` are preserved unchanged. */
export function fallback(base: Policy, secondary: Policy): Policy {
  if (isEmpty(base)) return secondary
  if (isEmpty(secondary)) return base
  return freezePolicy(Policy.fallback({ base, secondary }))
}

function matchLast(
  rules: Permission.Ruleset,
  action: string,
  resource: string,
  options?: EvaluateOptions,
): Permission.Rule | undefined {
  const values = candidates(action, resource, options)
  const entries = rulesForAction(rules, action)
  for (let index = entries.length - 1; index >= 0; index--) {
    const rule = entries[index]!.rule
    if (values.some((candidate) => Wildcard.match(candidate.value, rule.resource, candidate.ignoreCase))) return rule
  }
  return undefined
}

function evaluateRule(
  policy: Policy,
  action: string,
  resource: string,
  options?: EvaluateOptions,
): Permission.Rule | undefined {
  switch (policy._tag) {
    case "rules":
      return matchLast(policy.rules, action, resource, options)
    case "override":
      return matchLast(policy.next, action, resource, options) ?? evaluateRule(policy.base, action, resource, options)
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
  let effect: Permission.Effect = "allow"
  for (const resource of resources) {
    const next = evaluate(policy, action, resource, options).effect
    if (next === "deny") return "deny"
    if (next === "ask") effect = "ask"
  }
  return effect
}

function foldReachable(
  initial: ReadonlySet<Permission.Effect>,
  rules: Permission.Ruleset,
  action: string,
): Set<Permission.Effect> {
  const reachable = new Set<Permission.Effect>(initial)
  for (const entry of rulesForAction(rules, action)) {
    if (entry.universal) {
      reachable.clear()
      reachable.add(entry.rule.effect)
      continue
    }
    reachable.add(entry.rule.effect)
  }
  return reachable
}

/**
 * Sound over-approximation of effects `evaluate(policy, action, r)` can return for any resource `r`.
 * Every concrete `evaluate` outcome is guaranteed to be a member of the returned set.
 */
export function reachableEffects(policy: Policy, action: string): ReadonlySet<Permission.Effect> {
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
  if (policy._tag === "rules") {
    const index = indexFor(policy.rules)
    const key = normalizeAction(action)
    const cached = index.denied.get(key)
    if (cached !== undefined) return cached
    const effects = foldReachable(new Set<Permission.Effect>(["ask"]), policy.rules, action)
    const denied = effects.size === 1 && effects.has("deny")
    if (index.denied.size >= ACTION_MATCHES_LIMIT) index.denied.clear()
    index.denied.set(key, denied)
    return denied
  }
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
      return rulesForAction(policy.rules, action).map((entry) => entry.rule)
    case "override":
      return [...relevant(policy.base, action), ...rulesForAction(policy.next, action).map((entry) => entry.rule)]
    case "fallback": {
      const base = relevant(policy.base, action)
      if (!reachableEffects(policy.base, action).has("ask")) return base
      return [...relevant(policy.secondary, action), ...base]
    }
  }
}

function liveScoped(initial: Permission.Ruleset, rules: Permission.Ruleset, action: string): Permission.Ruleset {
  const result = [...initial]
  for (const entry of rulesForAction(rules, action)) {
    if (entry.universal) result.length = 0
    else result.push(entry.rule)
  }
  return result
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
