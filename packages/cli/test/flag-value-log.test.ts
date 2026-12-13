import { expect, test } from "bun:test"
import path from "node:path"
import { isolatedEnv } from "./fixture/environment"
import { tmpdir } from "./fixture/tmpdir"

const cli = path.join(import.meta.dir, "..")

async function run(args: string[], directory: string) {
  const child = Bun.spawn(
    [process.execPath, `--config=${path.join(cli, "bunfig.toml")}`, "run", path.join(cli, "src/index.ts"), ...args],
    {
      cwd: directory,
      env: isolatedEnv(directory),
      signal: AbortSignal.timeout(45_000),
      stdout: "pipe",
      stderr: "pipe",
    },
  )
  const [code, stdout, stderr] = await Promise.all([
    child.exited,
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
  ])
  const log = await Bun.file(path.join(directory, "data", "opencode", "log", "opencode-local.log")).text()
  return { code, output: stdout + stderr, log }
}

test("logs the invalid flag value without changing the CLI error", async () => {
  await using directory = await tmpdir()
  const result = await run(["models", "--log-level", "ERROR"], directory.path)
  expect(result.code).toBe(1)
  expect(result.output).toContain("Invalid value for flag --log-level")
  const failure = result.log.split("\n").find((line) => line.includes("cli process failed"))
  expect(failure).toContain("Invalid value for flag --log-level")
  expect(failure).toContain("ERROR")
  expect(failure).toContain("fatal")
  expect(failure).not.toContain("Help requested")
}, 50_000)

test("explicit help still succeeds without a CLI error", async () => {
  await using directory = await tmpdir()
  const result = await run(["models", "--help"], directory.path)
  expect(result.code).toBe(0)
  expect(result.output).toContain("USAGE")
  expect(result.log).not.toContain("cli process failed")
}, 50_000)
