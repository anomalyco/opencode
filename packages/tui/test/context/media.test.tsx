/** @jsxImportSource @opentui/solid */
import {
  CliRenderEvents,
  resolveImageRenderProtocol,
  type BoxRenderable,
  type ScrollBoxRenderable,
} from "@opentui/core"
import { ManualClock, setRendererCapabilities } from "@opentui/core/testing"
import { expect, test } from "bun:test"
import FastCheck from "fast-check"
import { createSignal, For, onCleanup, onMount } from "solid-js"
import { useMedia } from "../../src/context/media"
import { image, renderMedia, video } from "../fixture/media"

type Run<T> = (value: T) => Promise<void>
type Value<A> = A extends FastCheck.Arbitrary<infer V> ? V : never
const holds = <T,>(options: FastCheck.Parameters<[NoInfer<T>]>, input: FastCheck.Arbitrary<T>, run: Run<T>) =>
  FastCheck.assert(FastCheck.asyncProperty(input, run), options)
const between = (min: number, max: number) => FastCheck.integer({ min, max })
const size = (rows: number) => FastCheck.tuple(between(20, 120), between(4, rows))
// Items with no bytes to show, so nothing decodes.
const missing = [image("image", { path: "/missing.png" })]

test("the cell size is read on capability reports, resizes and rich media toggles, then every 250 ms for 10 s until a resolution arrives, and turning rich media off closes every player", () => {
  // The reply to a pixel query, which the test renderer never sends, comes without an event.
  const pixels = FastCheck.record({ width: FastCheck.nat(4_000), height: FastCheck.nat(4_000) })
  const report = FastCheck.record({ resolution: FastCheck.option(pixels, { nil: null }) })
  const advance = FastCheck.record({ advance: FastCheck.constantFrom<number>(100, 250, 1_000, 6_000, 12_000) })
  const capabilities = FastCheck.record({ kitty_graphics: FastCheck.boolean(), sixel: FastCheck.boolean() })
  const events = FastCheck.oneof(FastCheck.record({ capabilities }), FastCheck.record({ resize: size(50) }))
  const operation = FastCheck.oneof(report, advance, advance, events, FastCheck.constantFrom("toggle", "open"))
  const input = FastCheck.tuple(FastCheck.boolean(), FastCheck.array(operation, { maxLength: 16 }))
  // A resolution is read at the next poll, 250 ms on, and still just before the polling stops 10 s on, but not after.
  const reply = { resolution: { width: 1_000, height: 600 } }
  const examples = [[], [6_000, 3_750], [6_000, 4_000]].map((waits): [Value<typeof input>] => {
    const advances = waits.map((ms) => ({ advance: ms }))
    return [[true, [...advances, reply, { advance: 250 }]]]
  })
  return holds({ numRuns: 25, examples }, input, async ([rich, operations]) => {
    const clock = new ManualClock()
    await using host = await renderMedia(() => null, rich, clock)
    const media = host.media()
    const renderer = host.app.renderer
    // Twice as tall as wide without a pixel resolution; blocks draw two pixels a cell, and a pixel protocol without a
    // resolution guesses 10.
    const read = () => {
      const pixels = renderer.resolution
      const protocol = resolveImageRenderProtocol("auto", renderer.capabilities, pixels !== null)
      const width = pixels && pixels.width > 0 && pixels.height > 0 ? pixels.width / renderer.width : 0
      const cellAspect = width ? pixels!.height / renderer.height / width : 2
      const thumbnailFps = { kitty: 15, sixel: 10, blocks: 12 }[protocol]
      return { protocol, thumbnailFps, cellAspect, cellPixels: protocol === "blocks" ? 2 : width || 10 }
    }
    let last = read()
    let poll: { start: number; reads: number } | undefined
    const restart = () => {
      last = read()
      poll = renderer.resolution || !rich ? undefined : { start: clock.now(), reads: 0 }
    }
    restart()
    let open = { viewer: false, pip: false, active: "" }
    for (const operation of operations) {
      if (operation === "toggle") {
        await host.setRichMedia((rich = !rich))
        restart()
        if (!rich) open = { viewer: false, pip: false, active: "" }
      } else if (operation === "open") {
        media.openViewer(missing, 0)
        media.openPip(video("video", { path: "/missing.mp4" }))
        media.setActiveTile("tile")
        open = { viewer: true, pip: true, active: "tile" }
      } else if ("capabilities" in operation) {
        renderer.emit(CliRenderEvents.CAPABILITIES, setRendererCapabilities(renderer, operation.capabilities))
        restart()
      } else if ("resolution" in operation) Object.assign(renderer, { _resolution: operation.resolution })
      else if ("resize" in operation) {
        host.app.resize(...operation.resize)
        restart()
      } else {
        clock.advance(operation.advance)
        const reads = poll && Math.min(40, Math.floor((clock.now() - poll.start) / 250))
        if (poll && reads! > poll.reads) {
          last = read()
          poll = renderer.resolution || reads === 40 ? undefined : { ...poll, reads: reads! }
        }
      }
      const state = { protocol: media.protocol(), thumbnailFps: media.thumbnailFps(), cellAspect: media.cellAspect() }
      const players = { viewer: !!media.viewer(), pip: !!media.pip(), active: media.activeTile() ?? "" }
      const actual = { ...state, cellPixels: media.cellPixels(), transport: renderer.kittyImageTransport, ...players }
      expect(actual).toEqual({ ...last, transport: rich ? "file" : "raw", ...open })
    }
  })
})

