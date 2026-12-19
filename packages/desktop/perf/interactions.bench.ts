// Headed interactive workloads against the real desktop binary via `native("opencode-rune")`.
// Works on any signed release or dev artifact without `--features frame-profile`, measuring real
// OS presents (`ui.cpu`, `frames.dropped.pct`, `frames.interval.p95`, `interaction.p95`,
// `memory.app.host`, `cpu.wakes`). For headless `--features frame-profile` stage breakdowns, run
// `perf/interactions-headless.bench.ts`.
//
//   strobe bench perf/interactions.bench.ts --base exe:<old>/opencode-desktop.exe --head exe:<new>/opencode-desktop.exe
//   strobe bench perf/interactions.bench.ts --head exe:<exe> --check --filter scroll-busy
import { bench, native } from "@hona/strobe"

import { defaultBusyFixturePath, ensureBusyFixture } from "./busy-fixture"

const busyFixture = ensureBusyFixture(defaultBusyFixturePath())
const TYPING_SAMPLE =
  "Can you also check the reconnect jitter and explain what the retry loop does when the server pauses?"

const INTERACTIVE_METRICS = [
  "ui.cpu",
  "frames.dropped.pct",
  "frames.interval.p95",
  "interaction.p95",
  "memory.app.host",
  "cpu.wakes",
  "cpu.work",
]

export default bench({
  targets: {
    desktop: native("opencode-rune", {
      name: "OpenCode (Rune), busy fixture",
      output: true,
      viewport: { width: 1280, height: 820 },
      args: ["--fixture", busyFixture, "--scene", "session"],
      env: {
        OPENCODE_RUNE_HOLD_UPDATER_DORMANT: "1",
        RUNE_PERF_WARN: "0",
      },
    }),
  },
  async setup(ctx) {
    await ctx.waitForLine(/launch-mark input\.ready\b/, { in: "output", since: "launch", timeout: 30_000 })
    await ctx.page.idle()
  },
  cases: {
    "scroll-busy": {
      primary: "ui.cpu",
      metrics: INTERACTIVE_METRICS.filter((m) => m !== "ui.cpu"),
      run: async ({ page, phase }) => {
        await page.move(700, 360)
        await phase("up", () => page.scroll([700, 360], { by: -2400, speed: 3200 }))
        await page.wheel([700, 360], { dy: -600 })
        await page.wait(250)
        await phase("down", () => page.scroll([700, 360], { by: 1600, speed: 2800 }))
        await page.move(1260, 360)
        await page.wait(150)
        await phase("bottom", () => page.scroll([700, 360], { by: 2000, speed: 4000 }))
      },
      reset: async ({ page }) => {
        await page.scroll([700, 360], { by: 8000, speed: 6000 })
        await page.move(700, 300)
        await page.idle()
      },
    },
    "type-composer": {
      primary: "interaction.p95",
      metrics: INTERACTIVE_METRICS.filter((m) => m !== "interaction.p95"),
      run: async ({ page }) => {
        await page.click("prompt")
        await page.type("", TYPING_SAMPLE, { delay: 30 })
        await page.press("ControlOrMeta+z")
        await page.press("ControlOrMeta+Shift+z")
        await page.press("ControlOrMeta+a")
        await page.press("Backspace")
        await page.type("", "First line of pasted note.", { delay: 25 })
        await page.press("Shift+Enter")
        await page.type("", "Second line verifying wrap.", { delay: 25 })
      },
      reset: async ({ page }) => {
        await page.click("prompt")
        await page.press("ControlOrMeta+a")
        await page.press("Backspace")
        await page.idle()
      },
    },
    "toggle-right-pane-empty": {
      primary: "ui.cpu",
      metrics: INTERACTIVE_METRICS.filter((m) => m !== "ui.cpu"),
      run: async ({ page, phase }) => {
        // Right pane starts closed with 0 tabs open; cover the full ~600 ms open/close spring
        // plus frame-1 click latency twice per run.
        await page.hover("side-toggle")
        for (let i = 0; i < 2; i++) {
          await phase("open", async () => {
            await page.click("side-toggle", { until: "frame" })
            await page.wait(700)
          })
          await phase("close", async () => {
            await page.click("side-toggle", { until: "frame" })
            await page.wait(700)
          })
        }
      },
      reset: async ({ page }) => {
        const handle = await page.query("side-resize").catch(() => [])
        if (handle.length > 0) {
          await page.click("side-toggle", { until: "frame" })
          await page.wait(700)
        }
        await page.idle()
      },
    },
    "resize-pane": {
      primary: "ui.cpu",
      metrics: INTERACTIVE_METRICS.filter((m) => m !== "ui.cpu" && m !== "interaction.p95"),
      run: async ({ page }) => {
        await page.click("side-toggle", { until: "side-resize" })
        await page.drag("side-resize", [[-120, 0], [120, 0], [0, 0]], { duration: 450 })
        await page.drag("sidebar-resize", [[70, 0], [-70, 0], [0, 0]], { duration: 400 })
        await page.click("side-toggle")
      },
      reset: async ({ page }) => {
        const handle = await page.query("side-resize").catch(() => [])
        if (handle.length > 0) await page.click("side-toggle")
        await page.idle()
      },
    },
    "open-modals": {
      primary: "ui.cpu",
      metrics: INTERACTIVE_METRICS.filter((m) => m !== "ui.cpu"),
      run: async ({ page }) => {
        await page.press("ControlOrMeta+k")
        await page.type("", "settings", { delay: 35 })
        await page.press("Escape")

        await page.press("ControlOrMeta+,")
        await page.wait(120)
        await page.press("Escape")

        await page.click("prompt")
        await page.type("", "/mcp", { delay: 35 })
        await page.press("Enter")
        await page.wait(120)
        await page.press("Escape")

        await page.press("ControlOrMeta+f")
        await page.type("", "reconnect", { delay: 35 })
        await page.press("Escape")
      },
      reset: async ({ page }) => {
        await page.press("Escape")
        await page.press("Escape")
        await page.click("prompt")
        await page.press("ControlOrMeta+a")
        await page.press("Backspace")
        await page.idle()
      },
    },
    "change-model": {
      primary: "interaction.p95",
      metrics: INTERACTIVE_METRICS.filter((m) => m !== "interaction.p95"),
      run: async ({ page }) => {
        await page.click("model")
        await page.type("", "open", { delay: 40 })
        await page.press("ArrowDown")
        await page.press("Enter")

        await page.click("model")
        await page.type("", "opus", { delay: 40 })
        await page.press("Enter")
      },
      reset: async ({ page }) => {
        await page.press("Escape")
        await page.idle()
      },
    },
    "tab-switch": {
      primary: "interaction.p95",
      hero: true,
      metrics: INTERACTIVE_METRICS.filter((m) => m !== "interaction.p95"),
      run: async ({ page }) => {
        for (let i = 0; i < 3; i++) {
          await page.press("ControlOrMeta+2", { until: "frame" })
          await page.wait(120)
          await page.press("ControlOrMeta+3", { until: "frame" })
          await page.wait(120)
          await page.press("ControlOrMeta+1", { until: "frame" })
          await page.wait(120)
        }
      },
      reset: async ({ page }) => {
        await page.press("ControlOrMeta+1")
        await page.idle()
      },
    },
    "idle-active": {
      primary: "cpu.wakes",
      metrics: ["ui.cpu", "cpu.work", "memory.app.host", "frames.dropped.pct"],
      run: async ({ page }) => {
        // 360 frames at 120 fps with zero input.
        await page.wait(3000)
      },
    },
  },
})
