import { scriptPath } from "../path.ts"

// Generates the plugin contract schema from its Rust types.
import { format, resolveConfig } from "prettier"

const root = scriptPath(import.meta.url, "../..")
const proc = Bun.spawnSync(
  ["cargo", "run", "-q", "-p", "opencode-plugin-abi", "--example", "schema"],
  { cwd: root, stdout: "pipe", stderr: "inherit" },
)
if (proc.exitCode !== 0) process.exit(proc.exitCode ?? 1)
const file = scriptPath(import.meta.url, "../../crates/plugin-abi/schema/v2.json")
const text = proc.stdout.toString()
await Bun.write(file, await format(text, { ...(await resolveConfig(file)), parser: "json" }))
console.log(`plugin-schema: ${Object.keys(JSON.parse(text).$defs).length} definitions`)