test("a video's duration is known by its file however the item names it, or else by its data", async () => {
  await using host = await renderMedia(() => null)
  const media = host.media()
  let runs = 0
  const TARGETS = ["/R/my clip.mp4", "/R/100%.mov", "C:\\R\\a b.mp4", "data:,AR", "data:,BR"]
  const seconds = FastCheck.option(FastCheck.integer({ min: 1, max: 9_999 }), { nil: undefined })
  const step = FastCheck.record({ target: FastCheck.nat(4), spelling: FastCheck.nat(3), seconds })
  await holds({ numRuns: 100 }, FastCheck.array(step, { maxLength: 20 }), async (steps) => {
    // Each run names files and data no earlier run noted.
    const run = String(runs++)
    const targets = TARGETS.map((target) => target.replaceAll("R", run))
    const known = new Map<string, number>()
    for (const step of steps) {
      const target = targets[step.target]!
      const [drive = "", ...names] = target.startsWith("/") ? ["", ...target.slice(1).split("/")] : target.split("\\")
      const href = (letter: string) => "file:///" + (drive && letter + "/") + names.map(encodeURIComponent).join("/")
      const [url, loose] = [href(drive), href(drive.toLowerCase()).replaceAll("%20", " ")]
      const spellings = [{ path: target }, { uri: url }, { uri: loose }, { uri: "data:,C", source: loose }]
      const named = target.startsWith("data:") ? { uri: target } : spellings[step.spelling]
      const item = video("item", { path: undefined, uri: "", ...named })
      if (step.seconds) media.noteDuration(item, step.seconds)
      if (step.seconds) known.set(target, step.seconds)
      expect(media.duration(item)).toBe(known.get(target))
    }
  })
})

function Tile(props: { id: string }) {
  const media = useMedia()
  let box: BoxRenderable | undefined
  onMount(() => onCleanup(media.trackPoster(props.id, box!)))
  return <box ref={(element: BoxRenderable) => (box = element)} height={2} flexShrink={0} />
}

