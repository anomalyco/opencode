/** @jsxImportSource @opentui/solid */
import {
  CliRenderEvents,
  ImageRenderable,
  InputRenderable,
  TextRenderable,
  type Renderable,
  type TextareaRenderable,
} from "@opentui/core"
import { ManualClock } from "@opentui/core/testing"
import { expect, test } from "bun:test"
import { createRoot, type JSX } from "solid-js"
import type { MediaItem } from "../../src/component/media/model"
import { createSeekThrottle } from "../../src/component/media/seek-bar"
import {
  descendants,
  header,
  image,
  imageFixture,
  longVideoFixture,
  renderMedia,
  showsHeader,
  video,
} from "../fixture/media"

type Viewer = Awaited<ReturnType<typeof renderViewer>>

test("takes the keys from the editor, even when a closing dialog focuses it, and gives them back", async () => {
  let composer: TextareaRenderable | undefined
  let submits = 0
  await using viewer = await renderViewer(() => (
    <textarea
      ref={(element: TextareaRenderable) => (composer = element)}
      keyBindings={[{ name: "return", action: "submit" }]}
      onSubmit={() => submits++}
    />
  ))
  composer!.focus()
  // Opened from the palette, which focuses the editor again a moment after it is cleared.
  const refocused = Promise.withResolvers<void>()
  viewer.app.renderer.on(CliRenderEvents.FOCUSED_RENDERABLE, (node: Renderable | null) => {
    if (node === composer) refocused.resolve()
  })
  viewer.dialog().replace(() => <text>palette</text>)
  viewer.media().openViewer([image("image")], 0)
  viewer.dialog().clear()
  await refocused.promise
  await viewer.app.mockInput.typeText("hello")
  viewer.app.mockInput.pressEnter()
  await viewer.app.renderOnce()
  expect(composer!.plainText).toBe("")
  expect(submits).toBe(0)
  expect(viewer.media().viewer()).toBeDefined()
  expect(viewer.keymap().mode.current()).toBe("modal")

  viewer.app.mockInput.pressEscape()
  await viewer.until(() => viewer.media().viewer() === undefined && composer!.focused)
  expect(viewer.keymap().mode.current()).toBe("base")
})

test("fills the terminal under toasts, and a dialog over it takes its keys, the comma too, until it closes", async () => {
  await using viewer = await renderViewer()
  viewer.media().openViewer([image("a"), image("b")], 0)
  await viewer.until(() => showsHeader(viewer.frame(), "a.png", "1 of 2"))
  expect(viewer.find("media-viewer")).toMatchObject({ width: 80, height: 30 })
  viewer.toast().show({ message: "Copied to clipboard", variant: "info" })
  await viewer.app.renderOnce()
  expect(viewer.frame()).toContain("Copied to clipboard")

  let field: InputRenderable | undefined
  viewer.dialog().replace(() => <input ref={(element: InputRenderable) => (field = element)} />)
  await viewer.app.renderOnce()
  field!.focus()
  await viewer.app.mockInput.typeText("a,b]")
  await viewer.app.renderOnce()
  expect(field!.value).toBe("a,b]")
  // The toast covers the header's right end; its name still shows the item.
  expect(header(viewer.frame())).toStartWith("a.png")
  viewer.app.mockInput.pressEscape()
  await viewer.until(() => viewer.dialog().stack.length === 0)
  expect(viewer.media().viewer()).toBeDefined()
  await viewer.press("]")
  await viewer.until(() => header(viewer.frame()).startsWith("b.png"))
})

