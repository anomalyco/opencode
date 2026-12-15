import { chromium } from "playwright-core"
import assert from "node:assert/strict"
import { Surface } from "@opencode/core/experimental/surface"
import { Effect } from "effect"
import { listen } from "../../src/handlers/experimental/surface"
import { canvas } from "./canvas"
import { tab } from "./tab"
import { randomUUID } from "node:crypto"

const browser = await chromium.launch({ headless: true, executablePath: process.env.BROWSER_EXECUTABLE })
try {
  const board = await tab(browser)
  const registry = new Surface.Registry()
  registry.register("tab", "Tab", board)
  registry.register("canvas", "Canvas", canvas())
  const viewer = await Bun.file(import.meta.dir + "/viewer.html").text()
  const password = randomUUID()
  const target = browser.contexts()[0].pages()[0]
  await Effect.runPromise(
    Effect.scoped(
      Effect.gen(function* () {
        const url = yield* listen(registry, password, { host: "127.0.0.1", port: 0, viewer })
        yield* Effect.promise(async () => {
          for (const id of ["tab", "canvas"]) {
            const page = await browser.newPage()
            page.setDefaultTimeout(4000)
            await page.goto(url)
            await page.fill("#secret", password)
            await page.click("#list")
            await page.selectOption("#offers", id)
            await page.click("#watch")
            await page.click("#take")
            await page.getByText("You have control").waitFor()
            const screen = page.locator("canvas")
            const rect = await screen.boundingBox()
            assert(rect)
            const click = (x: number, y: number) => page.mouse.click(rect.x + x * rect.width, rect.y + y * rect.height)
            if (id === "tab") {
              const center = async (selector: string) => {
                const box = await target.locator(selector).boundingBox()
                assert(box)
                await click((box.x + box.width / 2) / 1280, (box.y + box.height / 2) / 800)
              }
              await center("#counter")
              await target.locator("#count").filter({ hasText: "1" }).waitFor()
              await center("#note")
              await page.keyboard.type("Hello")
              await target.waitForFunction(() => document.querySelector("input")?.value === "Hello")
              await center("#scroll")
              await page.mouse.wheel(0, 100)
              await target.waitForFunction(() => Number(document.querySelector("#scroll")?.scrollTop) > 0)
              await page.click("#resize")
              await target.waitForFunction(() => innerWidth === 800)
              await page.waitForFunction(() => document.querySelector("canvas")?.width === 800)
              await target.locator("body.paused").waitFor()
            } else {
              const before = await screen.screenshot()
              await click(0.2, 0.4)
              await page.waitForFunction(
                () => document.querySelector("canvas")?.getContext("2d")?.getImageData(160, 208, 1, 1).data[0] === 253,
              )
              assert(!before.equals(await screen.screenshot()))
            }
            await page.click("#release")
            await page.getByText("Watching").waitFor()
            assert.equal(await target.locator("body.paused").count(), 0)
            console.log(id, "passed")
            await page.close()
          }
        })
      }),
    ),
  )
} finally {
  await browser.close()
}
