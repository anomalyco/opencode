import { afterAll, afterEach, beforeAll, expect, test } from "bun:test"
import { mkdir } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"
import {
  BoxRenderable,
  CodeRenderable,
  MarkdownRenderable,
  RGBA,
  SyntaxStyle,
  TextRenderable,
  TreeSitterClient,
} from "@opentui/core"
import { createTestRenderer } from "@opentui/core/testing"
import { createMermaidMarkdownRenderer } from "../markdown.js"

let syntaxStyle: SyntaxStyle
let treeSitterClient: TreeSitterClient
let renderer: Awaited<ReturnType<typeof createTestRenderer>>["renderer"]

beforeAll(async () => {
  const dataPath = join(tmpdir(), "mermaid-markdown-test-data")
  await mkdir(dataPath, { recursive: true })
  treeSitterClient = new TreeSitterClient({ dataPath })
  await treeSitterClient.initialize()
})

afterAll(async () => {
  await treeSitterClient.destroy()
})

afterEach(async () => {
  renderer?.destroy()
  await renderer?.closed
  syntaxStyle?.destroy()
})

async function setup(options: Parameters<typeof createTestRenderer>[0]) {
  const output = await createTestRenderer(options)
  renderer = output.renderer
  syntaxStyle = SyntaxStyle.fromStyles({ default: { fg: RGBA.fromValues(1, 1, 1, 1) } }, renderer.nativeScene)
  return output
}

async function renderMarkdown(
  markdown: MarkdownRenderable,
  renderOnce: () => Promise<void>,
  timeoutMs = 2_000,
): Promise<void> {
  const hasPendingHighlights = (): boolean => {
    const children = [...markdown.getChildren()]
    while (children.length > 0) {
      const child = children.pop()!
      if (child instanceof CodeRenderable && child.isHighlighting) return true
      children.push(...child.getChildren())
    }
    return false
  }

  const startedAt = Date.now()
  await renderOnce()
  while (hasPendingHighlights() && Date.now() - startedAt < timeoutMs) {
    await Bun.sleep(10)
    await renderOnce()
  }
  if (hasPendingHighlights()) throw new Error("Timed out waiting for Markdown highlights")
  await renderOnce()
}

test("renders a Mermaid flowchart fence inside MarkdownRenderable", async () => {
  const testRenderer = await setup({ width: 80, height: 14 })
  const { renderOnce, captureCharFrame } = testRenderer
  const markdown = new MarkdownRenderable(renderer, {
    id: "markdown-mermaid",
    content: `\`\`\`mermaid
flowchart LR
  A[Start] --> B[Done]
\`\`\``,
    syntaxStyle,
    treeSitterClient,
    renderBlock: createMermaidMarkdownRenderer(renderer),
  })

  renderer.root.add(markdown)
  await renderMarkdown(markdown, renderOnce)

  const frame = captureCharFrame()
  expect(frame).toContain("Start")
  expect(frame).toContain("Done")
  expect(frame).not.toContain("flowchart LR")
  expect(markdown.getChildren()[0]?.marginTop).toBe(1)
})

test("uses compact terminal spacing for Mermaid diagrams by default", async () => {
  const testRenderer = await setup({ width: 80, height: 40 })
  const markdown = new MarkdownRenderable(renderer, {
    id: "markdown-compact-mermaid",
    content: `\`\`\`mermaid
flowchart TD
  repo[Organization profile repo] --> build[Build]
  build --> worker[Isolated organization Worker]
  worker --> sessions[SessionDOs]
  sessions --> opencode[OpenCode + native plugins]
  opencode --> modal[Modal workspaces]
\`\`\``,
    syntaxStyle,
    renderBlock: createMermaidMarkdownRenderer(renderer),
  })

  renderer.root.add(markdown)
  await renderMarkdown(markdown, testRenderer.renderOnce)

  expect(markdown.getChildren()[0]?.height).toBe(28)
})

test("recognizes normalized Mermaid fence info strings", async () => {
  const testRenderer = await setup({ width: 80, height: 14 })
  const { renderOnce, captureCharFrame } = testRenderer
  const markdown = new MarkdownRenderable(renderer, {
    id: "markdown-normalized-mermaid",
    content: `\`\`\`MERMAID title=checkout
flowchart LR
  A[Start] --> B[Done]
\`\`\``,
    syntaxStyle,
    treeSitterClient,
    renderBlock: createMermaidMarkdownRenderer(renderer),
  })

  renderer.root.add(markdown)
  await renderMarkdown(markdown, renderOnce)

  const frame = captureCharFrame()
  expect(frame).toContain("Start")
  expect(frame).not.toContain("flowchart LR")
})

