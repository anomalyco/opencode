/** @jsxImportSource @opentui/solid */
import { expect, test } from "bun:test"
import { CodeRenderable, RGBA, type Renderable } from "@opentui/core"
import { MockTreeSitterClient } from "@opentui/core/testing"
import { testRender } from "@opentui/solid"
import { createSignal } from "solid-js"
import { PatchDiff } from "../../src/component/patch-diff"
import { tint } from "../../src/theme/color"

const added = "#20303b"
const removed = "#3a2028"
const addedSign = "#8fbc8f"
const removedSign = "#e06c75"
const emphasis = tint(RGBA.fromHex(added), RGBA.fromHex(addedSign), 0.35).toInts()

const diff = `--- a/example.ts
+++ b/example.ts
@@ -1,1 +1,1 @@
-const value = "alpha"
+const value = "beta"`

async function mount(view: () => "unified" | "split", mode: "word" | "char" | "none" = "word") {
  const treeSitterClient = new MockTreeSitterClient({ autoResolveTimeout: 0 })
  const app = await testRender(
    () => (
      <PatchDiff
        diff={diff}
        hunkFg="#888888"
        lineNumberBg="#000000"
        view={view()}
        emphasis={mode}
        filetype="ts"
        treeSitterClient={treeSitterClient}
        addedBg={added}
        removedBg={removed}
        addedSignColor={addedSign}
        removedSignColor={removedSign}
        width="100%"
        wrapMode="none"
      />
    ),
    { width: 100, height: 8 },
  )
  await settle(app)
  return app
}

for (const view of ["unified", "split"] as const) {
  test(`tints only the changed word in ${view} view`, async () => {
    const app = await mount(() => view)
    const line = addedLine(app)
    expect(line).toBeDefined()

    expect(word(line)?.bg.toInts()).toEqual(emphasis)

    // Split view puts the removed side first, so the added side owns the last prefix span.
    const unchanged = line!.spans.filter((span) => span.text.includes("const")).at(-1)
    expect(unchanged?.bg.toInts()).toEqual(RGBA.fromHex(added).toInts())
  })
}

test("keeps the emphasis when the view changes", async () => {
  const [view, setView] = createSignal<"unified" | "split">("unified")
  const app = await mount(view)

  setView("split")
  await settle(app)
  expect(word(addedLine(app))?.bg.toInts()).toEqual(emphasis)
})

test("keeps whole-line emphasis when disabled", async () => {
  const app = await mount(() => "unified", "none")
  const line = addedLine(app)
  expect(line).toBeDefined()

  expect(line!.spans.some((span) => span.bg.toInts().join() === emphasis.join())).toBe(false)
  expect(word(line)?.bg.toInts()).toEqual(RGBA.fromHex(added).toInts())
})

async function settle(app: Awaited<ReturnType<typeof testRender>>) {
  for (let attempt = 0; attempt < 20; attempt++) {
    await app.renderOnce()
    await Promise.all(codeRenderables(app.renderer.root).map((code) => code.highlightingDone))
    await app.renderOnce()
    if (addedLine(app)) return
  }
}

function addedLine(app: Awaited<ReturnType<typeof testRender>>) {
  return app
    .captureSpans()
    .lines.find((line) => line.spans.some((span) => span.text.includes("beta")))
}

function word(line: ReturnType<typeof addedLine>) {
  return line?.spans.find((span) => span.text.includes("beta"))
}

function codeRenderables(node: Renderable, found: CodeRenderable[] = []) {
  for (const child of node.getChildren()) {
    if (child instanceof CodeRenderable) found.push(child)
    else codeRenderables(child, found)
  }
  return found
}
