/** @jsxImportSource @opentui/solid */
import type { Renderable } from "@opentui/core"
import { expect, test } from "bun:test"
import FastCheck from "fast-check"
import { image, longVideoFixture, renderMedia, video } from "../fixture/media"

const inside = (box: Renderable, at: { x: number; y: number }) =>
  at.x >= box.x && at.x < box.x + box.width && at.y >= box.y && at.y < box.y + box.height

test("dragged by its title across resizes, it stays on screen where it was put, and a control clicks only when hit", async () => {
  await using host = await renderMedia(() => null)
  const [screen, mouse] = [host.app.renderer, host.app.mockMouse]
  // A press on a column of the title, a move to x, y, a frame, and a release there; or a resize.
  const drag = FastCheck.record({ column: FastCheck.nat(47), x: FastCheck.nat(119), y: FastCheck.nat(49) })
  const resize = FastCheck.tuple(FastCheck.integer({ min: 10, max: 120 }), FastCheck.integer({ min: 4, max: 50 }))
  await FastCheck.assert(
    FastCheck.asyncProperty(FastCheck.array(FastCheck.oneof(drag, resize), { maxLength: 8 }), async (ops) => {
      // Without a file it opens no player.
      host.media().closeViewer()
      host.media().openPip(video("clip", { path: "/missing/clip.mp4" }))
      host.app.resize(80, 30)
      await host.app.renderOnce()
      const box = host.find("media-pip")!
      // Where the last drag put it, past the screen's edges if dragged past them.
      let put: { x: number; y: number } | undefined
      for (const next of ops) {
        if (Array.isArray(next)) host.app.resize(...next)
        else {
          const title = host.find("media-pip-title")!
          const from = { x: title.x + (next.column % title.width), y: title.y }
          const to = { x: Math.min(next.x, screen.width - 1), y: Math.min(next.y, screen.height - 1) }
          const control = ["expand", "close"].map((id) => host.find(`media-pip-${id}`)!).find((it) => inside(it, from))
          const start = { x: box.x, y: box.y }
          await mouse.pressDown(from.x, from.y)
          await mouse.moveTo(to.x, to.y)
          await host.app.renderOnce()
          await mouse.release(to.x, to.y)
          // A press on a control moves nothing, and clicks it if released over it.
          if (control && inside(control, to)) return expect(host.media().pip()).toBeUndefined()
          if (control) expect([box.x, box.y]).toEqual([start.x, start.y])
          else put = { x: start.x + to.x - from.x, y: start.y + to.y - from.y }
        }
        await host.app.renderOnce()
        const [right, bottom] = [screen.width - box.width, screen.height - box.height]
        expect(box.x >= 0 && box.y >= 0 && box.x <= right && box.y <= bottom && !host.media().viewer()).toBe(true)
        if (put)
          expect([box.x, box.y]).toEqual([Math.max(0, Math.min(right, put.x)), Math.max(0, Math.min(bottom, put.y))])
      }
    }),
    { numRuns: 30 },
  )
})

test("picture-in-picture plays as last set but not under the viewer, and keeps its sound, to and from the viewer", async () => {
  await using host = await renderMedia(() => null)
  const [media, keymap, clip] = [host.media(), host.keymap(), video("clip", { path: longVideoFixture })]
  const ready = (id: string, wanted: boolean) => !wanted || (host.find(id) && host.videos(id)[0]?.ready) === true
  const state = (id: string) => host.videos(id).map((it) => [it.playing, it.muted, it.volume, it.loop])[0]
  const sound = FastCheck.record({ muted: FastCheck.boolean(), volume: FastCheck.constantFrom(0.2, 1) })
  // Each step picks one of the operations that apply.
  const picks = FastCheck.array(FastCheck.nat(99), { minLength: 4, maxLength: 12 })
  await FastCheck.assert(
    FastCheck.asyncProperty(sound, picks, async (sound, picks) => {
      media.closeViewer()
      media.closePip()
      // Whether the PiP plays once open and out from under the viewer, and what the viewer shows.
      let pip: boolean | undefined
      let viewer: { video: boolean; playing: boolean } | undefined
      for (const pick of picks) {
        const can = {
          open: pip === undefined,
          toggle: pip !== undefined && !viewer,
          expand: pip !== undefined && !viewer,
          // Expanded before it is ready, it plays in the viewer if it was to play.
          flash: pip === undefined && !viewer,
          close: pip !== undefined,
          viewer: !viewer,
          shut: viewer !== undefined,
          space: viewer?.video === true,
          p: viewer?.video === true,
          // A form taking the keys moves a playing video to picture-in-picture, and otherwise closes the viewer.
          form: viewer !== undefined,
        }
        const choices = Object.keys(can).filter((name) => can[name as keyof typeof can])
        const next = choices[pick % choices.length]
        if (next === "open" || next === "flash") media.openPip(clip, { ...sound, loop: true, playing: pick < 50 })
        if (next === "toggle" || next === "close") keymap.dispatch(`media.pip.${next}`)
        if (next === "expand" || next === "flash") keymap.dispatch("media.pip.expand")
        if (next === "viewer") media.openViewer([image("image")], 0)
        if (next === "shut") media.closeViewer()
        if (next === "space" || next === "p") await host.press(next === "p" ? "p" : " ")
        const pop = next === "form" ? keymap.mode.push("form") : undefined
        await host.app.renderOnce()
        pop?.()
        if (next === "open") pip = pick < 50
        if (next === "toggle") pip = !pip
        if (next === "close") pip = undefined
        if (next === "expand" || next === "flash")
          [pip, viewer] = [undefined, { video: true, playing: pip ?? pick < 50 }]
        if (next === "viewer") viewer = { video: false, playing: false }
        if (next === "space") viewer!.playing = !viewer!.playing
        if (next === "p" || (next === "form" && viewer!.video && viewer!.playing)) pip = viewer!.playing
        if (next === "shut" || next === "p" || next === "form") viewer = undefined
        await host.until(() => ready("media-pip", pip !== undefined) && ready("media-viewer-stage", !!viewer?.video))
        expect([media.pip() !== undefined, media.viewer() !== undefined]).toEqual([pip !== undefined, !!viewer])
        if (pip !== undefined) expect(state("media-pip")).toEqual([pip && !viewer, sound.muted, sound.volume, true])
        if (viewer?.video)
          expect(state("media-viewer-stage")).toEqual([viewer.playing, sound.muted, sound.volume, true])
      }
    }),
    { numRuns: 15 },
  )
})
