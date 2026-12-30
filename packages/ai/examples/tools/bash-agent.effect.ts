import { mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import * as path from "node:path"
import { NodeServices } from "@effect/platform-node"
// #region hero
import { Effect, Schema } from "effect"
import { ChildProcess, ChildProcessSpawner } from "effect/process"
import { AI, ai, Message, StreamEvent, tool, ToolFailure } from "@opencode/ai/effect"
import { anthropic } from "@opencode/ai/providers"
// #endregion hero

const FIXTURE_FILES = [
  "index.ts",
  "agent.ts",
  "tools.ts",
  "stream.ts",
  "loop.ts",
  "message.ts",
  "model.ts",
  "provider.ts",
  "error.ts",
  "media.ts",
  "cache.ts",
  "config.ts",
]

const ALLOWED_BINARIES = new Set(["find", "ls", "wc", "echo", "pwd", "grep", "sort", "head", "tail", "true"])

function assertSafeCommand(command: string) {
  const checked = command.replaceAll("2>/dev/null", "")
  if (/[><`$]|\.\./.test(checked)) throw new Error(`Refused unsafe fixture command: ${command}`)
  for (const segment of checked.split(/[|;&\n]+/)) {
    const words = segment.replace(/['"\\]/g, "").trim().split(/\s+/)
    const bin = words[0]
    if (bin && !ALLOWED_BINARIES.has(bin)) throw new Error(`Refused command binary "${bin}": ${command}`)
    if (
      words.some(
        (w) =>
          /^-(exec|execdir|ok|okdir|delete|fprint0?|fprintf|fls)$/.test(w) ||
          w.startsWith("/") ||
          w.startsWith("~") ||
          (bin === "sort" && /^(-o|--output)/.test(w)),
      )
    ) {
      throw new Error(`Refused unsafe fixture command: ${command}`)
    }
  }
}

function normalizeOutput(raw: string, cwd: string) {
  const real = realpathSync(cwd)
  const lsLong = /^[-dlcbps][rwxstST-]{9}[@+.]?\s+\d+\s+\S+\s+\S+\s+\d+\s+\w+\s+\d+\s+[\d:]+\s+(.+)$/
  const lines = raw
    .replaceAll(real, "/workspace")
    .replaceAll(cwd, "/workspace")
    .trim()
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => !/^total \d+$/.test(line))
    .map((line) => lsLong.exec(line)?.[1] ?? line)
  const head = lines.filter((line) => !line.startsWith("./"))
  const files = lines.filter((line) => line.startsWith("./")).toSorted()
  return [...head, ...files].join("\n")
}

const runInFixture = (command: string, cwd: string) =>
  Effect.gen(function* () {
    yield* Effect.try({
      try: () => assertSafeCommand(command),
      catch: (error) => new ToolFailure({ message: String(error) }),
    })
    const spawner = yield* ChildProcessSpawner.ChildProcessSpawner
    const output = yield* spawner.string(ChildProcess.make("sh", ["-c", command], { cwd }))
    return normalizeOutput(output, cwd)
  }).pipe(
    Effect.provide(NodeServices.layer),
    Effect.mapError((error) => (error instanceof ToolFailure ? error : new ToolFailure({ message: String(error) }))),
  )

// #region bash-agent
export const program = Effect.acquireUseRelease(
  Effect.sync(() => {
    const dir = mkdtempSync(path.join(tmpdir(), "opencode-ai-bash-"))
    mkdirSync(path.join(dir, "src"))
    writeFileSync(path.join(dir, "package.json"), '{"name":"demo"}\n')
    for (const name of FIXTURE_FILES) writeFileSync(path.join(dir, "src", name), "")
    return dir
  }),
  (dir) =>
    Effect.gen(function* () {
      const bash = tool({
        name: "bash",
        description: "Run a shell command",
        input: Schema.Struct({ command: Schema.String }),
        execute: ({ command }) => runInFixture(command, dir),
      })

      const result = yield* ai
        .loop({
          model: anthropic().model("claude-sonnet-5"),
          prompt: "How many TypeScript files are in this repo?",
          tools: [bash],
        })
        .pipe(StreamEvent.collect)
      return Message.text(result.message)
    }),
  (dir) => Effect.sync(() => rmSync(dir, { recursive: true, force: true })),
)
// #endregion bash-agent

export function heroExample() {
  // #region hero
  const bash = tool({
    name: "bash",
    description: "Run a shell command",
    input: Schema.Struct({ command: Schema.String }),
    execute: ({ command }) =>
      Effect.gen(function* () {
        const spawner = yield* ChildProcessSpawner.ChildProcessSpawner
        return yield* spawner.string(
          ChildProcess.make("sh", ["-c", command]),
        )
      }).pipe(
        Effect.provide(NodeServices.layer),
        Effect.mapError((error) => new ToolFailure({ message: String(error) })),
      ),
  })

  const result = ai
    .loop({
      model: anthropic().model("claude-sonnet-5"),
      prompt: "How many TypeScript files are in this repo?",
      tools: [bash],
    })
    .pipe(
      StreamEvent.collect,
      Effect.map((r) => Message.text(r.message)),
    )

  return Effect.runPromise(
    result.pipe(Effect.provide(AI.layerFetch)),
  )
  // #endregion hero
}

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))