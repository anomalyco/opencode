/** @jsxImportSource @opentui/solid */
import { BoxRenderable, type Renderable } from "@opentui/core"
import { ManualClock } from "@opentui/core/testing"
import { expect, test } from "bun:test"
import FastCheck from "fast-check"
import { createSignal } from "solid-js"
import { MediaStrip, stripTiles } from "../../src/component/media/strip"
import { posterTime } from "../../src/component/media/tile"
import { image, longVideoFixture, renderMedia, video } from "../fixture/media"

const kinds = FastCheck.array(FastCheck.constantFrom("image", "video"), { maxLength: 12 })
const heights = FastCheck.integer({ min: 1, max: 10 })
// Tiles with nothing to show, so none opens a player.
const blank = (kinds: ("image" | "video")[]) =>
  kinds.map((kind, i) => video(`${i}`, { kind, mime: `${kind}/webm`, name: "-", path: undefined }))
// Tiles and the one-cell gaps between them.
const row = (widths: number[]) => widths.reduce((sum, width) => sum + width + 1, -1)
const inside = (box: Renderable, at: { x: number; y: number }) =>
  at.x >= box.x && at.x < box.x + box.width && at.y >= box.y && at.y < box.y + box.height
const cell = (box: Renderable, x: number, y: number) => ({ x: box.x + (x % box.width), y: box.y + (y % box.height) })

test("a strip shows every tile when all fit, else the most that fit beside +N more, and at least one", () =>
  FastCheck.assert(
    // The width is short of the tiles' by `cut` cells, most often near where tiles start to hide.
    FastCheck.property(kinds, FastCheck.integer({ min: -3, max: 200 }), heights, (kinds, cut, height) => {
      const items = blank(kinds)
      const natural = items.map((item) => stripTiles([item], Infinity, height)[0]!)
      const width = Math.max(0, row(natural) - cut)
      const shown = stripTiles(items, width, height)
      if (row(natural) <= width) return void expect(shown).toEqual(natural)
      // "+N more" for every item, a cell of padding each side, and its gap. Only a lone tile shrinks, to 4 cells.
      const more = items.length > 1 ? `+${items.length} more`.length + 3 : 0
      expect(shown.length).toBeGreaterThan(0)
      expect(shown.slice(1)).toEqual(natural.slice(1, shown.length))
      if (shown.length > 1 || shown[0]! > 4) expect(row(shown) + more).toBeLessThanOrEqual(width)
      const next = natural.slice(0, shown.length + 1)
      expect(row(next) + (next.length < items.length ? more : 0)).toBeGreaterThan(width)
    }),
    { numRuns: 300 },
  ))

