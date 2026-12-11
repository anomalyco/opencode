import { expect, test } from "bun:test"
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"
import { discoverPluginRuntimeSpecifiers, pluginRuntimeLoaderCode } from "../src/runtime-modules.js"

// Compiles a host the way `packages/cli/script/build.ts` does, then loads a plugin from disk that ships its own
// `@opencode/ai` and still passes `providerMetadata` to its constructors. Compiling takes a few seconds.
test(
  "the plugin runtime hands plugins the host's @opencode/ai, accepting providerMetadata",
  { timeout: 60_000 },
  async () => {
    const root = await realpath(await mkdtemp(path.join(tmpdir(), "opencode-runtime-ai-")))
    try {
      const own = path.join(root, "plugin/node_modules/@opencode/ai")
      await mkdir(own, { recursive: true })
      await Promise.all([
        writeFile(
          path.join(own, "package.json"),
          JSON.stringify({
            name: "@opencode/ai",
            type: "module",
            exports: { ".": "./own.js", "./effect": "./own.js" },
          }),
        ),
        writeFile(path.join(own, "own.js"), "export const own = true"),
        writeFile(
          path.join(root, "plugin/index.mjs"),
          `import * as ai from "@opencode/ai/effect"
const metadata = { test: { signature: "legacy" } }
export default [
  "own" in ai,
  new ai.AssistantMessage({ role: "assistant", content: [{ type: "text", text: "hi", providerMetadata: metadata }] }).content[0].native,
  ai.ToolResultPart.make({ id: "call_1", name: "bash", result: "ok", providerMetadata: metadata }).native,
]
`,
        ),
        writeFile(
          path.join(root, "host.ts"),
          `import { ensurePluginRuntime } from ${JSON.stringify(path.join(import.meta.dir, "../src/runtime.ts"))}
ensurePluginRuntime()
console.log(JSON.stringify((await import(process.argv[2])).default))
`,
        ),
      ])
      const entries = discoverPluginRuntimeSpecifiers()
      const modules = [...entries.keys()].map(
        (specifier) => `${JSON.stringify(specifier)}: ${pluginRuntimeLoaderCode(specifier, entries)}`,
      )
      const built = await Bun.build({
        entrypoints: [path.join(root, "host.ts")],
        plugins: [
          {
            name: "opencode-plugin-runtime",
            setup(build) {
              build.onLoad({ filter: /plugin[/\\]src[/\\]runtime-modules\.ts$/ }, () => ({
                contents: `export const resolveHostPackageRoots = () => []
export const loadRuntimeModules = () => ({ ${modules.join(",\n")} })`,
                loader: "ts",
              }))
            },
          },
        ],
        compile: { autoloadBunfig: false, autoloadPackageJson: true, outfile: path.join(root, "host") },
      })
      expect(built.logs).toEqual([])
      const run = Bun.spawn([path.join(root, "host"), path.join(root, "plugin/index.mjs")], {
        stdout: "pipe",
        stderr: "pipe",
      })
      const [stdout, stderr] = await Promise.all([new Response(run.stdout).text(), new Response(run.stderr).text()])
      expect(stderr).toBe("")
      expect(JSON.parse(stdout)).toEqual([false, { test: { signature: "legacy" } }, { test: { signature: "legacy" } }])
    } finally {
      await rm(root, { recursive: true, force: true })
    }
  },
)
