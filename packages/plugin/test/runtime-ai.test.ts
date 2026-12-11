import { expect, test } from "bun:test"
import { mkdtemp, mkdir, realpath, rm, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"
import { AI, AssistantMessage, Message, ToolMessage } from "@opencode/ai/effect"
import { withProviderMetadata } from "../src/runtime-ai.js"
import { compiledRuntimeModulesSource } from "../src/runtime-modules.js"

const legacy = { test: { signature: "legacy" } }
const current = { test: { signature: "current" } }

test("wraps exactly the message and part exports, and their instances stay the real classes'", async () => {
  const real = await import("@opencode/ai/effect")
  const wrapped = withProviderMetadata(real)
  expect(Object.keys(wrapped)).toEqual(Object.keys(real))
  for (const [name, value] of Object.entries(real))
    expect(wrapped[name as keyof typeof real] === value).toBe(
      !(/(Part|Message)$/.test(name) && typeof value === "function"),
    )
  expect(wrapped.AI).toBe(AI)

  const message = new wrapped.AssistantMessage({
    role: "assistant",
    // @ts-expect-error `@opencode/ai` no longer types `providerMetadata`; older plugins still pass it.
    content: [{ type: "reasoning", text: "Think", providerMetadata: legacy }],
  })
  expect(message).toBeInstanceOf(AssistantMessage)
  expect(message).toBeInstanceOf(wrapped.AssistantMessage)
  expect(message.content[0]).toEqual({ type: "reasoning", text: "Think", native: legacy })
  expect(Message.make(message)).toBe(message)
  expect(wrapped.Message.make(message)).toBe(message)
  // `native` wins when both are set.
  expect(
    // @ts-expect-error As above.
    wrapped.ToolResultPart.make({ id: "call_1", name: "bash", result: "ok", providerMetadata: legacy, native: current })
      .native,
  ).toEqual(current)
  expect(new wrapped.ToolMessage({ role: "tool", content: [] })).toBeInstanceOf(ToolMessage)
})

// Bundles and compiles a host the way `packages/cli/script/build.ts` does, then loads plugins outside the bundle from
// disk: one with no `node_modules`, one with its own `@opencode/ai` copy. Compiling takes several seconds.
test("gives compiled-binary plugins the wrapped constructors", { timeout: 60_000 }, async () => {
  const root = await realpath(await mkdtemp(path.join(tmpdir(), "opencode-runtime-ai-")))
  try {
    const plugin = `import * as ai from "@opencode/ai/effect"
export default () => [
  "FOREIGN" in ai,
  new ai.AssistantMessage({ role: "assistant", content: [{ type: "text", text: "hi", providerMetadata: { test: { n: 1 } } }] })
    .content[0].native,
  ai.ToolResultPart.make({ id: "call_1", name: "bash", result: "ok", providerMetadata: { test: { n: 2 } } }).native,
]
`
    const foreign = path.join(root, "npm/node_modules/@opencode/ai")
    await mkdir(foreign, { recursive: true })
    await Promise.all([
      writeFile(path.join(root, "local.mjs"), plugin),
      writeFile(path.join(root, "npm/index.mjs"), plugin),
      writeFile(
        path.join(foreign, "package.json"),
        JSON.stringify({
          name: "@opencode/ai",
          type: "module",
          exports: { ".": "./index.js", "./effect": "./index.js" },
        }),
      ),
      writeFile(path.join(foreign, "index.js"), "export const FOREIGN = true"),
      writeFile(
        path.join(root, "host.ts"),
        `import { ensurePluginRuntime } from ${JSON.stringify(path.join(import.meta.dir, "../src/runtime.ts"))}
ensurePluginRuntime()
const results = []
for (const file of process.argv.slice(2)) results.push((await import(file)).default())
console.log(JSON.stringify(results))
`,
      ),
    ])
    const built = await Bun.build({
      entrypoints: [path.join(root, "host.ts")],
      format: "esm",
      plugins: [
        {
          name: "opencode-plugin-runtime",
          setup(build) {
            build.onLoad({ filter: /plugin[/\\]src[/\\]runtime-modules\.ts$/ }, () => ({
              contents: compiledRuntimeModulesSource(),
              loader: "ts",
            }))
          },
        },
      ],
      compile: { autoloadBunfig: false, autoloadPackageJson: true, outfile: path.join(root, "host") },
    })
    expect(built.logs).toEqual([])
    const run = Bun.spawn([path.join(root, "host"), path.join(root, "local.mjs"), path.join(root, "npm/index.mjs")], {
      cwd: root,
      stdout: "pipe",
      stderr: "pipe",
    })
    const [stdout, stderr] = await Promise.all([new Response(run.stdout).text(), new Response(run.stderr).text()])
    expect(stderr).toBe("")
    expect(await run.exited).toBe(0)
    const loaded = [false, { test: { n: 1 } }, { test: { n: 2 } }]
    expect(JSON.parse(stdout)).toEqual([loaded, loaded])
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})
