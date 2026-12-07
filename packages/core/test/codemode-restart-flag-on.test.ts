// @tear-no-dst
import path from "node:path"
import { describe, expect, test } from "bun:test"
import { findTearBinary } from "@anomaly/tear/dst"
import { BUG_DROPPED_RESPONSE, BUG_FLAG_ON } from "../models/codemode-restart-flag-on.tear"

const MODEL_FILE = path.join(import.meta.dir, "..", "models", "codemode-restart-flag-on.tear.ts")
const TEAR_BIN = findTearBinary(import.meta.dir)

const DEFAULT_CI_RUNS = 3
const DEFAULT_CI_STEPS = 10

interface TearReport {
  readonly status: string
  readonly passed?: number
  readonly failed?: number
  readonly reproducedFailure?: boolean
  readonly maskedBugs?: Readonly<Record<string, number>>
  readonly failure?: {
    readonly replayToken: string
    readonly origin: { readonly operator: string }
    readonly steps: readonly unknown[]
  } | null
}

async function runTear(args: readonly string[]): Promise<TearReport> {
  const child = Bun.spawn({
    cmd: [TEAR_BIN, "test", MODEL_FILE, "--test", "codemode-restart-flag-on", "--jobs", "1", ...args, "--json"],
    cwd: path.join(import.meta.dir, ".."),
    stdout: "pipe",
    stderr: "pipe",
  })
  const kill = () => child.kill("SIGTERM")
  process.once("SIGINT", kill)
  process.once("SIGTERM", kill)
  try {
    const [stdout, stderr, exitCode] = await Promise.all([
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
      child.exited,
    ])
    try {
      return JSON.parse(stdout) as TearReport
    } catch {
      throw new Error(`tear exited ${exitCode} without JSON:\n${stdout}\n${stderr}`)
    }
  } finally {
    process.off("SIGINT", kill)
    process.off("SIGTERM", kill)
  }
}

const configuredRuns = () => {
  const raw = Number(process.env.CODEMODE_TEAR_RUNS ?? DEFAULT_CI_RUNS)
  return Number.isFinite(raw) && raw > 0 ? Math.floor(raw) : DEFAULT_CI_RUNS
}

const configuredSteps = () => {
  const raw = Number(process.env.CODEMODE_TEAR_MAX_STEPS ?? DEFAULT_CI_STEPS)
  return Number.isFinite(raw) && raw > 0 ? Math.floor(raw) : DEFAULT_CI_STEPS
}

describe("Code Mode restart Tear model B (full_codemode on)", () => {
  // Each Tear trial boots multiple full OpenCode server scopes across handoffs, crashes, sweeps and resumes.
  test(
    "holds durable restart invariants across seeded action sequences",
    async () => {
      const runs = configuredRuns()
      const maxSteps = configuredSteps()
      const seeds = process.env.CODEMODE_TEAR_SEEDS?.trim()
      const seed = process.env.CODEMODE_TEAR_SEED?.trim() ?? "1"
      const seedArgs = seeds ? ["--seeds", seeds] : ["--seed", seed, "--runs", String(runs)]
      const report = await runTear([...seedArgs, "--max-steps", String(maxSteps)])
      expect(report.status).toBe("pass")
    },
    Math.max(60_000, configuredRuns() * 15_000),
  )

  // Shrink trials each boot isolated server generations to minimize the planted duplicate-notice counterexample.
  // Opt in with CODEMODE_TEAR_PLANT_BUG=1: the default run only holds the fast invariants.
  test.skipIf(process.env.CODEMODE_TEAR_PLANT_BUG !== "1")(
    "detects, shrinks, and replays its planted duplicate-notice bug",
    async () => {
      const found = await runTear([
        "--seed",
        "1",
        "--runs",
        "8",
        "--max-steps",
        "6",
        "--max-trials",
        "5",
        "--bug-name",
        BUG_FLAG_ON,
      ])
      expect(found.status).toBe("fail")
      expect(found.failure?.origin.operator).toBe("assert:at-most-one-terminal-notice")
      expect(found.failure?.replayToken).toStartWith("tpbt1_")

      const replayed = await runTear(["--bug-name", BUG_FLAG_ON, "--replay", found.failure!.replayToken])
      expect(replayed.status).toBe("fail")
      expect(replayed.reproducedFailure).toBe(true)
    },
    60_000,
  )

  // A suspend must be refused exactly when the saved state still reaches a live, unread fetch body. The planted bug
  // refuses a script that dropped its response, as the collector-based check did when a collection missed it.
  test.skipIf(process.env.CODEMODE_TEAR_PLANT_BUG !== "1")(
    "detects and replays a handoff that refuses a script which dropped its fetch response",
    async () => {
      const found = await runTear([
        "--seed",
        "1",
        "--runs",
        "40",
        "--max-steps",
        "4",
        "--max-trials",
        "5",
        "--bug-name",
        BUG_DROPPED_RESPONSE,
      ])
      expect(found.status).toBe("fail")
      expect(found.failure?.origin.operator).toBe("assert:suspend-refused-iff-live-response-reachable")

      const replayed = await runTear(["--bug-name", BUG_DROPPED_RESPONSE, "--replay", found.failure!.replayToken])
      expect(replayed.status).toBe("fail")
      expect(replayed.reproducedFailure).toBe(true)
    },
    120_000,
  )
})
