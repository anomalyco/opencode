import { describe, expect, test } from "bun:test"
import { placeWindow } from "./placement"

const workArea = { x: 0, y: 0, width: 1440, height: 900 }

describe("place window", () => {
  test("puts the tab strip under the pointer, then keeps the window on the display", () => {
    const tall = { x: 0, y: 0, width: 1440, height: 1200 }

    expect(placeWindow({ width: 1280, height: 800 }, { x: 600, y: 200 }, tall)).toEqual({
      x: 160,
      y: 184,
      width: 1280,
      height: 800,
    })
  })

  test("keeps a window whose default size overflows the display inside it", () => {
    expect(placeWindow({ width: 1280, height: 800 }, { x: -40, y: -40 }, workArea)).toEqual({
      x: 0,
      y: 0,
      width: 1280,
      height: 800,
    })
    expect(placeWindow({ width: 1280, height: 800 }, { x: 1430, y: 890 }, workArea)).toEqual({
      x: 160,
      y: 100,
      width: 1280,
      height: 800,
    })
  })

  test("shrinks a window larger than the display it was dropped on", () => {
    expect(
      placeWindow({ width: 1280, height: 800 }, { x: 10, y: 10 }, { x: 0, y: 0, width: 1024, height: 700 }),
    ).toEqual({ x: 0, y: 0, width: 1024, height: 700 })
  })

  test("keeps a window on a second display's work area", () => {
    const secondary = { x: 1440, y: 100, width: 1280, height: 900 }

    expect(placeWindow({ width: 1280, height: 800 }, { x: 1500, y: 300 }, secondary)).toEqual({
      x: 1440,
      y: 200,
      width: 1280,
      height: 800,
    })
  })
})
