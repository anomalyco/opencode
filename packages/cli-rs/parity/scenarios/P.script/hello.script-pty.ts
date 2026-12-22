// A script (psychoscript) plugin under a real terminal: the quick start in psychoscript on the Rust side
// (`crates/plugin/examples/script/hello`) against its TypeScript twin (`parity/plugins/script-hello/tui.tsx`), in one
// `plugins` directory: its line closes the home footer, and `/hello` shows its toast. Run it by path:
//   bun run parity:pty parity/scenarios/P.script/hello.script-pty.ts
import { copyFile, mkdir, readdir } from "node:fs/promises"
import path from "node:path"
import { parityRoot } from "../../cli/client"
import { definePty } from "../../pty/run"

const example = path.resolve(parityRoot, "../crates/plugin/examples/script/hello")

export default definePty({
  args: [],
  cols: 100,
  rows: 30,
  server: { fallback: "tui" },
  // Script plugins are on by default; devtools is off because the TS client from source runs on the `local`
  // channel and Rust has no devtools bar.
  env: { OPENCODE_CLI_CONFIG_CONTENT: JSON.stringify({ debug: { devtools: false } }) },
  setup: async (root) => {
    const directory = path.join(root, "home/.config/opencode/plugins/hello")
    await mkdir(directory, { recursive: true })
    for (const file of await readdir(example)) await copyFile(path.join(example, file), path.join(directory, file))
    await copyFile(path.join(parityRoot, "plugins/script-hello/tui.tsx"), path.join(directory, "tui.tsx"))
  },
  steps: [
    { until: { screen: "█▀▀█" }, settle: 500, timeout: 30_000 },
    { until: { screen: /hello\s*$/m }, settle: 300, timeout: 30_000, checkpoint: "home" },
    { keys: "/hello", until: { screen: "Say hello" }, settle: 300 },
    { keys: "\r", until: { screen: "Hello from a plugin" }, settle: 300, checkpoint: "toast" },
    // Ctrl+C on the empty prompt exits; a second press could land once the terminal is restored, as a SIGINT.
    { keys: "\x03", until: { exit: true } },
  ],
  masks: [{ pattern: /Ask anything… .*$/, reason: "the placeholder is picked at random" }],
  exits: true,
})
