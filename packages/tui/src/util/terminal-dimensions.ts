import type { CliRenderer } from "@opentui/core"
import { useRenderer } from "@opentui/solid"
import { createSignal, type Accessor } from "solid-js"

const shared = new WeakMap<CliRenderer, Accessor<{ width: number; height: number }>>()

// OpenTUI's useTerminalDimensions adds one renderer resize listener per call. With a session, its prompt, a dialog
// and a toast mounted, those pass the renderer's listener budget and Node prints MaxListenersExceededWarning over the
// TUI. Every caller shares one listener per renderer instead.
export function useTerminalDimensions() {
  const renderer = useRenderer()
  const existing = shared.get(renderer)
  if (existing) return existing
  const [dimensions, setDimensions] = createSignal({ width: renderer.width, height: renderer.height })
  renderer.on("resize", (width: number, height: number) => setDimensions({ width, height }))
  shared.set(renderer, dimensions)
  return dimensions
}
