// Regenerates the files derived from the HTTP API: packages/client's `generate` runs it after the TS client.
// api.ts formats with rustfmt; without it a local run skips the Rust files instead of failing the TS client. CI always runs it.
import { scriptPath } from "./path.ts"

const root = scriptPath(import.meta.url, "..")
const scripts = ["script/gen/api.ts", "script/gen/flags.ts", "script/gen/plugin-types-ts.ts", "script/gen/js-host.ts"]

if (!process.env.CI && !Bun.which("rustfmt", { cwd: root })) {
  console.warn("generate:api: rustfmt not found, skipping the Rust client's API files (install rustup to regenerate them)")
  process.exit(0)
}
for (const script of scripts) {
  const proc = Bun.spawnSync(["bun", "run", script], { cwd: root, stdout: "inherit", stderr: "inherit" })
  if (proc.exitCode !== 0) process.exit(proc.exitCode ?? 1)
}
