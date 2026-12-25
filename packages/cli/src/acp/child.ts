import type { SessionUpdate } from "@agentclientprotocol/sdk"
import type { Model } from "@opencode/schema/model"
import type { TokenUsage } from "@opencode/schema/token-usage"

export const UpdateMethod = "opencode/session/child_update"
export const MetaKey = "opencode/child-session"

export type Session = {
  readonly id: string
  readonly parentID: string
  readonly depth: number
  readonly title?: string
}

export type Event =
  | { readonly type: "update"; readonly update: SessionUpdate }
  | {
      readonly type: "status"
      readonly status: "created" | "running" | "completed" | "failed" | "interrupted"
      readonly error?: { readonly type: string; readonly message: string }
    }
  | { readonly type: "model"; readonly model: Model.Ref }
  /** The child's own running total, without its descendants: each one replaces the last. */
  | { readonly type: "usage"; readonly tokens: TokenUsage.Info }

export type Update = {
  readonly rootSessionId: string
  readonly childSessionId: string
  readonly parentSessionId: string
  readonly depth: number
  readonly title?: string
} & Event

export function update(rootSessionID: string, child: Session, event: Event): Update {
  return {
    rootSessionId: rootSessionID,
    childSessionId: child.id,
    parentSessionId: child.parentID,
    depth: child.depth,
    ...(child.title ? { title: child.title } : {}),
    ...event,
  }
}

export function project(sessionUpdate: SessionUpdate, child: Session) {
  const projected = { ...sessionUpdate }
  projected._meta = { ...projected._meta, ...meta(child) }
  if (projected.sessionUpdate === "tool_call" || projected.sessionUpdate === "tool_call_update") {
    projected.toolCallId = toolCallID(child, projected.toolCallId)
    if (projected.title) projected.title = prefixTitle(child, projected.title)
  }
  return projected
}

export function meta(child: Session) {
  return {
    [MetaKey]: {
      id: child.id,
      parentID: child.parentID,
      depth: child.depth,
      ...(child.title ? { title: child.title } : {}),
    },
  }
}

export function toolCallID(child: Session | undefined, id: string) {
  return child ? `${child.id}:${id}` : id
}

export function prefixTitle(child: Session | undefined, value: string) {
  return child?.title ? `${child.title}: ${value}` : value
}

export * as ACPChild from "./child"
