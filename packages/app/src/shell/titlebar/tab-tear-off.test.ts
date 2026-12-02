import { describe, expect, test } from "bun:test"
import { openTornOffTab, tabTearOffPoint, type ScreenPoint } from "./tab-tear-off"

const strip = { left: 300, top: 0, right: 1200, bottom: 44 }

const viewport = { width: 1440, height: 900 }

const windowOrigin = { x: 100, y: 50 }

function point(overrides: Partial<Parameters<typeof tabTearOffPoint>[0]>) {
  return tabTearOffPoint({
    clientX: 500,
    clientY: 20,
    strip,
    orientation: "horizontal",
    viewport,
    window: windowOrigin,
    ...overrides,
  })
}

describe("tab tear-off point", () => {
  test("a pointer inside a horizontal strip keeps the drag a reorder", () => {
    expect(point({})).toBeUndefined()
    expect(point({ clientY: strip.bottom + 10 })).toBeUndefined()
  })

  test("pulling a tab down into the page tears it off at the pointer's screen position", () => {
    expect(point({ clientX: 400, clientY: strip.bottom + 30 })).toEqual({ x: 500, y: 124 })
  })

  test("dropping outside the window tears it off, even level with the strip", () => {
    expect(point({ clientX: viewport.width + 20, clientY: 20 })).toEqual({ x: viewport.width + 120, y: 70 })
    expect(point({ clientY: -30 })).toEqual({ x: 600, y: 20 })
  })

  test("a vertical strip tears off to the right and keeps dragging down as a reorder", () => {
    const vertical = { clientX: 100, clientY: 400, orientation: "vertical" as const }

    expect(point(vertical)).toBeUndefined()
    expect(point({ ...vertical, clientX: strip.right + 10 })).toBeUndefined()
    expect(point({ ...vertical, clientX: strip.right + 30 })).toEqual({ x: strip.right + 130, y: 450 })
    expect(point({ ...vertical, clientY: 950 })).toEqual({ x: 200, y: 1000 })
  })
})

describe("open torn off tab", () => {
  const at: ScreenPoint = { x: 300, y: 120 }
  const url = "/server/bG9jYWw/session/ses_1"

  test("opens the tab's route in a window at the screen point", async () => {
    const opened: Array<{ url: string; at: ScreenPoint }> = []

    const done = openTornOffTab({
      url,
      at,
      platform: {
        tearOffTab: async (target, point) => {
          opened.push({ url: target, at: point })

          return true
        },
      },
    })

    expect(await done).toBe(true)
    expect(opened).toEqual([{ url, at }])
  })

  test("reports no window when the platform has none, or when it fails", async () => {
    expect(await openTornOffTab({ url, at, platform: {} })).toBe(false)
    expect(
      await openTornOffTab({
        url,
        at,
        platform: { tearOffTab: () => Promise.reject(new Error("no window")) },
      }),
    ).toBe(false)
  })
})
