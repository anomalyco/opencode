import fs from "fs/promises"
import path from "path"
import { tmpdir } from "../test/fixture/tmpdir"

const args = process.argv.slice(2)
const hasPositional = args.some((arg) => !arg.startsWith("-"))
const singleProcess =
  hasPositional ||
  args.some(
    (arg) =>
      arg === "--coverage" ||
      arg === "--watch" ||
      arg === "--isolate" ||
      arg.startsWith("--reporter") ||
      arg.startsWith("--parallel") ||
      arg.startsWith("--shards"),
  )

async function createIsolatedEnv(prefix: string) {
  const directory = await tmpdir(prefix)
  const home = directory.path
  const temporary = path.join(home, "tmp")
  await fs.mkdir(temporary)

  const environment = {
    ...Object.fromEntries(
      Object.entries(process.env).filter(([name]) => {
        if (process.env.RECORD === "true" && name === "OPENAI_API_KEY") return true
        if (
          /^(?:AWS|AZURE|GOOGLE|GCP|GCLOUD|VERTEX|OPENAI|ANTHROPIC|GEMINI|XAI|CLOUDFLARE|CF_AIG|SNOWFLAKE|AICORE|GITLAB|NPM_CONFIG)_/i.test(
            name,
          )
        ) {
          return false
        }
        return !/(?:^|_)(?:API_KEY|AUTHORIZATION|TOKEN|SECRET|PASSWORD|CREDENTIALS?)$/i.test(name)
      }),
    ),
    HOME: home,
    OPENCODE_TEST_HOME: home,
    XDG_CONFIG_HOME: path.join(home, ".config"),
    XDG_DATA_HOME: path.join(home, ".local", "share"),
    XDG_CACHE_HOME: path.join(home, ".cache"),
    XDG_STATE_HOME: path.join(home, ".local", "state"),
    OPENCODE_CONFIG_DIR: path.join(home, ".config", "opencode"),
    OPENCODE_CONFIG: undefined,
    OPENCODE_CONFIG_CONTENT: undefined,
    TMPDIR: temporary,
    ...(process.platform === "win32" ? { USERPROFILE: home, TMP: temporary, TEMP: temporary } : {}),
  }

  return { directory, environment }
}

if (singleProcess) {
  const { directory, environment } = await createIsolatedEnv("oc-")
  await using _cleanup = directory
  const child = Bun.spawn({
    // The 30s default timeout matches cli and tui; npm.test's Git package installs ran past Bun's 5s default on Windows.
    cmd: [process.execPath, "test", "--only-failures", "--timeout=30000", ...args],
    env: environment,
    stdin: "inherit",
    stdout: "inherit",
    stderr: "inherit",
  })
  const interrupt = () => child.kill("SIGINT")
  const terminate = () => child.kill("SIGTERM")
  process.once("SIGINT", interrupt)
  process.once("SIGTERM", terminate)
  const result = await child.exited
  process.off("SIGINT", interrupt)
  process.off("SIGTERM", terminate)
  process.exitCode = result
} else {
  const glob = new Bun.Glob("**/*.test.{ts,tsx}")
  const files = (await Array.fromAsync(glob.scan({ cwd: process.cwd() })))
    .filter((file) => !file.startsWith("node_modules/") && !file.startsWith("dist/") && !file.includes("/node_modules/"))
    .sort()

  const maxShards = process.platform === "win32" ? 2 : 3
  const shardCount = files.length >= 100 ? maxShards : files.length >= 8 ? 2 : 1
  const shards = Array.from({ length: shardCount }, (_, index) =>
    files.filter((_, fileIndex) => fileIndex % shardCount === index),
  ).filter((shard) => shard.length > 0)

  const children: Bun.Subprocess[] = []
  const interrupt = () => children.forEach((child) => child.kill("SIGINT"))
  const terminate = () => children.forEach((child) => child.kill("SIGTERM"))
  process.once("SIGINT", interrupt)
  process.once("SIGTERM", terminate)

  const results = await Promise.all(
    shards.map(async (shardFiles, index) => {
      const { directory, environment } = await createIsolatedEnv(`oc-s${index}-`)
      await using _cleanup = directory
      const child = Bun.spawn({
        cmd: [process.execPath, "test", "--only-failures", "--timeout=30000", ...args, ...shardFiles],
        env: environment,
        stdin: "ignore",
        stdout: shardCount === 1 ? "inherit" : "pipe",
        stderr: shardCount === 1 ? "inherit" : "pipe",
      })
      children.push(child)
      if (shardCount === 1) return { code: await child.exited, stdout: "", stderr: "" }
      const [code, stdout, stderr] = await Promise.all([
        child.exited,
        new Response(child.stdout).text(),
        new Response(child.stderr).text(),
      ])
      return { code, stdout, stderr }
    }),
  )

  process.off("SIGINT", interrupt)
  process.off("SIGTERM", terminate)

  if (shardCount > 1) {
    for (const result of results) {
      if (result.stdout) process.stdout.write(result.stdout)
      if (result.stderr) process.stderr.write(result.stderr)
    }
  }
  process.exitCode = results.find((result) => result.code !== 0)?.code ?? 0
}