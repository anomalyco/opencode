/** @jsxImportSource @opentui/solid */
import { CliRenderEvents, type BoxRenderable, type ScrollBoxRenderable } from "@opentui/core"
import { ManualClock, setRendererCapabilities } from "@opentui/core/testing"
import { expect, test } from "bun:test"
import { createSignal, For, type JSX } from "solid-js"
import { image, renderMedia, video } from "../fixture/media"

test("re-reads the protocol on capability reports, and the cell size when rich media turns on and after resizes", async () => {
  const clock = new ManualClock()
  await using host = await renderMedia(() => null, false, clock)
  const renderer = host.app.renderer
  const media = host.media()
  const state = () => ({
    protocol: media.protocol(),
    thumbnailFps: media.thumbnailFps(),
    cellAspect: media.cellAspect(),
    cellPixels: media.cellPixels(),
  })
  // The test renderer sends no pixel query, so it would drop the terminal's reply; set what the reply would.
  const report = (width: number, height: number) => Object.assign(renderer, { _resolution: { width, height } })
  expect(state()).toEqual({ protocol: "blocks", thumbnailFps: 12, cellAspect: 2, cellPixels: 2 })
  renderer.emit(CliRenderEvents.CAPABILITIES, setRendererCapabilities(renderer, { kitty_graphics: true }))
  expect(state()).toEqual({ protocol: "kitty", thumbnailFps: 15, cellAspect: 2, cellPixels: 10 })

  // Sixel needs the pixel resolution, which arrives without an event at startup and after every resize.
  renderer.emit(CliRenderEvents.CAPABILITIES, setRendererCapabilities(renderer, { sixel: true }))
  report(1600, 960)
  await host.setRichMedia(true)
  expect(state()).toEqual({ protocol: "sixel", thumbnailFps: 10, cellAspect: 1.6, cellPixels: 20 })
  host.app.resize(40, 20)
  report(800, 480)
  clock.advance(250)
  expect(state()).toEqual({ protocol: "sixel", thumbnailFps: 10, cellAspect: 1.2, cellPixels: 20 })
})

test("rich media sends Kitty frames through files, and turning it off closes every player and restores the transport", async () => {
  await using host = await renderMedia(() => null)
  const media = host.media()
  const renderer = host.app.renderer
  expect(renderer.kittyImageTransport).toBe("raw")
  await host.setRichMedia(true)
  expect(renderer.kittyImageTransport).toBe("file")

  media.openViewer([image("image"), video("video")], 1)
  media.openPip(video("video"))
  media.setActiveTile("tile")
  await host.setRichMedia(false)
  expect(media.viewer()).toBeUndefined()
  expect(media.pip()).toBeUndefined()
  expect(media.activeTile()).toBeUndefined()
  expect(renderer.kittyImageTransport).toBe("raw")
})

test("a video's duration is known by its file, however its URL is encoded, or by its data", async () => {
  await using host = await renderMedia(() => null)
  const media = host.media()
  const data = (uri: string) => video("data", { path: undefined, uri })
  media.noteDuration(video("a", { path: undefined, uri: "file:///clips/a%20b.mp4" }), 4)
  media.noteDuration(data("data:video/mp4;base64,AAAA"), 2)
  expect(media.duration(video("b", { path: "/clips/a b.mp4" }))).toBe(4)
  expect(media.duration(data("data:video/mp4;base64,AAAA"))).toBe(2)
  expect(media.duration(data("data:video/mp4;base64,BBBB"))).toBeUndefined()
})

