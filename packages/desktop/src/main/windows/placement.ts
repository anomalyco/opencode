import type { Rectangle } from "electron"

export type WindowPoint = { readonly x: number; readonly y: number }

// Chrome drops the tab under the pointer, a little in from the window's left edge.
const OFFSET_X = 120

const OFFSET_Y = 16

/**
 * Places a torn-off tab's window so the pointer lands on its tab strip, kept inside the display the tab was dropped
 * on. A window larger than that display shrinks to it.
 */
export function placeWindow(size: { readonly width: number; readonly height: number }, at: WindowPoint, workArea: Rectangle) {
  const width = Math.min(size.width, workArea.width)
  const height = Math.min(size.height, workArea.height)

  return {
    x: clamp(at.x - OFFSET_X, workArea.x, workArea.x + workArea.width - width),
    y: clamp(at.y - OFFSET_Y, workArea.y, workArea.y + workArea.height - height),
    width,
    height,
  }
}

function clamp(value: number, min: number, max: number) {
  return Math.min(Math.max(value, min), Math.max(min, max))
}
