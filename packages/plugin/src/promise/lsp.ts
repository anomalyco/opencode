import type { Lsp } from "@opencode/schema/lsp"
import type { Transform } from "./registration.js"

export interface LspEditor {
  list(): readonly Lsp.Server[]
  get(name: string): Lsp.Server | undefined
  set(server: Lsp.Server): void
  remove(name: string): void
}

export interface LspDomain {
  readonly transform: Transform<LspEditor>
  readonly reload: () => Promise<void>
  readonly status: () => Promise<readonly Lsp.Status[]>
  readonly diagnostics: (input: Lsp.DiagnosticsInput) => Promise<readonly Lsp.Diagnostic[]>
  readonly definition: (input: Lsp.PositionInput) => Promise<readonly Lsp.Location[]>
  readonly references: (input: Lsp.ReferencesInput) => Promise<readonly Lsp.Location[]>
  readonly hover: (input: Lsp.PositionInput) => Promise<Lsp.Hover | null>
  readonly request: (input: Lsp.RequestInput) => Promise<unknown>
}