test("a short terminal scrolls the keys panel with the arrows and the wheel, a taller one shows all of it, and esc closes it first", async () => {
  await using viewer = await renderViewer()
  viewer.app.resize(80, 14)
  viewer.media().openViewer([image("a")], 0)
  await viewer.until(() => showsHeader(viewer.frame(), "a.png", "1 of 1"))
  await viewer.press("?")
  expect(viewer.frame()).toContain("Playback")
  expect(viewer.frame()).not.toContain("Copy path")
  for (const _ of Array.from({ length: 20 })) await viewer.press("down")
  expect(viewer.frame()).toContain("Copy path")
  const panel = viewer.find("media-viewer-keys")!
  for (const direction of ["up", "down"] as const) {
    for (const _ of Array.from({ length: 20 })) await viewer.app.mockMouse.scroll(panel.x + 4, panel.y + 4, direction)
    await viewer.app.renderOnce()
    expect(viewer.frame().includes("Playback")).toBe(direction === "up")
  }

  // Scrolled to the end, then resized to fit, the whole list shows from its top.
  viewer.app.resize(80, 30)
  await viewer.app.renderOnce()
  await viewer.app.renderOnce()
  for (const text of ["Playback", "Navigate", "View", "Copy path"]) expect(viewer.frame()).toContain(text)
  viewer.app.mockInput.pressEscape()
  await viewer.app.renderOnce()
  expect(viewer.find("media-viewer-keys")).toBeUndefined()
  expect(viewer.media().viewer()).toBeDefined()
})

test("the details describe a video and stay inside the picture, shortening a long name and cutting rows off above the controls", async () => {
  await using viewer = await renderViewer()
  const name = `${"long-name-".repeat(9)}end.mp4`
  viewer.media().openViewer([video("clip", { name })], 0)
  await viewer.until(() => viewer.videos("media-viewer-stage")[0]?.playing === true && seekBar(viewer) !== undefined)
  await viewer.press("i")
  await viewer.until(() => viewer.frame().includes("Resolution  160×90"))
  expect(viewer.frame()).toMatch(/Name {8}long-name-\S*…\S*-end\.mp4/)
  expect(viewer.frame()).toContain("Frame rate  10 fps")
  expect(viewer.frame()).toContain("Duration    0:02")
  viewer.app.resize(44, 14)
  await viewer.app.renderOnce()
  await viewer.app.renderOnce()
  const stage = viewer.find("media-viewer-stage")!
  const info = viewer.find("media-viewer-info")!
  expect(info.x).toBeGreaterThanOrEqual(stage.x)
  expect(info.x + info.width).toBeLessThanOrEqual(stage.x + stage.width)
  expect(info.y + info.height).toBeLessThanOrEqual(stage.y + stage.height)
  expect(viewer.frame()).toMatch(/[▶⏸] {2}0:0\d {2}[━●]/)
})

test("zooms an image with keys and the wheel, pans it by dragging, resets, and closes from the header", async () => {
  await using viewer = await renderViewer()
  viewer.media().openViewer([image("a"), image("b")], 0)
  await viewer.until(() => showsHeader(viewer.frame(), "a.png", "1 of 2") && picture(viewer).crop !== undefined)
  const full = { left: 0, top: 0, width: 96, height: 48 }
  expect(picture(viewer).crop).toEqual(full)

  for (const key of ["+", "+", "+"]) await viewer.press(key)
  const zoomed = picture(viewer).crop!
  expect(zoomed.width).toBeLessThan(full.width)
  // The zoom shows on the picture for a moment.
  expect(viewer.frame()).toMatch(/Zoom \d+%/)
  viewer.clock.advance(1_200)
  await viewer.app.renderOnce()
  expect(viewer.find("media-viewer-osd")).toBeUndefined()
  // Clicking the filmstrip card of the image it shows keeps its zoom.
  const card = viewer.find("media-viewer-filmstrip")!.getChildren()[0]!
  await viewer.app.mockMouse.click(card.x + 1, card.y + 1)
  await viewer.app.renderOnce()
  expect(picture(viewer).crop).toEqual(zoomed)

  const stage = viewer.find("media-viewer-stage")!
  const center = { x: stage.x + Math.floor(stage.width / 2), y: stage.y + Math.floor(stage.height / 2) }
  await viewer.app.mockMouse.drag(center.x, center.y, center.x + 10, center.y)
  expect(picture(viewer).crop!.left).toBeLessThan(zoomed.left)
  await viewer.press("r")
  expect(picture(viewer).crop).toEqual(full)
  expect(viewer.frame()).toContain("Fit")
  await viewer.app.mockMouse.scroll(center.x, center.y, "up")
  await viewer.app.renderOnce()
  expect(picture(viewer).crop!.width).toBeLessThan(full.width)

  const lines = viewer.frame().split("\n")
  const row = lines.findIndex((line) => line.includes("1 of 2  esc"))
  await viewer.app.mockMouse.click(lines[row]!.lastIndexOf("esc"), row)
  expect(viewer.media().viewer()).toBeUndefined()
})

