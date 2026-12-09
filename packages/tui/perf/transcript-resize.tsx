// Terminal resize cost with a long transcript fully mounted, the state message navigation and Find
// leave behind (#54112). Drives the real app on OpenTUI's test renderer against an in-process server.
//
//   bun perf/transcript-resize.tsx [turns=300] [resizes=40] [navigated|bottom]
//
// Run from packages/tui. "navigated" (the default) jumps to the last prompt first, which mounts every
// row; "bottom" stays on the tail-first mount. Prints the wall time of each resize (the resize event
// plus the frame that lays it out and paints it) and the transcript rows and renderables mounted.
import { ScrollBoxRenderable, type Renderable } from "@opentui/core"
import type { SessionMessageInfo } from "@opencode/client"
import { createAppFixture } from "../test/fixture/app"
import { waitForHighlightedFrame } from "../test/fixture/frame"
import { tmpdir } from "../test/fixture/fixture"
import { directory, json } from "../test/fixture/tui-client"

const turns = Number(process.argv[2] ?? 300)
const resizes = Number(process.argv[3] ?? 40)
const mode = process.argv[4] ?? "navigated"
const widths = [120, 96, 140, 80]
const height = 40

const session = {
  id: "ses_resize_bench",
  title: "Resize benchmark",
  projectID: "proj_test",
  location: { directory },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 0, updated: 0 },
}
const model = { providerID: "fixture", id: "fixture" }
const id = (turn: number, role: number) => `msg_${String(turn).padStart(6, "0")}_${role}`
const prose = (turn: number) =>
  [
    `## Step ${turn}`,
    `Answer ${turn}: the change touches the transcript, the scroll box and the mount budget. `.repeat(4),
    ...Array.from(
      { length: 6 },
      (_, item) => `- item ${item} of turn ${turn}, with enough words to wrap at narrow widths`,
    ),
    "```ts",
    ...Array.from({ length: 12 }, (_, line) => `const value${line} = compute(${turn}, ${line}) // turn ${turn}`),
    "```",
  ].join("\n")
const messages: SessionMessageInfo[] = Array.from({ length: turns }, (_, turn) => [
  { type: "user" as const, id: id(turn, 0), text: `Prompt ${turn}`, time: { created: turn * 10 } },
  {
    type: "assistant" as const,
    id: id(turn, 1),
    agent: "build",
    model,
    finish: "stop" as const,
    time: { created: turn * 10 + 1, completed: turn * 10 + 2 },
    content: [
      { type: "text" as const, text: prose(turn) },
      {
        type: "tool" as const,
        id: `tool-${turn}`,
        name: "bash",
        time: { created: turn * 10 + 1, completed: turn * 10 + 1 },
        state: {
          status: "completed" as const,
          input: { command: `bun test --filter turn-${turn}` },
          content: [
            {
              type: "text" as const,
              text: Array.from({ length: 80 }, (_, line) => `turn ${turn} output line ${line} `.repeat(3)).join("\n"),
            },
          ] as [{ type: "text"; text: string }],
          metadata: {},
        },
      },
      { type: "text" as const, text: `Done with turn ${turn}.` },
    ],
  },
]).flat()

await using state = await tmpdir()
await using app = await createAppFixture({
  width: widths[0],
  height,
  state: state.path,
  args: { sessionID: session.id },
  config: {
    animations: false,
    session: { verbosity: "medium" },
    tabs: { enabled: false },
    keybinds: { "session.messages_last_user": "ctrl+shift+u" },
  },
  fetch: (url) => {
    if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
    if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
    if (url.pathname === `/api/session/${session.id}/message`) return json({ data: messages.toReversed(), cursor: {} })
    if (url.pathname.endsWith("/inbox") || url.pathname.endsWith("/permission")) return json({ data: [] })
  },
})
const find = (node: Renderable): ScrollBoxRenderable | undefined =>
  node instanceof ScrollBoxRenderable && node.getRenderable(id(turns - 1, 0))
    ? node
    : node.getChildren().map(find).find(Boolean)
const count = (node: Renderable): number => node.getChildren().reduce((total, child) => total + count(child), 1)
const mounted = (scroll: ScrollBoxRenderable) => ({
  rows: scroll.getChildren().length,
  renderables: scroll.getChildren().reduce((total, child) => total + count(child), 0),
})

await app.ready
await waitForHighlightedFrame(app, (frame) => frame.includes(`Done with turn ${turns - 1}.`), { maxPasses: 200 })
const scroll = find(app.renderer.root)!
if (mode === "navigated") {
  // Navigate to the last prompt: message navigation mounts the whole transcript first.
  app.mockInput.pressKey("u", { ctrl: true, shift: true })
  await app.waitFor(() => scroll.getRenderable(id(0, 0)) !== undefined, { maxPasses: 400 })
}
await app.waitForVisualIdle({ quietFrames: 5, maxFrames: 400 })
const before = mounted(scroll)

app.renderer.pause()
const samples = Array.from({ length: resizes }, () => 0)
for (const index of samples.keys()) {
  const start = performance.now()
  app.resize(widths[(index + 1) % widths.length], height)
  await app.renderOnce()
  samples[index] = performance.now() - start
}
const after = mounted(scroll)

const sorted = samples.toSorted((a, b) => a - b)
const quantile = (q: number) => sorted[Math.min(sorted.length - 1, Math.floor(q * sorted.length))]
console.log(
  JSON.stringify({
    turns,
    resizes,
    mode,
    first: Number(samples[0].toFixed(2)),
    median: Number(quantile(0.5).toFixed(2)),
    p95: Number(quantile(0.95).toFixed(2)),
    max: Number(sorted.at(-1)!.toFixed(2)),
    mounted: { before, after },
  }),
)
