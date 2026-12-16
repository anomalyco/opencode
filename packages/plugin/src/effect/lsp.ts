import type { Lsp } from "@opencode/schema/lsp"
import type { Effect } from "effect"
import type { Transform } from "./registration.js"

export interface LspEditor {
  list(): readonly Lsp.Server[]
  get(name: string): Lsp.Server | undefined
  set(server: Lsp.Server): void
  remove(name: string): void
}

export interface LspDomain {
  readonly transform: Transform<LspEditor>
  readonly reload: () => Effect.Effect<void>
  readonly status: () => Effect.Effect<readonly Lsp.Status[]>
  readonly diagnostics: (input: Lsp.DiagnosticsInput) => Effect.Effect<readonly Lsp.Diagnostic[], Lsp.Error>
  readonly definition: (input: Lsp.PositionInput) => Effect.Effect<readonly Lsp.Location[], Lsp.Error>
  readonly references: (input: Lsp.ReferencesInput) => Effect.Effect<readonly Lsp.Location[], Lsp.Error>
  readonly hover: (input: Lsp.PositionInput) => Effect.Effect<Lsp.Hover | null, Lsp.Error>
  readonly request: (input: Lsp.RequestInput) => Effect.Effect<unknown, Lsp.Error>
}