test("the header names the file without its path, and a long name gives way to the position and esc", async () => {
  await using viewer = await renderViewer()
  const name = `/home/me/pasted/${"long-name-".repeat(9)}end.png`
  viewer.media().openViewer([image("long", { name }), image("b")], 0)
  await viewer.until(() => header(viewer.frame()).endsWith("1 of 2  esc"))
  const line = header(viewer.frame())
  expect(line).not.toContain("/home/me")
  // Shortened in the middle, keeping its start and extension, with a gap before the position.
  expect(line).toMatch(/^long-name-\S*\.\.\.\S*-end\.png {2,}1 of 2  esc$/)
  // The filmstrip's labels leave the path out too.
  expect(viewer.frame()).not.toContain("/home/")
})

test("the header's name opens a menu to copy the file's path and open its folder, and c copies it, when there is a file", async () => {
  await using viewer = await renderViewer()
  const kept: MediaItem = { id: "kept", kind: "image", mime: "image/png", uri: "media:abc", name: "kept.png" }
  viewer.media().openViewer([image("a"), kept], 0)
  await viewer.until(() => showsHeader(viewer.frame(), "a.png", "1 of 2"))
  const row = () =>
    viewer
      .frame()
      .split("\n")
      .findIndex((line) => line.trim() !== "")
  await viewer.app.mockMouse.click(3, row())
  await viewer.until(() => viewer.frame().includes("Copy path"))
  expect(viewer.frame()).toContain("Open folder")
  viewer.app.mockInput.pressEnter()
  await viewer.until(() => viewer.copied.length === 1 && viewer.dialog().stack.length === 0)
  // c copies it without the menu.
  await viewer.press("c")
  await viewer.until(() => viewer.copied.length === 2)
  expect(viewer.copied).toEqual([imageFixture, imageFixture])

  // A file known only by its content has no path to copy.
  await viewer.press("]")
  // The copy's toast may still cover the header's right end.
  await viewer.until(() => header(viewer.frame()).startsWith("kept.png"))
  await viewer.app.mockMouse.click(3, row())
  await viewer.app.renderOnce()
  expect(viewer.dialog().stack.length).toBe(0)
  await viewer.press("c")
  expect(viewer.frame()).toContain("No file to copy")
  expect(viewer.copied).toHaveLength(2)
})

test("arrows move between images and seek in a video, brackets move on, and unplayable media is explained", async () => {
  await using viewer = await renderViewer()
  const webm = { id: "webm", kind: "video" as const, mime: "video/webm", uri: "", name: "clip.webm" }
  viewer.media().openViewer([image("image"), video("clip"), video("broken", { path: import.meta.path }), webm], 0)
  await viewer.until(() => showsHeader(viewer.frame(), "image.png", "1 of 4"))
  await viewer.press("right")
  await viewer.until(() => showsHeader(viewer.frame(), "clip.mp4", "2 of 4"))
  await viewer.press("right")
  expect(showsHeader(viewer.frame(), "clip.mp4", "2 of 4")).toBe(true)
  await viewer.press("]")
  await viewer.until(() => viewer.frame().includes("Can't play this video"))
  expect(viewer.frame()).toContain("H.264")
  await viewer.press("]")
  await viewer.until(() => viewer.frame().includes("Can't play video/webm"))
  await viewer.press("]")
  await viewer.until(() => showsHeader(viewer.frame(), "image.png", "1 of 4"))
  await viewer.press("[")
  await viewer.until(() => showsHeader(viewer.frame(), "clip.webm", "4 of 4"))
})

