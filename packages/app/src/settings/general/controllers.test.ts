import { describe, expect, test, vi } from "bun:test"
import { createRoot } from "solid-js"
import { createCompactionOptions, createShellOptions, createSoundPreviewController } from "./behavior"

describe("settings controllers", () => {
  test("normalizes shell names and preserves an unavailable configured shell", () => {
    expect(
      createShellOptions({
        shells: [
          { path: "/bin/bash", name: "bash", acceptable: true },
          { path: "/opt/bash", name: "bash", acceptable: false },
          { path: "/bin/zsh", name: "zsh", acceptable: true },
        ],
        current: "fish",
      }),
    ).toEqual([
      { id: "auto", value: "", name: "", terminalOnly: false },
      { id: "/bin/bash", value: "/bin/bash", name: "/bin/bash", terminalOnly: false },
      { id: "/opt/bash", value: "/opt/bash", name: "/opt/bash", terminalOnly: true },
      { id: "/bin/zsh", value: "zsh", name: "zsh", terminalOnly: false },
      { id: "fish", value: "fish", name: "fish", terminalOnly: false },
    ])
  })

  test("offers a configured compaction buffer the list does not name, once", () => {
    const listed = [null, "50%", "40%", "30%", "25%", "20%", "15%", "10%", "5%"]
    const values = (current: string | number | null) => createCompactionOptions(current).map((option) => option.value)

    expect(values(null)).toEqual(listed)
    expect(values("20%")).toEqual(listed)
    expect(values("12.5%")).toEqual([...listed, "12.5%"])
    expect(values(20000)).toEqual([...listed, 20000])
  })

  test("debounces previews and stops owned audio on disposal", async () => {
    vi.useFakeTimers()

    try {
      const played: string[] = []
      const stopped: string[] = []

      const owned = createRoot((dispose) => ({
        dispose,
        preview: createSoundPreviewController(async (id) => {
          played.push(id ?? "")

          return () => stopped.push(id ?? "")
        }),
      }))

      owned.preview.play("first")
      vi.advanceTimersByTime(99)
      expect(played).toEqual([])

      owned.preview.play("second")
      vi.advanceTimersByTime(100)
      await Promise.resolve()
      expect(played).toEqual(["second"])

      owned.dispose()
      expect(stopped).toEqual(["second"])
    } finally {
      vi.useRealTimers()
    }
  })
})
