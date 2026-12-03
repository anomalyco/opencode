export * as AcpPermission from "./permission.js"

import type { Permission } from "@opencode/schema/permission"
import { PermissionPolicy } from "../../../permission/policy.js"
import type { PermissionOption, RequestPermissionRequest, RequestPermissionResponse } from "@agentclientprotocol/sdk"

export type Ruleset = Permission.Ruleset

export interface Mapped {
  readonly action: string
  readonly resources: ReadonlyArray<string>
  readonly metadata: Record<string, unknown>
}

/** Asks opencode whether the action is allowed; true when it is, whether by rule or by the user's answer. */
export type Assert = (input: Mapped) => Promise<boolean>

const ACTIONS: Record<string, string> = {
  edit: "edit",
  delete: "edit",
  move: "edit",
  execute: "shell",
  read: "read",
  search: "read",
  fetch: "webfetch",
}

/** The opencode action and resources for a harness's tool call. */
export function map(request: RequestPermissionRequest): Mapped {
  const call = request.toolCall
  const kind = call.kind ?? "other"
  const input = isRecord(call.rawInput) ? call.rawInput : {}
  const paths = (call.locations ?? []).map((location) => location.path)
  const title = call.title ?? kind
  const resources = (() => {
    if (kind === "execute") return [text(input.command) ?? title]
    if (kind === "fetch") return [text(input.url) ?? title]
    return paths.length > 0 ? paths : [title]
  })()
  return { action: ACTIONS[kind] ?? kind, resources, metadata: { acp: true, kind, title } }
}

/**
 * Answers `session/request_permission`. Only one-time options are ever chosen: the harness must ask again next
 * time, so opencode's rules stay in charge.
 */
export async function decide(request: RequestPermissionRequest, assert: Assert): Promise<RequestPermissionResponse> {
  const allowed = await assert(map(request)).catch(() => false)
  const option = pick(request.options, allowed ? "allow_once" : "reject_once")
  if (!option) return { outcome: { outcome: "cancelled" } }
  return { outcome: { outcome: "selected", optionId: option.optionId } }
}

const pick = (options: ReadonlyArray<PermissionOption>, kind: PermissionOption["kind"]) =>
  options.find((option) => option.kind === kind)

const isRecord = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null

const text = (value: unknown) => (typeof value === "string" ? value : undefined)

/**
 * Claude Code tools that stay off for an agent. `Task` is always off: Claude's own subagents would bypass hive's queue,
 * isolation and depth rule (an orchestrator dispatches through the `subagent` MCP tool instead).
 */
export function disallowedTools(rules: Ruleset): string[] {
  const policy = PermissionPolicy.fromRules(rules)
  const denied = (action: string) => PermissionPolicy.isActionDenied(policy, action)
  return [
    ...(denied("read") ? ["Read", "Glob", "Grep", "LS", "NotebookRead"] : []),
    ...(denied("edit") ? ["Edit", "Write", "MultiEdit", "NotebookEdit"] : []),
    ...(denied("shell") ? ["Bash"] : []),
    ...(denied("webfetch") ? ["WebFetch", "WebSearch"] : []),
    "Task",
  ]
}