test("keeps surrounding Markdown content visible around a Mermaid diagram", async () => {
  const testRenderer = await setup({ width: 80, height: 14 })
  const { renderOnce, captureCharFrame } = testRenderer
  const markdown = new MarkdownRenderable(renderer, {
    id: "markdown-with-mermaid",
    content: `Before

\`\`\`mermaid
flowchart LR
  A[Start] --> B[Done]
\`\`\`

After`,
    syntaxStyle,
    treeSitterClient,
    renderBlock: createMermaidMarkdownRenderer(renderer),
  })

  renderer.root.add(markdown)
  await renderMarkdown(markdown, renderOnce)

  const frame = captureCharFrame()
  expect(frame).toContain("Before")
  expect(frame).toContain("Start")
  expect(frame).toContain("Done")
  expect(frame).toContain("After")
})

test("renders an incomplete Mermaid fence as ordinary code", async () => {
  const testRenderer = await setup({ width: 80, height: 10 })
  const { renderOnce, captureCharFrame } = testRenderer
  const markdown = new MarkdownRenderable(renderer, {
    id: "markdown-incomplete-mermaid",
    content: `\`\`\`mermaid
flowchart LR
  A -->
\`\`\``,
    syntaxStyle,
    treeSitterClient,
    renderBlock: createMermaidMarkdownRenderer(renderer),
  })

  renderer.root.add(markdown)
  await renderMarkdown(markdown, renderOnce)

  expect(captureCharFrame()).toContain("flowchart LR")
})

test("keeps the last valid Mermaid diagram while a fence is streaming", async () => {
  const testRenderer = await setup({ width: 80, height: 12 })
  const markdown = new MarkdownRenderable(renderer, {
    id: "markdown-streaming-mermaid",
    content: `\`\`\`mermaid
flowchart LR
  A[Stable] --> B[Previous]
\`\`\``,
    syntaxStyle,
    streaming: true,
    renderBlock: createMermaidMarkdownRenderer(renderer),
  })

  renderer.root.add(markdown)
  await renderMarkdown(markdown, testRenderer.renderOnce)
  expect(testRenderer.captureCharFrame()).toContain("Previous")

  markdown.content = `\`\`\`mermaid
flowchart LR
  A[Stable] --> B[Previous]
  B -->
\`\`\``
  await renderMarkdown(markdown, testRenderer.renderOnce)
  expect(testRenderer.captureCharFrame()).toContain("Previous")
  expect(testRenderer.captureCharFrame()).not.toContain("flowchart LR")

  markdown.content = `\`\`\`mermaid
flowchart LR
  A[Stable] --> B[Previous]
  B --> C[Current]
\`\`\``
  await renderMarkdown(markdown, testRenderer.renderOnce)
  expect(testRenderer.captureCharFrame()).toContain("Current")
})

test("renders the valid prefix of an interrupted Mermaid fence", async () => {
  const testRenderer = await setup({ width: 100, height: 18 })
  const markdown = new MarkdownRenderable(renderer, {
    id: "markdown-interrupted-mermaid",
    content: `\`\`\`mermaid
flowchart TD
  A[Resolve Project] --> B[Current directory]
  B --> C[Search ancestors]
  C --> D[Marker found]
  C --> E[No marker found]
  E --> G[Project root is`,
    syntaxStyle,
    renderBlock: createMermaidMarkdownRenderer(renderer),
  })

  renderer.root.add(markdown)
  await renderMarkdown(markdown, testRenderer.renderOnce)

  const frame = testRenderer.captureCharFrame()
  expect(frame).toContain("Resolve Project")
  expect(frame).toContain("No marker found")
  expect(frame).not.toContain("flowchart TD")
})

test("renders a Mermaid sequence fence inside MarkdownRenderable", async () => {
  const testRenderer = await setup({ width: 80, height: 14 })
  const { renderOnce, captureCharFrame } = testRenderer
  const markdown = new MarkdownRenderable(renderer, {
    id: "markdown-sequence",
    content: `\`\`\`mermaid
sequenceDiagram
  Alice->>Bob: Hello
\`\`\``,
    syntaxStyle,
    treeSitterClient,
    renderBlock: createMermaidMarkdownRenderer(renderer),
  })

  renderer.root.add(markdown)
  await renderMarkdown(markdown, renderOnce)

  const frame = captureCharFrame()
  expect(frame).toContain("Alice")
  expect(frame).toContain("Bob")
  expect(frame).not.toContain("sequenceDiagram")
})