test("a strip accounts for every item, and a left press and release within one tile opens the item it shows", async () => {
  const [strip, setStrip] = createSignal({ items: blank([]), width: 0, height: 1 })
  const opened: number[] = []
  let released = 0
  await using host = await renderMedia(() => (
    <box id="page" width="100%" height="100%" onMouseUp={() => released++}>
      <MediaStrip {...strip()} onOpen={(index) => opened.push(index)} />
      <text>selectable words below the strip</text>
    </box>
  ))
  // Each step moves to a cell of the tile or "+N more" at `aim`, the text at -1, or x, y from 10 on, and acts there.
  const act = FastCheck.constantFrom("move", "press", "right", "release", "click", "select")
  const step = FastCheck.tuple(act, FastCheck.integer({ min: -2, max: 12 }), FastCheck.nat(64), FastCheck.nat(5))
  const size = FastCheck.tuple(FastCheck.integer({ min: 4, max: 48 }), FastCheck.integer({ min: 1, max: 4 }))
  const steps = FastCheck.array(step, { maxLength: 16 })
  await FastCheck.assert(
    FastCheck.asyncProperty(kinds, size, steps, async (kinds, [width, height], steps) => {
      setStrip({ items: blank(kinds), width, height })
      opened.length = 0
      await host.app.renderOnce()
      const [strip, text] = host.find("page")!.getChildren()
      // Empty `For` and `Show` leave placeholders beside the tiles.
      const tiles = strip!.getChildren().filter((node) => node instanceof BoxRenderable)
      const hidden = Number(/\+(\d+) more/.exec(host.frame())?.[1] ?? 0)
      const count = tiles.length - Math.sign(hidden)
      expect(count + hidden).toBe(kinds.length)
      expect(tiles.slice(0, count).map((tile) => tile.width)).toEqual(stripTiles(blank(kinds), width, height))

      let at = { x: 0, y: 0 }
      let held: { button: 0 | 2; x: number; y: number } | undefined
      const expected: number[] = []
      for (const [act, aim, x, y] of [...steps, ["release", 10, 79, 9] as const]) {
        const box = [...tiles, text!].at(act === "select" ? -1 : aim % (tiles.length + 1))
        at = aim < 10 || act === "select" ? cell(box!, x, y) : { x, y }
        await host.app.mockMouse.moveTo(at.x, at.y)
        if (!held && ["press", "right", "click", "select"].includes(act)) {
          held = { button: act === "right" ? 2 : 0, ...at }
          await host.app.mockMouse.pressDown(at.x, at.y, held.button)
        }
        if (!held || !["release", "click"].includes(act)) continue
        const tile = tiles.findIndex((box) => inside(box, held!) && inside(box, at))
        if (held.button === 0 && tile !== -1) expected.push(Math.min(tile, count))
        // A release that ends a text selection reaches the page, which copies it.
        const before = host.app.renderer.getSelection()?.getSelectedText() ? released : Infinity
        await host.app.mockMouse.release(at.x, at.y, held.button)
        expect(released).not.toBe(before)
        held = undefined
      }
      expect(opened).toEqual(expected)
    }),
    { numRuns: 50 },
  )
})

test("only the video tile the pointer has rested on for 300 ms plays, and every other rests paused at its poster", async () => {
  const clock = new ManualClock()
  const items = [...["a", "b", "c", "d", "e"].map((id) => video(id, { path: longVideoFixture })), image("f")]
  const view = () => <MediaStrip items={items} width={60} height={2} onOpen={() => {}} />
  await using host = await renderMedia(view, false, clock)
  // At most four video tiles keep a player, and the rest name their video.
  await host.until(() => host.videos().filter((it) => it.ready).length === 4 && host.frame().includes("▶ e.mp4"))
  const tiles = host.videos().map((player) => player.parent!)
  // A move to a cell of a tile with a player, mostly the first, or off them, or a wait.
  const move = FastCheck.record({ tile: FastCheck.constantFrom(0, 0, 1, 4), x: FastCheck.nat(6), y: FastCheck.nat(1) })
  const op = FastCheck.oneof(move, FastCheck.constantFrom(150, 299, 300))
  await FastCheck.assert(
    FastCheck.asyncProperty(FastCheck.array(op, { minLength: 8, maxLength: 20 }), async (ops) => {
      // Where the pointer is, and since when it rests on the tile under it.
      let [pointer, since] = [{ x: 79, y: 29 }, 0]
      await host.app.mockMouse.moveTo(pointer.x, pointer.y)
      const under = () => tiles.findIndex((box) => inside(box, pointer))
      for (const next of ops) {
        const [before, resting] = [under(), clock.now() - since >= 300]
        if (typeof next === "number") clock.advance(next)
        else {
          pointer = tiles[next.tile] ? cell(tiles[next.tile]!, next.x, next.y) : { x: 70, y: next.y }
          await host.app.mockMouse.moveTo(pointer.x, pointer.y)
          // Each move within a tile waits again until it plays.
          if (!resting || under() !== before) since = clock.now()
        }
        await host.app.renderOnce()
        const active = clock.now() - since >= 300 ? under() : -1
        for (const [index, player] of host.videos().entries()) {
          expect([player.playing, player.audio, player.loop]).toEqual([index === active, false, true])
          if (index !== active) expect(player.currentTime).toBe(posterTime(player.duration))
        }
      }
      // The viewer stops the tile, however long the pointer rests.
      host.media().openViewer([image("image")], 0)
      await host.app.renderOnce()
      clock.advance(300)
      expect([host.media().activeTile(), host.videos().some((player) => player.playing)]).toEqual([undefined, false])
      host.media().closeViewer()
    }),
    { numRuns: 30 },
  )
})
