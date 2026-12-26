import type { CliRenderer, KeyEvent, PasteEvent } from "@opentui/core"
import { onCleanup } from "solid-js"

/** How long the keyboard must be quiet before a prompt that appeared under typing takes keys. */
export const TYPING_HOLD_MS = 750

const typed = new WeakMap<CliRenderer, number>()

/** Records a key typed into a composer, so a prompt that replaces it right after can tell. */
export function markTyped(renderer: CliRenderer) {
  typed.set(renderer, renderer.clock.now())
}

/**
 * A permission or question prompt replaces the composer while the user may still be typing, and its keys (letters,
 * Enter) would then choose an option, even "Always allow". When the composer had a key within `TYPING_HOLD_MS`, the
 * prompt ignores unmodified keys and pastes until the keyboard has been quiet that long. Shortcuts with ctrl, alt or
 * super still work.
 */
export function holdTypedInput(renderer: CliRenderer) {
  const clock = renderer.clock
  const last = typed.get(renderer)
  if (last === undefined || clock.now() - last > TYPING_HOLD_MS) return
  const hold = (event: KeyEvent | PasteEvent) => {
    event.preventDefault()
    event.stopPropagation()
    clock.clearTimeout(timer)
    timer = clock.setTimeout(release, TYPING_HOLD_MS)
  }
  const holdKey = (event: KeyEvent) => {
    if (event.ctrl || event.meta || event.super) return
    hold(event)
  }
  const release = () => {
    clock.clearTimeout(timer)
    renderer.keyInput.off("keypress", holdKey)
    renderer.keyInput.off("paste", hold)
  }
  let timer = clock.setTimeout(release, TYPING_HOLD_MS)
  renderer.keyInput.prependListener("keypress", holdKey)
  renderer.keyInput.prependListener("paste", hold)
  onCleanup(release)
}
