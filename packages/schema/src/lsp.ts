export * as Lsp from "./lsp.js"

import { Schema } from "effect"
import { optional } from "./schema.js"

export const Server = Schema.Struct({
  name: Schema.String,
  command: Schema.String.pipe(Schema.Array),
  extensions: Schema.String.pipe(Schema.Array).pipe(optional),
  markers: Schema.String.pipe(Schema.Array).pipe(optional),
  languageIds: Schema.Record(Schema.String, Schema.String).pipe(optional),
  env: Schema.Record(Schema.String, Schema.String).pipe(optional),
  initialization: Schema.Record(Schema.String, Schema.Unknown).pipe(optional),
  refresh: Schema.Literals(["reopen", "change"]).pipe(optional),
}).annotate({ identifier: "LSP.Server" })
export interface Server extends Schema.Schema.Type<typeof Server> {}

export const Position = Schema.Struct({
  line: Schema.Number,
  character: Schema.Number,
}).annotate({ identifier: "LSP.Position" })
export interface Position extends Schema.Schema.Type<typeof Position> {}

export const Range = Schema.Struct({
  start: Position,
  end: Position,
}).annotate({ identifier: "LSP.Range" })
export interface Range extends Schema.Schema.Type<typeof Range> {}

export const Diagnostic = Schema.Struct({
  range: Range,
  severity: Schema.Number.pipe(optional),
  code: Schema.Union([Schema.String, Schema.Number]).pipe(optional),
  source: Schema.String.pipe(optional),
  message: Schema.String,
}).annotate({ identifier: "LSP.Diagnostic" })
export interface Diagnostic extends Schema.Schema.Type<typeof Diagnostic> {}

export const Location = Schema.Struct({
  uri: Schema.String,
  range: Range,
}).annotate({ identifier: "LSP.Location" })
export interface Location extends Schema.Schema.Type<typeof Location> {}

export const Hover = Schema.Struct({
  contents: Schema.Unknown,
  range: Range.pipe(optional),
}).annotate({ identifier: "LSP.Hover" })
export interface Hover extends Schema.Schema.Type<typeof Hover> {}

export const Status = Schema.Struct({
  name: Schema.String,
  running: Schema.Number,
}).annotate({ identifier: "LSP.Status" })
export interface Status extends Schema.Schema.Type<typeof Status> {}

export const DiagnosticsInput = Schema.Struct({
  file: Schema.String,
  timeoutMs: Schema.Number.pipe(optional),
}).annotate({ identifier: "LSP.DiagnosticsInput" })
export interface DiagnosticsInput extends Schema.Schema.Type<typeof DiagnosticsInput> {}

export const PositionInput = Schema.Struct({
  file: Schema.String,
  /** One-based line number. */
  line: Schema.Number,
  /** One-based column number. */
  character: Schema.Number,
}).annotate({ identifier: "LSP.PositionInput" })
export interface PositionInput extends Schema.Schema.Type<typeof PositionInput> {}

export const ReferencesInput = Schema.Struct({
  file: Schema.String,
  /** One-based line number. */
  line: Schema.Number,
  /** One-based column number. */
  character: Schema.Number,
  includeDeclaration: Schema.Boolean.pipe(optional),
}).annotate({ identifier: "LSP.ReferencesInput" })
export interface ReferencesInput extends Schema.Schema.Type<typeof ReferencesInput> {}

export const RequestInput = Schema.Struct({
  file: Schema.String,
  method: Schema.String,
  /** One-based line number, when the request targets a position. */
  line: Schema.Number.pipe(optional),
  /** One-based column number, when the request targets a position. */
  character: Schema.Number.pipe(optional),
  params: Schema.Unknown.pipe(optional),
  timeoutMs: Schema.Number.pipe(optional),
}).annotate({ identifier: "LSP.RequestInput" })
export interface RequestInput extends Schema.Schema.Type<typeof RequestInput> {}

export class Error extends Schema.TaggedError<Error>()("LSP.Error", {
  message: Schema.String,
  server: Schema.String.pipe(optional),
  file: Schema.String.pipe(optional),
}) {}
