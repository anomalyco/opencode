export * as ManagedPolicy from "./managed-policy.js"

import { Document, type Entry } from "@opencode/schema/config"
import { ConfigIntegration } from "./config/integration.js"
import { Wildcard } from "./util/wildcard.js"
import { ConfigPolicy } from "@opencode/schema/config/policy"
import type { Credential } from "./credential.js"
import { type EvaluateOptions, candidates, ignoresCase } from "./permission/policy.js"

/** Every policy statement in config, earliest-loaded first so it wins, each with the message a denial shows. */
export function statements(entries: readonly Entry[]) {
  return entries
    .filter((entry): entry is Document => entry.type === "document")
    .toReversed()
    .flatMap((entry) =>
      (entry.info.policies ?? []).map((policy) => ({
        ...policy,
        // An integration document's policies are those of the organization behind its connection.
        message:
          entry instanceof ConfigIntegration.Document ? blocked(entry.organization) : "Blocked by configuration policy",
      })),
    )
}

function blocked(organization: string | undefined) {
  return organization ? `Blocked by ${organization}'s policy` : "Blocked by your organization's policy"
}

/** The statement deciding `action` on `resource`: the last match, since statements are earliest-loaded last. */
export function match<Policy extends ConfigPolicy.Info>(
  policies: readonly Policy[],
  action: ConfigPolicy.Action,
  resource: string,
  options?: { readonly ignoreCase?: boolean },
) {
  return policies.findLast(
    (policy) => policy.action === action && Wildcard.match(resource, policy.resource, options?.ignoreCase),
  )
}

export function decision(policies: readonly ConfigPolicy.Info[], action: ConfigPolicy.Action, resource: string) {
  return match(policies, action, resource)?.effect ?? "allow"
}

export interface ToolRequest {
  readonly action: string
  readonly resources: readonly string[]
  readonly save?: readonly string[]
  readonly metadata?: Readonly<Record<string, unknown>>
}

type ToolAction = "tool.use" | "experimental.tool.auto" | "experimental.permission.save"
const TOOL_ACTIONS: readonly ConfigPolicy.Action[] = [
  "tool.use",
  "experimental.tool.auto",
  "experimental.permission.save",
]

interface ToolOptions extends EvaluateOptions {
  /** Other spellings of a resource, which can only add a deny. */
  readonly spellings?: (resource: string) => readonly (readonly string[])[]
}

/** Whether a tool policy could deny another spelling of a shell command that its raw text misses. */
export function restrictsShell(policies: readonly ConfigPolicy.Info[]) {
  return policies.some(
    (policy) =>
      policy.effect === "deny" &&
      TOOL_ACTIONS.includes(policy.action) &&
      policy.resource !== "*" &&
      policy.resource !== "shell:*" &&
      // A literal tool name before the colon that isn't `shell` can't match a shell command.
      !/^(?!shell:)[^*?:]+:/i.test(policy.resource),
  )
}

function matchTool<Policy extends ConfigPolicy.Info>(
  policies: readonly Policy[],
  action: ToolAction,
  tool: string,
  resource: string,
  options?: ToolOptions,
) {
  const values = candidates(tool, resource, options).map((candidate) => ({
    value: `${tool}:${candidate.value}`,
    ignoreCase: candidate.ignoreCase,
  }))
  const index = policies.findLastIndex(
    (policy) =>
      policy.action === action &&
      values.some((candidate) => Wildcard.match(candidate.value, policy.resource, candidate.ignoreCase)),
  )
  const decided = policies[index]
  if (!options?.spellings || decided?.effect === "deny") return decided
  // As for permission rules, only statements after the deciding one count, and each group takes its last match.
  const later = policies.slice(index + 1)
  return (
    options
      .spellings(resource)
      .map((group) =>
        later.findLast(
          (policy) =>
            policy.action === action &&
            group.some((spelling) => Wildcard.match(`${tool}:${spelling}`, policy.resource)),
        ),
      )
      .find((policy) => policy?.effect === "deny") ?? decided
  )
}

/** Deciding tool policy for a permission request (`tool.use` deny outranks `experimental.tool.auto` deny). */
export function toolPolicy<Policy extends ConfigPolicy.Info>(
  policies: readonly Policy[],
  request: ToolRequest,
  options?: ToolOptions,
) {
  // A request naming no resources is judged by the wildcard rules, so blanket denies still apply.
  const resources = request.resources.length ? request.resources : ["*"]
  const denied = resources
    .map((resource) => matchTool(policies, "tool.use", request.action, resource, options))
    .find((policy) => policy?.effect === "deny")
  if (denied) return denied
  const autoDenied = resources.some(
    (resource) => matchTool(policies, "experimental.tool.auto", request.action, resource, options)?.effect === "deny",
  )
  if (autoDenied) return { effect: "ask" as const, message: undefined }
  // A shell command the scanner could not analyze requires approval unless a later broad allow lifts earlier shell denies.
  if (request.action === "shell" && typeof request.metadata?.reason === "string") {
    if (opaqueShellDenied(policies, "tool.use") || opaqueShellDenied(policies, "experimental.tool.auto"))
      return { effect: "ask" as const, message: undefined }
  }
  return undefined
}

function opaqueShellDenied(policies: readonly ConfigPolicy.Info[], action: "tool.use" | "experimental.tool.auto") {
  const matched = policies.findLast(
    (policy) =>
      policy.action === action &&
      (policy.effect === "allow"
        ? policy.resource === "*" || policy.resource === "shell:*"
        : policy.resource === "*" || policy.resource.startsWith("shell:")),
  )
  return matched?.effect === "deny"
}

/** True when `experimental.permission.save` denies saving or replaying approvals for the request. */
export function saveDenied(policies: readonly ConfigPolicy.Info[], request: ToolRequest, options?: ToolOptions) {
  // A request naming no resources is judged by the wildcard rules, so blanket denies still apply.
  const resources = request.resources.length ? request.resources : ["*"]
  // `request.save` carries wildcard patterns rather than resolved resources, so only `request.resources` uses aliases.
  return (
    resources.some(
      (resource) =>
        matchTool(policies, "experimental.permission.save", request.action, resource, options)?.effect === "deny",
    ) ||
    (request.save ?? []).some(
      (resource) =>
        match(policies, "experimental.permission.save", `${request.action}:${resource}`, {
          ignoreCase: ignoresCase(request.action, resource, options),
        })?.effect === "deny",
    )
  )
}

/**
 * The `integration.use` resource for what an integration supplies: `<integration>#<account>` when a connection with
 * a known account backs it, otherwise the bare integration ID (env keys, local config, the signed-out free tier).
 * A bare-ID pattern such as `opencode` therefore matches only connectionless use, never an org account. `#`
 * separates the two because integration IDs can be URLs.
 */
export function integrationResource(integrationID: string, account?: string) {
  return account ? `${integrationID}#${account}` : integrationID
}

/** The organization, or failing that the account, a stored credential belongs to. */
export function account(value: Credential.Value) {
  const metadata = value.metadata
  if (typeof metadata?.orgID === "string" && metadata.orgID) return metadata.orgID
  if (typeof metadata?.accountID === "string" && metadata.accountID) return metadata.accountID
  return undefined
}

/** The account behind each integration's active stored credential. */
export function accounts(credentials: readonly Credential.Info[]) {
  // Credentials list each integration's active credential last.
  return new Map<string, string | undefined>(
    credentials.map((credential) => [credential.integrationID, account(credential.value)]),
  )
}
