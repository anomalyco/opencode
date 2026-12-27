export * as SessionSystemPrompt from "./system-prompt.js"

import PROMPT from "./runner/prompt/system.txt"

export const PARALLEL_TOOLS_LINE =
  "- Run independent tool calls in parallel. They run at the same time, so they can't depend on each other."

export const CODEMODE_PARALLEL_LINE = [
  "- Call `# Code Mode` entries only inside `execute` as `await tools.<name>(input)`; direct calls fail.",
  "- In Code Mode, every call is a full model turn, so don't spend one on a single read, search, or shell command. Batch everything a decision needs into one script: run independent calls concurrently with `Promise.allSettled` (one failure won't cancel the rest), and run dependent steps sequentially in the same script. Start a new call only when the next step depends on inspecting the result first:",
  "  ```js",
  "  const [first, second] = await Promise.allSettled([readOneThing(), searchAnother()])",
  "  ```",
].join("\n")

export function make(tools: string[]) {
  return render(PROMPT, tools)
}

export function render(prompt: string, tools: string[]) {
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
      "- Use the edit tool for targeted changes to existing text files. It replaces the exact text in `oldString` with `newString`, and the values must differ. By default, `oldString` must occur exactly once. If it occurs multiple times, include more surrounding context to make it unique or set `replaceAll` to true to replace every occurrence. For a large block, prefer `startLine`/`endLine` (1-based, inclusive, as shown by Read) with only `newString` and no `oldString`, instead of reproducing the whole block verbatim; omit `endLine` to insert before `startLine`.",
    )
  }
  return prompt.replace("${OPENCODE_TOOL_GUIDANCE}", instructions.join("\n"))
}