test("players go to the four tiles showing the most of themselves, one per frame, and stay two seconds with tiles that drop out", async () => {
  const clock = new ManualClock()
  const boxes: BoxRenderable[] = []
  let scroll: ScrollBoxRenderable | undefined
  // A 9-row scroll box over twelve 2-row tiles: four show whole, and the fifth shows its first row.
  await using host = await renderMedia(
    () => (
      <scrollbox ref={(element: ScrollBoxRenderable) => (scroll = element)} height={9}>
        <For each={Array.from({ length: 12 })}>
          {() => <box ref={(element: BoxRenderable) => boxes.push(element)} height={2} flexShrink={0} />}
        </For>
      </scrollbox>
    ),
    false,
    clock,
  )
  const media = host.media()
  const keys = boxes.map((_, index) => String(index))
  keys.forEach((key, index) => media.trackPoster(key, boxes[index]!))
  let opened = 0
  let open: string[] = []
  // Renders a frame and returns the players it opened.
  const frame = async () => {
    await host.app.renderOnce()
    const next = keys.filter(media.posterOpen)
    const added = next.filter((key) => !open.includes(key))
    opened += added.length
    open = next
    return added.join()
  }
  // Renders frames until one opens no player.
  const settle = async () => {
    while ((await frame()) !== "");
  }
  // Each player blocks its frame while it opens, so tiles that rank together get theirs one per frame, best first.
  expect([await frame(), await frame(), await frame(), await frame(), await frame()]).toEqual(["0", "1", "2", "3", ""])
  // Tiles within half the box's height show before they scroll in.
  expect(keys.filter(media.posterShown).join()).toBe("0,1,2,3,4,5,6")

  // Scrolled a row, tile 4 shows whole and takes a player from tile 0, now half hidden, which keeps its own for now.
  // Scrolling back and forth over that edge opens no player again.
  for (const top of [1, 0, 1, 0, 1]) {
    scroll!.scrollTo(top)
    clock.advance(500)
    await settle()
    expect(open.join()).toBe("0,1,2,3,4")
  }
  expect(opened).toBe(5)
  // Nothing moves, so only the grace timer asks for the placement that takes tile 0's player.
  clock.advance(2_000)
  await settle()
  expect(open.join()).toBe("1,2,3,4")

  // Under the viewer, tiles rank no more, so they keep their players only as long.
  media.openViewer([image("image")], 0)
  await settle()
  clock.advance(2_000)
  await settle()
  expect(open).toEqual([])
  media.closeViewer()
  await settle()
  expect(open.join()).toBe("1,2,3,4")

  // Scrolled past them twice in a row, at most four tiles that dropped out keep their players, the latest ones.
  scroll!.scrollTo(9)
  await settle()
  expect(open.join()).toBe("1,2,3,4,5,6,7,8")
  clock.advance(500)
  scroll!.scrollTo(15)
  await settle()
  expect(open).toHaveLength(8)
  expect(open).toEqual(expect.arrayContaining(["5", "6", "7", "8", "9", "10", "11"]))
})

test("a tile under a hidden ancestor drops its player, and gets it back when the ancestor shows again", async () => {
  const clock = new ManualClock()
  const [visible, setVisible] = createSignal(true)
  let tile: BoxRenderable | undefined
  // Like the session pane under a fullscreen panel, the box keeps its width while hidden, so nothing resizes.
  await using host = await renderMedia(
    () => (
      <box position="absolute" width={40} height={20} visible={visible()}>
        <scrollbox height={9}>
          <box ref={(element: BoxRenderable) => (tile = element)} height={2} flexShrink={0} />
          <box height={20} flexShrink={0} />
        </scrollbox>
      </box>
    ),
    false,
    clock,
  )
  const media = host.media()
  media.trackPoster("tile", tile!)
  const state = async () => {
    await host.app.renderOnce()
    return { shown: media.posterShown("tile"), open: media.posterOpen("tile") }
  }
  expect(await state()).toEqual({ shown: true, open: true })

  // Nothing moves; the tile keeps its player only the usual two seconds.
  setVisible(false)
  expect(await state()).toEqual({ shown: false, open: true })
  clock.advance(2_000)
  expect(await state()).toEqual({ shown: false, open: false })

  setVisible(true)
  expect(await state()).toEqual({ shown: true, open: true })
})

// Each change brings the tile from beyond half a scroll box or screen away to within it, through one event alone.
test.each([
  {
    event: "the scroll box content resizes",
    view: (grown: () => boolean, tile: () => JSX.Element) => (
      <scrollbox height={9}>
        <box height={grown() ? 2 : 20} flexShrink={0} />
        {tile()}
        <box height={10} flexShrink={0} />
      </scrollbox>
    ),
  },
  {
    event: "the scroll box resizes",
    view: (grown: () => boolean, tile: () => JSX.Element) => (
      <scrollbox height={grown() ? 9 : 4}>
        <box height={12} flexShrink={0} />
        {tile()}
        <box height={10} flexShrink={0} />
      </scrollbox>
    ),
  },
  {
    event: "the terminal resizes",
    view: (_: () => boolean, tile: () => JSX.Element) => (
      <box>
        <box height={26} flexShrink={0} />
        {tile()}
      </box>
    ),
  },
])("a tile shows and opens a player when $event", async (row) => {
  const [grown, setGrown] = createSignal(false)
  let tile: BoxRenderable | undefined
  await using host = await renderMedia(() =>
    row.view(grown, () => <box ref={(element: BoxRenderable) => (tile = element)} height={2} flexShrink={0} />),
  )
  const media = host.media()
  const state = async () => {
    await host.app.renderOnce()
    return { shown: media.posterShown("tile"), open: media.posterOpen("tile") }
  }
  host.app.resize(80, 16)
  await host.app.renderOnce()
  media.trackPoster("tile", tile!)
  expect(await state()).toEqual({ shown: false, open: false })
  if (row.event === "the terminal resizes") host.app.resize(80, 30)
  else setGrown(true)
  expect(await state()).toEqual({ shown: true, open: true })
})
