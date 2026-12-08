import type { VcsApi } from "@opencode/client/effect/api"
import type { FileDiff } from "@opencode/schema/file-diff"
import type { Vcs } from "@opencode/schema/vcs"
import type { Effect } from "effect"
import type { Transform } from "./registration.js"

export interface VcsScope {
  readonly directory: string
  readonly worktree: string
  readonly canonical: string
  readonly store?: string
}

export interface VcsBranchesInput extends VcsScope {
  readonly search?: string
  readonly limit?: number
}

export interface VcsDiffInput extends VcsScope {
  readonly mode: Vcs.Mode
  readonly base?: string
  readonly context: number
  readonly maxOutputBytes: number
  readonly untracked?: Vcs.Untracked
}

export interface VcsGraphInput extends VcsScope {
  /** How many of the newest visible commits to skip. Defaults to 0. */
  readonly skip?: number
  /** The most commits to return. Providers default to a page of 50. */
  readonly limit?: number
}

export interface VcsDefinition {
  readonly id: string
  readonly name: string
  readonly init?: (input: VcsScope) => Effect.Effect<void, unknown>
  readonly info: (input: VcsScope) => Effect.Effect<Vcs.Info, unknown>
  readonly base?: (input: VcsScope) => Effect.Effect<Vcs.Base | null, unknown>
  readonly branches: (input: VcsBranchesInput) => Effect.Effect<Vcs.BranchList, unknown>
  readonly status: (input: VcsScope) => Effect.Effect<readonly Vcs.FileStatus[], unknown>
  readonly diff: (input: VcsDiffInput) => Effect.Effect<readonly FileDiff.Info[], unknown>
  /**
   * A page of visible commit history, newest first, for a provider that can read it. Omit for providers without a
   * commit graph; `vcs.graph` then answers null instead of failing.
   */
  readonly graph?: (input: VcsGraphInput) => Effect.Effect<Vcs.GraphPage | null, unknown>
}

export interface VcsDomain extends Omit<VcsApi<unknown>, "init"> {
  readonly transform: Transform<VcsEditor>
  readonly reload: () => Effect.Effect<void>
}

export interface VcsEditor {
  add(definition: VcsDefinition): void
  readonly default: {
    get(): string | undefined
    set(selection: string): void
  }
}
