import { Brand, Result } from "effect"
import { parseProgram } from "psychoscript/effect"
import type { Diagnostic } from "./codemode.js"

/** A Code Mode program that parsed cleanly and is ready to execute. */
export type Parsed = {
  readonly code: string
} & Brand.Brand<"@opencode/codemode/Parsed">

const Parsed = Brand.nominal<Parsed>()

/**
 * Parses a Code Mode program without running it. Empty code and syntax errors return the same `Diagnostic` that
 * `execute` produces; a program that parses can still fail later at runtime.
 */
export const parse = (code: string): Result.Result<Parsed, Diagnostic> => {
  if (code.trim().length === 0) return Result.fail({ kind: "ParseError", message: "Code cannot be empty." })
  const parsed = parseProgram(code)
  if (!parsed.ok) return Result.fail(parsed.error as Diagnostic)
  return Result.succeed(Parsed({ code }))
}

export const source = (code: string | Parsed): string => (typeof code === "string" ? code : code.code)
