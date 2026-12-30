export * as SessionSystemPrompt from "./system-prompt.js"

import { Effect, Schema } from "effect"
import { Instructions } from "../instructions/index.js"
import type { Tool } from "../tool.js"
import PROMPT from "./runner/prompt/system.txt"

export const BASE_PROMPT = PROMPT

export const PARALLEL_TOOLS_LINE =
  "- Run independent tool calls in parallel. They run at the same time, so they can't depend on each other."

export const CODEMODE_PARALLEL_LINE = [
  "- Call `# Code Mode` entries only inside `execute` as `await tools.<name>(input)`; direct calls fail.",
  "- Never run a single-call `execute` script when you already know another call you need. Combine independent calls in one `Promise.allSettled` (all tool calls run concurrently; one failure won't cancel the rest), and put all ready edits plus their check command in the same script. Do not make speculative extra calls, and do not emit parallel `execute` calls in one turn:",
  "  ```js",
  "  const [a, b] = await Promise.allSettled([readOneThing(), searchAnother()])",
  "  return [a, b]",
  "  ```",
].join("\n")

const key = Instructions.Key.make("core/tool-guidance")
const codec = Schema.toCodecJson(Schema.String)

/** Guidance for the built-in tools a session offers, directly or inside Code Mode. None without a snapshot. */
export const instructions = (snapshot?: Pick<Tool.Snapshot, "definitions" | "codeModeCatalog">): Instructions.List => {
  const tools = snapshot
    ? [...snapshot.definitions, ...(snapshot.codeModeCatalog?.tools ?? [])].flatMap((tool) =>
        tool.type === "tool" ? [tool.name] : [],
      )
    : []
  const instructions: string[] = []
  if (tools.includes("shell")) {
    instructions.push(
      "- Prefer dedicated tools over shell commands; fall back to the shell when a tool cannot do what you need.",
      "- Do not chain shell commands with separators like `echo \"====\";` or `printf '---'`; the output becomes noisy in a way that makes the user's side of the conversation worse.",
    )
  }
  if (tools.includes("write")) {
    instructions.push(
      "- Use the write tool to create files or completely replace their content. Prefer using the edit tool for targeted changes.",
    )
  }
  if (tools.includes("edit")) {
    instructions.push(
      "- Use the edit tool for targeted changes to existing text files. It replaces the exact text in `oldString` with `newString`, and the values must differ. By default, `oldString` must occur exactly once. If it occurs multiple times, include more surrounding context to make it unique or set `replaceAll` to true to replace every occurrence.",
    )
  }
  return Instructions.make({
    key,
    codec,
    read: Effect.succeed(instructions.length > 0 ? instructions.join("\n") : Instructions.removed),
    render: {
      initial: (text) => `# Tool guidance\n${text}`,
      changed: (_, current) => `These tool guidelines replace the previous ones:\n${current}`,
      removed: () => "The previous tool guidelines no longer apply.",
    },
  })
}