test("wraps wide Mermaid diagrams in a horizontal viewport", async () => {
  const testRenderer = await setup({ width: 40, height: 14 })
  const markdown = new MarkdownRenderable(renderer, {
    id: "markdown-wide-sequence",
    content: `\`\`\`mermaid
sequenceDiagram
  participant A as Alpha participant
  participant B as Beta participant
  participant C as Gamma participant
  A->>B: first
  B->>C: second
\`\`\``,
    syntaxStyle,
    renderBlock: createMermaidMarkdownRenderer(renderer, {
      compact: true,
      colors: { primary: "#ff0000" },
    }),
  })

  renderer.root.add(markdown)
  await renderMarkdown(markdown, testRenderer.renderOnce)

  const diagram = markdown.getChildren()[0] as CodeRenderable
  expect(diagram.scrollWidth).toBeGreaterThan(diagram.width)
  expect(diagram.scrollX).toBe(0)

  await testRenderer.mockMouse.drag(diagram.x + 20, diagram.y + 2, diagram.x + 5, diagram.y + 2)
  await testRenderer.renderOnce()
  expect(diagram.scrollX).toBeGreaterThan(0)
  expect(diagram.hasSelection()).toBe(false)

  diagram.scrollX = 0
  await testRenderer.mockMouse.scroll(diagram.x + 20, diagram.y + 2, "right")
  await testRenderer.renderOnce()
  expect(diagram.scrollX).toBeGreaterThan(0)
})

test("keeps surrounding Markdown anchored around a wide flowchart", async () => {
  const testRenderer = await setup({ width: 100, height: 40 })
  const markdown = new MarkdownRenderable(renderer, {
    id: "markdown-wide-flowchart",
    content: `## Architecture — the profile is three mechanisms

\`\`\`mermaid
flowchart TB
  subgraph consumer["Durable Object"]
    DO["ServerWorkerd.create({ storage, config })"]
  end
  DO --> SO["serverOptions()<br/><i>option flags</i>"]
  DO --> RP["replacements()<br/><i>layer overrides</i>"]
  SO -->|"fs: watcher/fff off<br/>events.persist: true<br/>mcp.stdio: false<br/>config as string"| SF["ServerFetch.make(options, { overrides })"]
  RP -->|"Database → DO-SQLite<br/>Shell/FS/Pty → typed-unavailable<br/>Snapshot/Vcs → no-op<br/>plugins → precompiled only"| SF
  SF --> GRAPH["LayerNode graph<br/>(core builds normally,<br/>swapped nodes substituted)"]
  subgraph bundle["3rd mechanism: bundle conditions (build time)"]
    COND["--conditions=workerd<br/>pty / fff / photon / shell-parser<br/>native modules → inert stubs<br/>#global-roots → workerd path rooting"]
  end
  COND -.->|import resolution| GRAPH
\`\`\``,
    syntaxStyle,
    treeSitterClient,
    renderBlock: createMermaidMarkdownRenderer(renderer),
  })

  renderer.root.add(markdown)
  await renderMarkdown(markdown, testRenderer.renderOnce)

  const frame = testRenderer.captureCharFrame()
  const heading = frame.split("\n").find((line) => line.includes("Architecture"))
  // The wide diagram does not scroll the heading beside it.
  const title = markdown.getChildren().find((child) => child instanceof TextRenderable) as TextRenderable
  expect(heading?.trimStart()).toStartWith("Architecture")
  expect(title.scrollX).toBe(0)
  expect(frame).toContain("Durable Object")
  expect(frame).not.toMatch(/<\/?i>|<br|events persist|mcp stdio/)
})

test("folds a horizontal flowchart to fit the Markdown viewport", async () => {
  const testRenderer = await setup({ width: 160, height: 30 })
  const markdown = new MarkdownRenderable(renderer, {
    id: "markdown-horizontal-flowchart",
    content: `\`\`\`mermaid
flowchart LR
  A["per TURN<br/>fresh sandbox each turn"] --- B["per SESSION/thread<br/>one sandbox per Slack thread"] --- C["per REPO<br/>threads share a sandbox"] --- D["GLOBAL registry<br/>(upstream today: hardwired at boot)"]
\`\`\``,
    syntaxStyle,
    renderBlock: createMermaidMarkdownRenderer(renderer),
  })

  renderer.root.add(markdown)
  await renderMarkdown(markdown, testRenderer.renderOnce)

  const diagram = markdown.getChildren()[0] as CodeRenderable
  expect(diagram.scrollWidth).toBeLessThanOrEqual(diagram.width)
  expect(diagram.scrollWidth).toBeLessThanOrEqual(120)
  expect(testRenderer.captureCharFrame()).toContain("GLOBAL registry")
})

