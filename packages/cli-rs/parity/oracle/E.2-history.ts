// P-FILE helper for E.2, driven by crates/tui/tests/all/prompt.rs. Run it from
// <ts-root>/packages/tui with OpenTUI's Solid preload, as parity/lib/provider.ts says.
//
//   bun E.2-history.ts <ts-root> <state> [session]    stdin: [op]; the real PromptHistoryProvider on <state>, and a
//                                                      composer that recalls only <session>'s entries, if given
//
// An op is {move: [direction, input]}, which prints the entry's text or null, or {append: entry, target?}, which
// records the entry under the session <target>. The provider loads <state>/prompt-history.jsonl first, which rewrites
// the file as TypeScript serializes it. Prints one JSON array of results.

import { existsSync, readFileSync } from "node:fs"
import { countWrites, mount, until } from "../lib/provider"

const [root, state, session] = process.argv.slice(2)
if (!root || !state) throw new Error("usage: E.2-history.ts <ts-root> <state> [session]")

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
  append(target: string | undefined, item: unknown): void
}>(
  root,
  "./prompt/history",
  "PromptHistoryProvider",
  "usePromptHistory",
  { cwd: state, home: state, state, worktree: state },
  [() => session],
)
// The provider rewrites a file with entries once it has loaded them: wait until that write has ended.
if (before.trim()) await until("the load's rewrite", () => writes.started > 0 && writes.pending === 0)

const output: unknown[] = []
for (const op of ops) {
  if (op.move) output.push(history.move(op.move[0], op.move[1])?.text ?? null)
  if (!op.append) continue
  history.append(op.target, op.append)
  // An append writes asynchronously, and two in flight can land in either order: wait until the file ends with it.
  await until("the append", async () => {
    // A fresh handle: a `BunFile` can keep the size it first saw.
    const lines = (await Bun.file(file).text()).split("\n").filter(Boolean)
    return lines.length > 0 && JSON.parse(lines.at(-1)!).text === op.append.text
  })
}
app.renderer.destroy()
console.log(JSON.stringify(output))
