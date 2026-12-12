// #region hero
import { exec } from "node:child_process"
import { promisify } from "node:util"
import { Schema } from "effect"
import { ai, tool } from "@opencode/ai"
import { anthropic } from "@opencode/ai/providers"
// #endregion hero
import { mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import * as path from "node:path"
import { AI, Message } from "@opencode/ai"

// #region hero
const run = promisify(exec)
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

async function runInFixture(command: string, cwd: string) {
  assertSafeCommand(command)
  const { stdout } = await run(command, { cwd, encoding: "utf8" })
  return normalizeOutput(stdout, cwd)
}

export async function main(fetch?: typeof globalThis.fetch) {
  const client = fetch ? AI.make({ fetch }) : ai
  const dir = mkdtempSync(path.join(tmpdir(), "opencode-ai-bash-"))
  mkdirSync(path.join(dir, "src"))
  writeFileSync(path.join(dir, "package.json"), '{"name":"demo"}\n')
  for (const name of FIXTURE_FILES) writeFileSync(path.join(dir, "src", name), "")

  try {
    const ai = client
    // #region bash-agent
    const bash = tool({
      name: "bash",
      description: "Run a shell command",
      input: Schema.Struct({ command: Schema.String }),
      execute: ({ command }) => runInFixture(command, dir),
    })

    const result = await ai.collect(
      ai.loop({
        model: anthropic().model("claude-sonnet-5"),
        prompt: "How many TypeScript files are in this repo?",
        tools: [bash],
      }),
    )
    // #endregion bash-agent
    return Message.text(result.message)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
}

export async function heroExample() {
  // #region hero
  const bash = tool({
    name: "bash",
    description: "Run a shell command",
    input: Schema.Struct({ command: Schema.String }),
    execute: async ({ command }) => (await run(command)).stdout,
  })

  const result = await ai.collect(
    ai.loop({
      model: anthropic().model("claude-sonnet-5"),
      prompt: "How many TypeScript files are in this repo?",
      tools: [bash],
    }),
  )
  // #endregion hero
  return result
}

if (import.meta.main) console.log(await main())