test("folds a horizontal flowchart to the width Markdown gets beside other content", async () => {
  const testRenderer = await setup({ width: 160, height: 40 })
  const row = new BoxRenderable(renderer, { id: "row", flexDirection: "row", width: "100%", height: "100%" })
  const column = new BoxRenderable(renderer, { id: "column", width: 90, flexDirection: "column" })
  const sidebar = new BoxRenderable(renderer, { id: "sidebar", flexGrow: 1 })
  const markdown = new MarkdownRenderable(renderer, {
    id: "markdown-beside-sidebar",
    content: `\`\`\`mermaid
flowchart LR
  A["per TURN<br/>fresh sandbox each turn"] --- B["per SESSION/thread<br/>one sandbox per Slack thread"] --- C["per REPO<br/>threads share a sandbox"]
\`\`\``,
    syntaxStyle,
    renderBlock: createMermaidMarkdownRenderer(renderer),
  })
  column.add(markdown)
  row.add(column)
  row.add(sidebar)
  renderer.root.add(row)
  await renderMarkdown(markdown, testRenderer.renderOnce)

  const diagram = markdown.getChildren()[0] as CodeRenderable
  expect(diagram.width).toBe(90)
  expect(diagram.scrollWidth).toBeLessThanOrEqual(90)
  expect(testRenderer.captureCharFrame()).toContain("one sandbox per Slack thread")

  column.width = 140
  await renderMarkdown(markdown, testRenderer.renderOnce)
  expect(markdown.getChildren()[0]).toBe(diagram)
  expect(diagram.scrollWidth).toBeGreaterThan(90)
  expect(diagram.scrollWidth).toBeLessThanOrEqual(120)

  column.width = 60
  await renderMarkdown(markdown, testRenderer.renderOnce)
  expect(diagram.scrollWidth).toBeLessThanOrEqual(60)
})
test("folds a horizontal state diagram to the Markdown context width", async () => {
  const testRenderer = await setup({ width: 60, height: 48 })
  const markdown = new MarkdownRenderable(renderer, {
    id: "markdown-horizontal-state",
    content: `\`\`\`mermaid
stateDiagram-v2
  direction LR
  [*] --> A
  A --> B: first
  B --> C: second
  C --> D: third
  D --> [*]
\`\`\``,
    syntaxStyle,
    renderBlock: createMermaidMarkdownRenderer(renderer),
  })

  renderer.root.add(markdown)
  await renderMarkdown(markdown, testRenderer.renderOnce)

  const diagram = markdown.getChildren()[0] as CodeRenderable
  expect(diagram.scrollWidth).toBeLessThanOrEqual(diagram.width)
  expect(diagram.scrollWidth).toBeLessThanOrEqual(60)
  expect(testRenderer.captureCharFrame()).toContain("third")
})

const crowdedState = `stateDiagram-v2
  direction TB
  AcceptingJobs --> Done
  AcceptingJobs --> AcceptingJobs: waiting for job
  note right of AcceptingJobs: ${"x".repeat(500)}<br/>1<br/>2<br/>3<br/>4`

test.each(["", "\n  Done -->"])("shows the source when a self-loop label cannot fit (suffix: %j)", async (suffix) => {
  const view = await setup({ width: 80, height: 24 })
  const markdown = new MarkdownRenderable(renderer, {
    id: "markdown-crowded-state",
    content: `\`\`\`mermaid
${crowdedState}${suffix}
\`\`\`

After`,
    syntaxStyle,
    treeSitterClient,
    renderBlock: createMermaidMarkdownRenderer(renderer),
  })

  renderer.root.add(markdown)
  await renderMarkdown(markdown, view.renderOnce)

  const frame = view.captureCharFrame()
  expect(frame).toContain("AcceptingJobs --> AcceptingJobs: waiting for job")
  expect(frame).toContain("After")
})

