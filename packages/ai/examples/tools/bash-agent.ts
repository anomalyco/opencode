// #region hero
import { execSync } from "node:child_process"
import { z } from "zod"
import { ai, Message, tool } from "@opencode/ai"
import { anthropic } from "@opencode/ai/providers"
// #endregion hero
import { mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import * as path from "node:path"
import { AI } from "@opencode/ai"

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

function runInFixture(command: string, cwd: string) {
  assertSafeCommand(command)
  return normalizeOutput(execSync(command, { cwd, encoding: "utf8" }), cwd)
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
    const model = anthropic().model("claude-sonnet-5")

    const bash = tool({
      name: "bash",
      description: "Run a shell command",
      input: z.strictObject({ command: z.string() }),
      execute: async ({ command }) => runInFixture(command, dir),
    })

    let answer = ""
    const prompt = "How many TypeScript files are in this repo?"
    for await (const e of ai.loop({ model, prompt, tools: [bash] })) {
      if (e.type === "finish" && e.message) answer = Message.text(e.message)
    }
    // #endregion bash-agent
    return answer
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
}

export async function heroExample() {
  // #region hero
  const model = anthropic().model("claude-sonnet-5")

  const bash = tool({
    name: "bash",
    description: "Run a shell command",
    input: z.object({ command: z.string() }),
    execute: async ({ command }) =>
      execSync(command, { encoding: "utf8" }),
  })

  const prompt = "How many TypeScript files are in this repo?"
  for await (const e of ai.loop({ model, prompt, tools: [bash] })) {
    if (e.type === "tool-call") console.log(e.name, e.input)
    if (e.type === "finish" && e.message) {
      console.log(Message.text(e.message))
    }
  }
  // #endregion hero
}

if (import.meta.main) console.log(await main())