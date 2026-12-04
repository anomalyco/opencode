import type { WorktreeApi } from "@opencode/client/effect/api"
import type { AbsolutePath } from "@opencode/schema/schema"
import type { Effect } from "effect"
import type { WorktreeCreateInput, WorktreeEntry, WorktreeRemoveInput, WorktreeResult } from "../worktree.js"
import type { Transform } from "./registration.js"

export interface WorktreeDefinition {
  readonly id: string
  readonly create: (input: WorktreeCreateInput) => Effect.Effect<WorktreeResult, unknown>
  readonly remove: (input: WorktreeRemoveInput) => Effect.Effect<void, unknown>
  readonly list: (sourceDirectory: string) => Effect.Effect<readonly WorktreeEntry[], unknown>
}

export interface WorktreeEditor {
  /** Registers an implementation and selects it as the default. Later active registrations win. */
  add(definition: WorktreeDefinition): void
}

export interface WorktreeDomain extends WorktreeApi<unknown> {
  // Server-side callers can pin the directory `Worktree.destination` authorized: the create uses exactly
  // that directory or fails with DestinationTakenError instead of falling back to an unapproved sibling.
  // Not part of the HTTP API; remote plugins cannot pass it.
  readonly create: (
    input: Parameters<WorktreeApi<unknown>["create"]>[0],
    options?: { readonly exact?: AbsolutePath },
  ) => ReturnType<WorktreeApi<unknown>["create"]>
  readonly transform: Transform<WorktreeEditor>
  readonly reload: () => Effect.Effect<void>
}
