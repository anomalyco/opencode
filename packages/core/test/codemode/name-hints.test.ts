import { describe, expect, test } from "bun:test"
import { CodeMode } from "@opencode/codemode"
import { CodeModeNameHints } from "@opencode/core/codemode/name-hints"
import { Effect } from "effect"

const hint = async (code: string, program: { inputs?: boolean; repl?: boolean } = {}) => {
  const result = await Effect.runPromise(CodeMode.execute({ code }))
  if (result.ok) throw new Error("expected a failure")
  const explained = CodeModeNameHints.explain(result.error, {
    code,
    inputs: program.inputs ?? false,
    repl: program.repl ?? false,
  })
  return explained.message.slice(result.error.message.length)
}

describe("CodeModeNameHints.explain", () => {
  test("says `inputs` only holds this call's input blocks", async () => {
    expect(await hint("return inputs.readme")).toStartWith("\n`inputs` only holds the `// @input:` blocks")
  })

  test("names a Node or browser global the runtime lacks", async () => {
    expect(await hint("return process.env.HOME")).toStartWith("\n`process` is a Node or browser global")
  })

  test("points a shell variable in a template literal at JavaScript interpolation", async () => {
    expect(await hint("const cmd = `echo ${PIPESTATUS}`")).toStartWith(
      "\n`${PIPESTATUS}` in a template literal is JavaScript",
    )
  })

  test("falls back to the globalThis hint in a REPL cell, and to none outside it", async () => {
    expect(await hint("return picks", { repl: true })).toStartWith("\nIf an earlier call set globalThis.picks")
    expect(await hint("return `${picks}`", { repl: true })).toStartWith("\nIf an earlier call set globalThis.picks")
    expect(await hint("return picks")).toBe("")
  })

  test("names a host global a REPL cell tried to declare", () => {
    const error = {
      kind: "ParseError" as const,
      message: "Cannot declare top-level 'path' because it is a host global.",
    }
    expect(CodeModeNameHints.explain(error, { code: "const path = 'a'", inputs: false, repl: true }).message).toEndWith(
      "\n`path` is a built-in global here (Node's path module); name your variable something else, such as `file` or `p`.",
    )
  })
})
