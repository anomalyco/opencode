import assert from "node:assert/strict"
import { existsSync } from "node:fs"
import { mkdtemp, realpath, rm, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"
import { describe, it } from "node:test"
import { fileURLToPath, pathToFileURL } from "node:url"
import { createPluginSources } from "../src/source.js"

async function fixture() {
  const root = await realpath(await mkdtemp(path.join(tmpdir(), "opencode-source-")))
  return {
    root,
    url: (file: string) => pathToFileURL(path.join(root, file)).href,
    write: (file: string, content: string) => writeFile(path.join(root, file), content),
    [Symbol.asyncDispose]: () => rm(root, { recursive: true, force: true }),
  }
}

async function waitForFile(file: string, timeoutMs = 5000) {
  const deadline = Date.now() + timeoutMs
  while (!existsSync(file)) {
    if (Date.now() > deadline) throw new Error(`Timed out waiting for ${file}`)
    await new Promise((resolve) => setTimeout(resolve, 5))
  }
}

describe("createPluginSources", () => {
  it("does not fail a good load when watch rejects after module evaluation", async () => {
    await using dir = await fixture()
    const marker = path.join(dir.root, "loaded")
    await dir.write(
      "entry.mjs",
      `import { writeFileSync } from "node:fs"; writeFileSync(${JSON.stringify(marker)}, "1"); export default 1`,
    )
    const watchPending = Promise.withResolvers<void>()
    const sources = createPluginSources(async () => watchPending.promise)
    try {
      const reading = sources.read(dir.url("entry.mjs"))
      await waitForFile(marker)
      await new Promise((resolve) => setTimeout(resolve, 0))
      watchPending.reject(new Error("watcher broke"))
      const loaded = await reading
      assert.equal((loaded.module as { default: number }).default, 1)
    } finally {
      sources.dispose()
    }
  })

  it("does not fail a subsequent read when an earlier watch rejects", async () => {
    await using dir = await fixture()
    await dir.write("a.mjs", "export default 'a'")
    await dir.write("b.mjs", "export default 'b'")
    const firstStarted = Promise.withResolvers<void>()
    const firstWatch = Promise.withResolvers<void>()
    let calls = 0
    const sources = createPluginSources(async () => {
      calls++
      if (calls === 1) {
        firstStarted.resolve()
        return firstWatch.promise
      }
    })
    try {
      const first = sources.read(dir.url("a.mjs"))
      await firstStarted.promise
      const second = sources.read(dir.url("b.mjs"))
      await Promise.resolve()
      firstWatch.reject(new Error("watcher interrupted"))
      const [a, b] = await Promise.all([first, second])
      assert.equal((a.module as { default: string }).default, "a")
      assert.equal((b.module as { default: string }).default, "b")
    } finally {
      sources.dispose()
    }
  })

  it("preserves the module evaluation error when watch also rejects", async () => {
    await using dir = await fixture()
    const marker = path.join(dir.root, "evaluated")
    await dir.write(
      "broken.mjs",
      `import { writeFileSync } from "node:fs"; writeFileSync(${JSON.stringify(marker)}, "1"); throw new Error("module failed")`,
    )
    const watchPending = Promise.withResolvers<void>()
    const sources = createPluginSources(async () => watchPending.promise)
    try {
      const reading = sources.read(dir.url("broken.mjs"))
      await waitForFile(marker)
      await new Promise((resolve) => setTimeout(resolve, 0))
      watchPending.reject(new Error("watcher broke"))
      await assert.rejects(reading, /module failed/)
    } finally {
      sources.dispose()
    }
  })

  it("disposes prior Node resolve hooks on reload and full dispose", async () => {
    await using dir = await fixture()
    const script = path.join(dir.root, "probe.ts")
    await writeFile(
      script,
      `
import assert from "node:assert/strict"
import { writeFile } from "node:fs/promises"
import { registerHooks } from "node:module"
import { createPluginSources } from ${JSON.stringify(fileURLToPath(new URL("../src/source.ts", import.meta.url)))}

Error.stackTraceLimit = 50
let activeHooks = 0
const probe = registerHooks({
  resolve: function probeResolve(specifier, context, nextResolve) {
    if (specifier.includes("__hook_count_probe__")) {
      const stack = new Error().stack ?? ""
      activeHooks = stack
        .split("\\n")
        .filter((line) => line.includes("probe.mjs") && /\\bresolve\\b/.test(line) && !line.includes("probeResolve"))
        .length
    }
    return nextResolve(specifier, context)
  },
})

let probeID = 0
async function countActiveHooks() {
  activeHooks = -1
  await import(\`data:text/javascript,//__hook_count_probe__\${++probeID}\`)
  return activeHooks
}

const entry = new URL("./entry.mjs", import.meta.url)
const other = new URL("./other.mjs", import.meta.url)
const sources = createPluginSources(async () => {})
try {
  await writeFile(entry, "export default 1")
  assert.equal((await sources.read(entry.href)).module.default, 1)
  assert.equal(await countActiveHooks(), 1)

  for (const next of [2, 3, 4]) {
    await writeFile(entry, \`export default \${next}\`)
    assert.equal((await sources.read(entry.href)).module.default, next)
    assert.equal(await countActiveHooks(), 1)
  }

  // A second distinct entrypoint keeps its own hook without being disposed by reloading the first.
  await writeFile(other, "export default 'other'")
  assert.equal((await sources.read(other.href)).module.default, "other")
  assert.equal(await countActiveHooks(), 2)

  await writeFile(entry, "export default 5")
  assert.equal((await sources.read(entry.href)).module.default, 5)
  assert.equal(await countActiveHooks(), 2)

  // Reloading after a failed load also disposes the failed generation's hook.
  await writeFile(entry, 'throw new Error("boom")')
  await assert.rejects(sources.read(entry.href), /boom/)
  assert.equal(await countActiveHooks(), 2)

  await writeFile(entry, "export default 6")
  assert.equal((await sources.read(entry.href)).module.default, 6)
  assert.equal(await countActiveHooks(), 2)

  sources.dispose()
  assert.equal(await countActiveHooks(), 0)
  console.log("node hook cleanup passed")
} finally {
  sources.dispose()
  probe.deregister()
}
`,
    )

    const build = await Bun.build({
      entrypoints: [script],
      target: "node",
      format: "esm",
      outdir: dir.root,
      naming: "probe.mjs",
    })
    assert.equal(build.success, true)

    const child = Bun.spawn(["node", "--no-warnings", path.join(dir.root, "probe.mjs")], {
      stdout: "pipe",
      stderr: "pipe",
    })
    const [stdout, stderr, exit] = await Promise.all([
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
      child.exited,
    ])
    assert.deepEqual({ stdout, stderr, exit }, { stdout: "node hook cleanup passed\n", stderr: "", exit: 0 })
  })
})