test("at most four tiles have players, those showing the most of themselves, one opening a frame, and one that drops out keeps its player under two seconds while among the four latest to", () => {
  const set = FastCheck.tuple(FastCheck.constantFrom("scroll", "unmount", "box", "spacer"), FastCheck.nat(40))
  const advance = FastCheck.record({ advance: FastCheck.constantFrom(100, 500, 1_500, 2_000, 2_500) })
  const toggle = FastCheck.constantFrom("mount", "hide", "hide", "viewer")
  const operation = FastCheck.oneof(set, advance, FastCheck.record({ resize: size(30) }), toggle)
  const operations = FastCheck.array(operation, { maxLength: 16 })
  // Tiles move without an event in a scroll box whose content is shorter than the box, as a spacer above them grows;
  // under the viewer none rank.
  const examples: [Value<typeof operations>][] = [
    [[["box", 16], { resize: [20, 4] }, ["spacer", 2]]],
    [["viewer", { advance: 2_500 }, "mount"]],
  ]
  return holds({ numRuns: 20, examples }, operations, async (operations) => {
    const clock = new ManualClock()
    const [keys, setKeys] = createSignal(Array.from({ length: 8 }, (_, index) => "t" + index))
    const [height, setHeight] = createSignal(9)
    const [spacer, setSpacer] = createSignal(0)
    const [visible, setVisible] = createSignal(true)
    let scroll: ScrollBoxRenderable | undefined
    // Like the session pane under a fullscreen panel, the box keeps its size while hidden.
    const view = () => (
      <box position="absolute" width={80} height={30} visible={visible()}>
        <scrollbox ref={(element: ScrollBoxRenderable) => (scroll = element)} height={height()} flexShrink={0}>
          <box height={spacer()} flexShrink={0} />
          <For each={keys()}>{(key) => <Tile id={key} />}</For>
        </scrollbox>
      </box>
    )
    await using host = await renderMedia(view, false, clock)
    const media = host.media()
    let mounted = 8
    let viewer = false
    let open = new Set(keys().filter(media.posterOpen))
    const since = new Map<string, number>()
    // The tiles within half a scroll box or screen of view, and the four of them showing the most of themselves, the
    // first mounted first when they show as much. Under the viewer none rank.
    const ranking = () => {
      const view = Math.min(host.app.renderer.height, height())
      const tiles = keys().map((key, index) => {
        const y = spacer() + 2 * index - scroll!.scrollTop
        const overlap = (from: number, to: number) => Math.max(0, Math.min(y + 2, to) - Math.max(y, from))
        return { key, share: overlap(0, view) / 2, near: visible() && overlap(-view / 2, view * 1.5) > 0 }
      })
      const near = tiles.filter((tile) => tile.near)
      const ranked = viewer ? [] : near.toSorted((a, b) => b.share - a.share).slice(0, 4)
      return { near: near.map((tile) => tile.key), ranked: ranked.map((tile) => tile.key) }
    }
    const frame = async (placed: boolean) => {
      await host.app.renderOnce()
      const now = clock.now()
      const { near, ranked } = ranking()
      for (const key of open) if (ranked.includes(key)) since.delete(key)
      if (placed) for (const key of open) if (!ranked.includes(key) && !since.has(key)) since.set(key, now)
      const next = new Set(keys().filter(media.posterOpen))
      const added = [...next].filter((key) => !open.has(key))
      const kept = [...next].filter((key) => !ranked.includes(key))
      const closed = [...open].filter((key) => keys().includes(key) && !ranked.includes(key) && !next.has(key))
      const later = (key: string) => kept.filter((other) => since.get(other)! >= since.get(key)!).length
      // One opens a frame, the best ranked first; no ranked tile closes; a tile that no longer ranks stays open only
      // under two seconds, and closes sooner only behind four that dropped out later.
      expect({
        opened: added.length < 2 && added.every((key) => key === ranked.find((other) => !open.has(other))),
        ranked: ranked.filter((key) => open.has(key) && !next.has(key)),
        kept: kept.length > 4 ? kept : kept.filter((key) => !open.has(key) || now - since.get(key)! >= 2_000),
        closed: closed.filter((key) => now - since.get(key)! < 2_000 && later(key) < 4),
        shown: keys().filter(media.posterShown),
      }).toEqual({ opened: true, ranked: [], kept: [], closed: [], shown: near })
      for (const key of since.keys()) if (!next.has(key)) since.delete(key)
      open = next
      return added.length
    }

    await frame(true)
    for (const operation of operations) {
      if (operation === "mount") setKeys([...keys(), "t" + mounted++])
      else if (operation === "hide") setVisible(!visible())
      else if (operation === "viewer") (viewer = !viewer) ? media.openViewer(missing, 0) : media.closeViewer()
      else if ("advance" in operation) clock.advance(operation.advance)
      else if ("resize" in operation) host.app.resize(...operation.resize)
      else if (operation[0] === "scroll") scroll!.scrollTo(operation[1])
      else if (operation[0] === "box") setHeight(2 + (operation[1] % 23))
      else if (operation[0] === "spacer") setSpacer(operation[1] % 31)
      else setKeys(keys().filter((_, index) => index !== operation[1] % keys().length))
      let frames = 0
      while ((await frame(frames === 0)) > 0) expect(++frames).toBeLessThanOrEqual(4)
      expect(ranking().ranked.filter((key) => !open.has(key))).toEqual([])
    }
  })
})