test("controls a video from the keyboard, adding up keys pressed faster than the seeks run", async () => {
  await using viewer = await renderViewer()
  const player = await openVideo(viewer)
  await viewer.press(" ")
  expect(player.paused).toBe(true)

  // Each key and the time in seconds it leaves the 2 s clip at, starting from where the previous one left it.
  const steps = [
    ["5", 1],
    [".", 1.1],
    [",", 1],
    ["shift+left", 0],
    ["right", 2],
    ["0", 0],
  ] as const
  for (const [key, time] of steps) {
    await viewer.press(key)
    viewer.clock.advance(120)
    expect(player.currentTime).toBeCloseTo(time, 1)
  }

  // Each key starts where the one before aims, not where the throttled seeks have got to, and the seek bar shows
  // where they are headed.
  await viewer.press("shift+right")
  for (const key of [".", ".", "."]) await viewer.press(key)
  const bar = seekBar(viewer)!
  expect(bar.plainText.indexOf("●")).toBe(Math.round((1.3 / 2) * (bar.width - 1)))
  viewer.clock.advance(120)
  expect(player.currentTime).toBeCloseTo(1.3, 1)

  // Each key and what it shows on the picture.
  await viewer.press("m")
  expect(player.muted).toBe(true)
  expect(viewer.frame()).toContain("Muted")
  await viewer.press("l")
  expect(player.loop).toBe(true)
  expect(viewer.frame()).toContain("Loop on")
  await viewer.press("down")
  expect(player.volume).toBeCloseTo(0.9)
  expect(viewer.frame()).toContain("Volume 90%")
  await viewer.press(" ")
  expect(player.playing).toBe(true)
  // Playback moves the player away from the last seek, so the key that made it seeks there again.
  await viewer.press("0")
  viewer.clock.advance(120)
  player.seek(1)
  await viewer.press("0")
  viewer.clock.advance(120)
  expect(player.currentTime).toBeCloseTo(0, 1)
})

test("the seek throttle skips a repeated time and waits 120 ms, or twice as long as the last seek took", () => {
  const clock = new ManualClock()
  const runs: number[] = []
  let cost = 0
  const throttle = createRoot(() =>
    createSeekThrottle(clock, (time) => {
      runs.push(time)
      clock.advance(cost)
    }),
  )
  // A flush, like the release that ends a drag, seeks at once and starts the interval. OpenTUI decodes even an
  // unchanged seek again, so the same time is skipped.
  throttle.flush(1)
  throttle.flush(1)
  throttle.push(2)
  clock.advance(119)
  expect(runs).toEqual([1])
  clock.advance(1)
  expect(runs).toEqual([1, 2])

  // A seek that takes 100 ms of the clock, like a slow 1080p decode, holds the next one 200 ms from its start.
  cost = 100
  throttle.flush(3)
  cost = 0
  throttle.push(4)
  clock.advance(99)
  expect(runs).toEqual([1, 2, 3])
  clock.advance(1)
  expect(runs).toEqual([1, 2, 3, 4])
})

test("hovering the seek bar previews the resting pointer's frame silently, without moving the video", async () => {
  await using viewer = await renderViewer()
  const player = await openVideo(viewer)
  await viewer.press(" ")
  await viewer.press("0")
  const bar = seekBar(viewer)!
  const timeAt = (column: number) => (column / (bar.width - 1)) * 2
  // Its player opens only once the pointer rests, and seeks there at once.
  await viewer.app.mockMouse.moveTo(bar.x + 5, bar.y)
  viewer.clock.advance(79)
  await viewer.app.renderOnce()
  expect(viewer.find("media-seek-preview")).toBeUndefined()
  viewer.clock.advance(1)
  await viewer.until(() => seekPreview(viewer)?.ready === true)
  const preview = seekPreview(viewer)!
  expect(preview.audio).toBe(false)
  expect(preview.currentTime).toBeCloseTo(timeAt(5), 1)

  // Swept along the bar, the same player seeks to where the pointer rests.
  for (const column of [10, 20, 30]) await viewer.app.mockMouse.moveTo(bar.x + column, bar.y)
  viewer.clock.advance(120)
  expect(preview.currentTime).toBeCloseTo(timeAt(30), 1)
  expect(seekPreview(viewer)).toBe(preview)
  expect(player.currentTime).toBe(0)
  await viewer.app.mockMouse.moveTo(bar.x + 30, bar.y - 2)
  expect(seekPreview(viewer)).toBeUndefined()
})

