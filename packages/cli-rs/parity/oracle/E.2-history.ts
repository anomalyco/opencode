// P-FILE helper for E.2, driven by crates/tui/tests/all/prompt.rs. Run it from
// <ts-root>/packages/tui with OpenTUI's Solid preload, as parity/lib/provider.ts says.
//
//   bun E.2-history.ts <ts-root> <state> [scope session directory]    stdin: [op]; the real PromptHistoryProvider on
//                                                                    <state>, and a composer that recalls only the given
//                                                                    scope's entries (default: every session's)
//
// An op is {move: [direction, input]}, which prints the entry's text or null, or {append: entry, target?, directory?},
// which records the entry under the session <target> and project directory <directory>. The provider loads
// <state>/prompt-history.jsonl first, which rewrites the file as TypeScript serializes it. Prints one JSON array of
// results.

import { existsSync, readFileSync } from "node:fs"
import { countWrites, mount, until, writtenLines } from "../lib/provider"

const [root, state, scope, session, directory] = process.argv.slice(2)
if (!root || !state) throw new Error("usage: E.2-history.ts <ts-root> <state> [scope session directory]")

// The load's rewrite (`writeText`, a `writeFile`) is not awaited, and an append that lands before it ends is
// lost. Neither the file's time nor its text tells when it ended: a rewrite of the same entries writes the same
// bytes and then truncates. So the writes are counted.
const writes = countWrites(["writeFile"])
const ops = await Bun.stdin.json()

// What the provider reads on mount, read before its rewrite can change the file.
const file = `${state}/prompt-history.jsonl`
const before = existsSync(file) ? readFileSync(file, "utf8") : ""
const { app, value: history } = await mount<{
  move(direction: 1 | -1, input: string): { text: string } | undefined
  append(target: string | undefined, directory: string | undefined, item: unknown): void
}>(
  root,
  "./prompt/history",
  "PromptHistoryProvider",
  "usePromptHistory",
  { cwd: state, home: state, state, worktree: state },
  [() => ({ scope: scope ?? "global", sessionID: session, directory })],
)
const output: unknown[] = []
// Leaving the renderer alive on a thrown error lets Bun exit 0 instead of reporting failure.
try {
  // The provider rewrites a file with entries once it has loaded them: wait until that write has ended. The scope may
  // have no entries to recall, so a move cannot tell when they are in.
  if (before.trim()) await until("the load's rewrite", () => writes.started > 0 && writes.pending === 0)

  for (const op of ops) {
    if (op.move) output.push(history.move(op.move[0], op.move[1])?.text ?? null)
    if (op.append) history.append(op.target, op.directory, op.append)
  }
  // Appends write asynchronously: wait until the file ends with them.
  const appended: string[] = ops.flatMap((op: { append?: { text: string } }) => (op.append ? [op.append.text] : []))
  if (appended.length > 0) {
    await until("the appends", async () => {
      const lines = await writtenLines(file)
      const last = lines.slice(-appended.length).map((line) => JSON.parse(line).text)
      return last.length === appended.length && last.every((text, index) => text === appended[index])
    })
  }
} finally {
  app.renderer.destroy()
}
console.log(JSON.stringify(output))
