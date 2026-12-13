import { expect, test } from "bun:test"
import { layoutMediaBento, mediaBentoCrop, mediaBentoFits } from "./media-bento"

const width = 700

test.each([
  ["one landscape file", [16 / 9], "single"],
  ["a landscape and a portrait", [4 / 3, 0.75], "pair"],
  ["two squares", [1, 1], "pair"],
  ["two wide files", [3, 3], "stack"],
  ["a landscape hero with two portraits", [16 / 9, 0.75, 0.75], "hero-top"],
  ["a portrait hero with two landscapes", [0.75, 16 / 9, 16 / 9], "hero-leading"],
  ["six mixed files", [16 / 9, 1, 0.75, 4 / 3, 1, 16 / 9], "rows"],
] as const)("arranges %s as %s", (_, ratios, arrangement) => {
  expect(layoutMediaBento(ratios, width).arrangement).toBe(arrangement)
})

test("a lone file keeps its shape, and a tall one stands narrower at the lone height", () => {
  expect(layoutMediaBento([2], width).frames).toEqual([{ x: 0, y: 0, width, height: 350 }])
  expect(layoutMediaBento([0.5], width).frames).toEqual([{ x: 0, y: 0, width: 180, height: 360 }])
  // Only a little narrower than the width: it fills it and crops gently.
  expect(layoutMediaBento([1.7], width).frames).toEqual([{ x: 0, y: 0, width, height: 360 }])
})

test.each([
  [[1, 1]],
  [[3, 3]],
  [[16 / 9, 0.75, 0.75]],
  [[0.75, 16 / 9, 16 / 9]],
  [[1, 1, 1, 1]],
  [[16 / 9, 1, 0.75, 4 / 3, 1, 16 / 9]],
  [[0.3, 6, 1, 1, 2, 0.5, 1.2]],
  [[NaN, 0, -1]],
])("tiles of %j fill the width without overlapping or running too tall", (ratios) => {
  const bento = layoutMediaBento(ratios, width)

  expect(bento.frames).toHaveLength(ratios.length)
  expect(bento.height).toBeLessThanOrEqual(Math.min(width * 1.2, 600) + 1e-6)
  expect(Math.max(...bento.frames.map((frame) => frame.x + frame.width))).toBeCloseTo(width, 6)

  bento.frames.forEach((frame, index) => {
    expect(frame.x).toBeGreaterThanOrEqual(0)
    expect(frame.width).toBeGreaterThan(0)
    expect(frame.height).toBeGreaterThan(0)

    bento.frames.slice(index + 1).forEach((other) => {
      const apart =
        frame.x + frame.width <= other.x + 1e-6 ||
        other.x + other.width <= frame.x + 1e-6 ||
        frame.y + frame.height <= other.y + 1e-6 ||
        other.y + other.height <= frame.y + 1e-6

      expect(apart).toBe(true)
    })
  })
})

test("the same ratios and width always give the same bento, and nothing gives none", () => {
  expect(layoutMediaBento([1, 2, 0.5], width)).toEqual(layoutMediaBento([1, 2, 0.5], width))
  expect(layoutMediaBento([], width).frames).toEqual([])
  expect(layoutMediaBento([1, 1], 0).frames).toEqual([])
})

test("a tile that would cut away too much shows its file whole", () => {
  expect(mediaBentoCrop({ width: 200, height: 100 }, 2)).toBe(0)
  expect(mediaBentoCrop({ width: 100, height: 100 }, 2)).toBe(0.5)
  expect(mediaBentoFits({ width: 100, height: 100 }, 2)).toBe(true)
  expect(mediaBentoFits({ width: 180, height: 100 }, 2)).toBe(false)
  expect(mediaBentoFits({ width: 100, height: 100 }, 12)).toBe(true)
})