test("keeps the horizontal state diagram when folding it on resize fails", async () => {
  const view = await setup({ width: 600, height: 24 })
  const markdown = new MarkdownRenderable(renderer, {
    id: "markdown-state-resize",
    content: `\`\`\`mermaid
${crowdedState.replace("direction TB", "direction LR")}
\`\`\``,
    syntaxStyle,
    renderBlock: createMermaidMarkdownRenderer(renderer, { layoutMaxWidth: 600 }),
  })

  renderer.root.add(markdown)
  await renderMarkdown(markdown, view.renderOnce)
  expect(view.captureCharFrame()).toContain("waiting for job")

  view.resize(80, 24)
  await renderMarkdown(markdown, view.renderOnce)
  const frame = view.captureCharFrame()
  expect(frame).toContain("AcceptingJobs")
  expect(frame).not.toContain("stateDiagram-v2")
})

test("shows the source when horizontal composite states cannot be separated", async () => {
  const view = await setup({ width: 80, height: 48 })
  const markdown = new MarkdownRenderable(renderer, {
    id: "markdown-composite-state",
    content: `\`\`\`mermaid
stateDiagram-v2
  direction LR
  state "left" as left {
    done --> [*]
  }
  state "right" as right {
    [*] --> pending
    failed --> [*]
  }
\`\`\``,
    syntaxStyle,
    renderBlock: createMermaidMarkdownRenderer(renderer),
  })

  renderer.root.add(markdown)
  await renderMarkdown(markdown, view.renderOnce)

  const frame = view.captureCharFrame()
  expect(frame).toContain("direction LR")
  expect(frame).toContain("done --> [*]")
  expect(frame).toContain("[*] --> pending")
  expect(frame).toContain("failed --> [*]")
})

test("renders a Mermaid state fence inside MarkdownRenderable", async () => {
  const testRenderer = await setup({ width: 80, height: 14 })
  const { renderOnce, captureCharFrame } = testRenderer
  const markdown = new MarkdownRenderable(renderer, {
    id: "markdown-state",
    content: `\`\`\`mermaid
stateDiagram-v2
  [*] --> Idle
\`\`\``,
    syntaxStyle,
    treeSitterClient,
    renderBlock: createMermaidMarkdownRenderer(renderer),
  })

  renderer.root.add(markdown)
  await renderMarkdown(markdown, renderOnce)

  const frame = captureCharFrame()
  expect(frame).toContain("Idle")
  expect(frame).not.toContain("stateDiagram-v2")
})

test("sizes a standalone state choice after trimming leading rows", async () => {
  const testRenderer = await setup({ width: 80, height: 6 })
  const markdown = new MarkdownRenderable(renderer, {
    id: "markdown-state-choice",
    content: `\`\`\`mermaid
stateDiagram-v2
  direction LR
  state Decision <<choice>>
\`\`\``,
    syntaxStyle,
    renderBlock: createMermaidMarkdownRenderer(renderer),
  })

  renderer.root.add(markdown)
  await renderMarkdown(markdown, testRenderer.renderOnce)

  expect(markdown.getChildren()[0]?.height).toBe(1)
  expect(testRenderer.captureCharFrame()).toContain("◆")
})

test("renders a Mermaid timeline fence inside MarkdownRenderable", async () => {
  const testRenderer = await setup({ width: 80, height: 18 })
  const { renderOnce, captureCharFrame } = testRenderer
  const markdown = new MarkdownRenderable(renderer, {
    id: "markdown-timeline",
    content: `\`\`\`mermaid
timeline
  title Product history
  section Foundation
  2024 : Prototype
       : First release
\`\`\``,
    syntaxStyle,
    treeSitterClient,
    renderBlock: createMermaidMarkdownRenderer(renderer),
  })

  renderer.root.add(markdown)
  await renderMarkdown(markdown, renderOnce)

  const frame = captureCharFrame()
  expect(frame).toContain("Product history")
  expect(frame).toContain("Foundation")
  expect(frame).toContain("First release")
  expect(frame).not.toContain("timeline")
})

test("renders a Mermaid GitGraph fence inside MarkdownRenderable", async () => {
  const testRenderer = await setup({ width: 80, height: 18 })
  const markdown = new MarkdownRenderable(renderer, {
    id: "markdown-gitgraph",
    content: `\`\`\`mermaid
gitGraph
  commit id: "baseline"
  branch feature
  commit id: "ship"
\`\`\``,
    syntaxStyle,
    treeSitterClient,
    renderBlock: createMermaidMarkdownRenderer(renderer),
  })

  renderer.root.add(markdown)
  await renderMarkdown(markdown, testRenderer.renderOnce)

  const frame = testRenderer.captureCharFrame()
  expect(frame).toContain("baseline")
  expect(frame).toContain("ship")
  expect(frame).not.toContain("gitGraph")
})
