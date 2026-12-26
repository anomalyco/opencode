import type { KeyEvent } from "@opentui/core"

// Terminals with the kitty keyboard protocol report numpad Enter as `kpenter`, a distinct key
// name from the main `return` key. The keymap normalizes `kpenter` to `return` inside
// Keymap.Provider; raw `useKeyboard` handlers that can run outside it check both names here.
export function isEnter(event: KeyEvent) {
  return event.name === "return" || event.name === "kpenter"
}
