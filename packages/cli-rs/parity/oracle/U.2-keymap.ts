import { scriptPath } from "../../script/path.ts"
// P-ORACLE for crates/ui/src/keymap: key sequences to commands through the TypeScript TUI's keymap, for every
// default binding and an override corpus. The harness needs OpenTUI's Solid preload, which resolves from
// packages/tui, so it runs from there. Writes parity/fixtures/U.2/keymap.json.
const tui = scriptPath(import.meta.url, "../../../tui")
const harness = scriptPath(import.meta.url, "./U.2-keymap/harness.ts")
const proc = Bun.spawnSync(["bun", "run", "--preload", "@opentui/solid/preload", harness], {
  cwd: tui,
  stdout: "inherit",
  stderr: "inherit",
})
if (proc.exitCode !== 0) process.exit(proc.exitCode ?? 1)
