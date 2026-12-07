import { Schema } from "effect"
import { type Diagnostic, DiagnosticKind } from "./codemode.js"

/** A language diagnostic as Code Mode's: a kind a host function made up with `Host.fail` becomes `ExecutionFailure`. */
export const diagnostic = (error: Omit<Diagnostic, "kind"> & { readonly kind: string }): Diagnostic => ({
  ...error,
  kind: Schema.is(DiagnosticKind)(error.kind) ? error.kind : "ExecutionFailure",
})