test("a scrub pauses the video, moves the playhead with the pointer, hides the preview, and lands and plays on release", async () => {
  await using viewer = await renderViewer()
  const player = await openVideo(viewer)
  const bar = seekBar(viewer)!
  const end = bar.width - 1
  const preview = () => viewer.find("media-seek-preview")!
  await viewer.app.mockMouse.moveTo(bar.x + 5, bar.y)
  viewer.clock.advance(80)
  await viewer.until(() => seekPreview(viewer)?.ready === true)

  await viewer.app.mockMouse.pressDown(bar.x + 5, bar.y)
  expect(player.paused).toBe(true)
  for (const column of [10, 20, end]) await viewer.app.mockMouse.moveTo(bar.x + column, bar.y)
  await viewer.app.renderOnce()
  // The playhead and time follow the pointer ahead of the throttled seeks. The main player shows the frame, so the
  // preview hides.
  expect(bar.plainText.indexOf("●")).toBe(end)
  expect(viewer.frame()).toMatch(/0:02 +━*● +0:02/)
  expect(preview().visible).toBe(false)

  await viewer.app.mockMouse.moveTo(bar.x + 25, bar.y)
  await viewer.app.mockMouse.release(bar.x + 25, bar.y)
  expect(player.currentTime).toBeCloseTo((25 / end) * 2, 1)
  expect(player.playing).toBe(true)
  // Still over the bar, the preview shows again once it has caught up, not with the frame from before the scrub.
  expect(preview().visible).toBe(false)
  viewer.clock.advance(1_000)
  expect(preview().visible).toBe(true)

  // A scrub that ends where the preview already shows leaves it showing.
  await viewer.app.mockMouse.pressDown(bar.x + 25, bar.y)
  await viewer.app.mockMouse.release(bar.x + 25, bar.y)
  expect(preview().visible).toBe(true)
})

test("the filmstrip shows videos as cards instead of opening players, and opens the one clicked", async () => {
  await using viewer = await renderViewer()
  viewer.media().openViewer([video("first"), video("second", { path: longVideoFixture }), image("image")], 0)
  await viewer.until(() => viewer.videos("media-viewer-stage")[0]?.playing === true)
  const filmstrip = viewer.find("media-viewer-filmstrip")!
  expect(viewer.videos("media-viewer-filmstrip")).toHaveLength(0)
  expect(descendants(filmstrip).filter((node) => node instanceof ImageRenderable)).toHaveLength(1)
  // A card shows a duration once a player has read it: the first's now, the second's after it has been open.
  const cards = () =>
    descendants(filmstrip)
      .filter((node) => node instanceof TextRenderable)
      .map((node) => node.plainText)
  expect(cards()).toEqual(["▶", "0:02", "first.mp4", "▶", "second.mp4", "image.png"])

  const second = filmstrip.getChildren()[1]!
  await viewer.app.mockMouse.click(second.x + 1, second.y + 1)
  await viewer.until(() => cards().includes("0:04"))
})

/** The media host with a renderer on a clock that moves only when the test advances it. */
async function renderViewer(view: () => JSX.Element = () => null) {
  const clock = new ManualClock()
  return Object.assign(await renderMedia(view, false, clock), { clock })
}

/** Opens the viewer at a video after an image and waits for it to play. */
async function openVideo(viewer: Viewer) {
  viewer.media().openViewer([image("image"), video("clip")], 1)
  await viewer.until(() => viewer.videos("media-viewer-stage")[0]?.playing === true && seekBar(viewer) !== undefined)
  return viewer.videos("media-viewer-stage")[0]!
}

function picture(viewer: Viewer) {
  return descendants(viewer.find("media-viewer-stage")!).find((node) => node instanceof ImageRenderable)!
}

function seekPreview(viewer: Viewer) {
  return viewer.find("media-seek-preview") && viewer.videos("media-seek-preview")[0]
}

function seekBar(viewer: Viewer) {
  return descendants(viewer.find("media-viewer")!).find(
    (node): node is TextRenderable => node instanceof TextRenderable && node.plainText.includes("●"),
  )
}
