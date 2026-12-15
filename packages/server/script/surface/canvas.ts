import type { Surface } from "@opencode/core/experimental/surface"
import sharp from "sharp"

// A server-side drawing surface without a browser, window system or event injection.
export function canvas(): Surface.Provider {
  let x = 0.5
  let y = 0.5
  let hue = false
  let paused = false
  return {
    capabilities: {
      control_isolation: "surface",
      pointer: true,
      keyboard: false,
      wheel: false,
      clipboard: false,
      resize: false,
      touch: false,
      ime: false,
    },
    blackout(value) {
      paused = value
    },
    async input(event, active) {
      if (!active() || event.kind !== "pointer") return
      x = event.x
      y = event.y
      if (event.action === "click" || event.action === "down") hue = !hue
    },
    async discard() {
      x = 0.5
      y = 0.5
      hue = false
    },
    async frame() {
      return sharp(
        Buffer.from(`<svg xmlns="http://www.w3.org/2000/svg" width="800" height="520">
   <rect width="800" height="520" fill="#142023"/>
   <path d="M0 ${y * 520}H800 M${x * 800} 0V520" stroke="#406463"/>
   <circle cx="${x * 800}" cy="${y * 520}" r="36" fill="${hue ? "#fda389" : "#66dcca"}"/>
   <text x="32" y="48" font-family="sans-serif" font-size="21" fill="white">${paused ? "Move the point · Tap to change color" : "Take control to draw"}</text></svg>`),
      )
        .webp({ lossless: true })
        .toBuffer()
    },
  }
}
