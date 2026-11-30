import type { Platform } from "@/runtime/platform/platform"

export type ScreenPoint = { readonly x: number; readonly y: number }

// How far past the strip the pointer must be before a drag tears its tab off, so a reorder that wanders a little
// still reorders.
const LEAVING_LEEWAY = 24

type StripRect = { readonly left: number; readonly top: number; readonly right: number; readonly bottom: number }

/**
 * The screen point (DIP) a tab dropped at this pointer position becomes a window at, or undefined while the pointer
 * still counts as inside the strip. Like Chrome, pulling a tab out of the strip — into the page below a horizontal
 * strip, or to the right of a vertical one — tears it off, as does dropping it outside the window.
 */
export function tabTearOffPoint(input: {
  readonly clientX: number
  readonly clientY: number
  readonly strip: StripRect
  readonly orientation: "horizontal" | "vertical"
  readonly viewport: { readonly width: number; readonly height: number }
  readonly window: ScreenPoint
}): ScreenPoint | undefined {
  const { clientX, clientY, strip, orientation, viewport } = input

  if (clientX < 0 || clientY < 0 || clientX > viewport.width || clientY > viewport.height)
    return { x: input.window.x + clientX, y: input.window.y + clientY }

  const leaving =
    orientation === "horizontal" ? clientY > strip.bottom + LEAVING_LEEWAY : clientX > strip.right + LEAVING_LEEWAY

  if (!leaving) return

  return { x: input.window.x + clientX, y: input.window.y + clientY }
}

/**
 * Opens the tab's route in a window at `at`, reporting whether one opened. A tab whose route the desktop cannot open
 * stays where it is, so nothing is lost when the platform has no tear-off.
 */
export async function openTornOffTab(input: {
  readonly url: string
  readonly at: ScreenPoint
  readonly platform: Pick<Platform, "tearOffTab">
}) {
  const open = input.platform.tearOffTab

  if (!open) return false

  try {
    return await open(input.url, input.at)
  } catch {
    return false
  }
}
