import type { Surface } from "@opencode/core/experimental/surface"
import type { Browser } from "playwright-core"

const html = `<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'"><title>Surface Test Board</title>
<style>
*{box-sizing:border-box}body{margin:0;min-height:100vh;padding:24px;background:linear-gradient(145deg,#0b1120,#172033 55%,#0f172a);color:#e2e8f0;font:15px/1.45 ui-sans-serif,system-ui,sans-serif}
.shell{max-width:1040px;margin:0 auto;display:grid;gap:16px}header{display:flex;align-items:center;justify-content:space-between;gap:16px;flex-wrap:wrap}h1{margin:0;font-size:24px;letter-spacing:-.03em}.sub{color:#94a3b8;font-size:13px}
#agent{display:flex;align-items:center;gap:8px;padding:8px 12px;border-radius:999px;border:1px solid #166534;background:#052e16;color:#86efac;font-size:12px;font-weight:700;letter-spacing:.06em}#agent::before{content:"";width:8px;height:8px;border-radius:50%;background:#22c55e}body.paused #agent{border-color:#92400e;background:#451a03;color:#fcd34d}body.paused #agent::before{background:#f59e0b}
.grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(240px,100%),1fr));gap:16px}.card{background:#eef2ff0d;border:1px solid #ffffff1a;border-radius:18px;padding:18px;box-shadow:0 18px 40px #00000033}.label{color:#94a3b8;font-size:12px;font-weight:700;letter-spacing:.08em;text-transform:uppercase;margin-bottom:12px}.big{font-size:52px;font-weight:800;line-height:1;letter-spacing:-.05em;color:#f8fafc;margin:4px 0 16px}
button{width:100%;padding:12px 16px;border:0;border-radius:12px;background:#38bdf8;color:#082f49;font:inherit;font-weight:700;cursor:pointer}button:hover{background:#7dd3fc}button:active{transform:translateY(1px)}input{width:100%;padding:12px 14px;border-radius:12px;border:1px solid #475569;background:#0f172a;color:#f8fafc;font:inherit;outline:none}input:focus{border-color:#38bdf8;box-shadow:0 0 0 3px #38bdf833}.preview{margin:12px 0 0;min-height:22px;color:#bae6fd;word-break:break-word}
.scroll{height:176px;overflow:auto;border:1px solid #334155;border-radius:12px;background:#0b1220;padding:6px;outline:none}.scroll:focus{border-color:#38bdf8;box-shadow:0 0 0 3px #38bdf833}.row{display:flex;justify-content:space-between;padding:10px 12px;border-bottom:1px solid #ffffff0d;color:#cbd5e1}.row:last-child{border-bottom:0}.row b{color:#7dd3fc}.meta{display:flex;justify-content:space-between;gap:12px;flex-wrap:wrap;color:#94a3b8;font-size:13px}.meta b{color:#e2e8f0}
</style></head><body><div class="shell">
<header><div><h1>Surface Test Board</h1><div class="sub">Local interactive target · click, type, scroll, resize</div></div><div id="agent"><span id="agent-text">AGENT RUNNING</span></div></header>
<div class="grid">
<section class="card"><div class="label">Click counter</div><div class="big" id="count">0</div><button id="counter" type="button">Add a click</button></section>
<section class="card"><div class="label">Keyboard field</div><input id="note" placeholder="Type a note…" autocomplete="off" aria-label="Note"><p class="preview" id="preview">Typed text appears here.</p></section>
</div>
<section class="card"><div class="label">Scroll area</div><div class="scroll" id="scroll" tabindex="0"><div id="rows"></div></div><div class="meta"><span>Scroll position: <b id="scroll-value">0</b>px</span><span>Wheel or focus + Arrow keys</span></div></section>
<footer class="meta"><span>Visible viewport: <b id="viewport"></b></span><span>Offline demo · use sample text only</span></footer>
</div>
<script>
const count = document.querySelector("#count"), note = document.querySelector("#note"), preview = document.querySelector("#preview"), scroll = document.querySelector("#scroll"), viewport = document.querySelector("#viewport"), agent = document.querySelector("#agent-text"), rows = document.querySelector("#rows")
let clicks = 0
// A simulated agent with both observation and mutation behind the same gate.
setInterval(() => {
 if (document.body.classList.contains("paused")) return
 agent.textContent = "AGENT · " + count.textContent + " CLICKS"
}, 500)
document.querySelector("#counter").onclick = () => { clicks += 1; count.textContent = String(clicks) }
note.oninput = () => { preview.textContent = note.value || "Typed text appears here." }
rows.innerHTML = Array.from({ length: 12 }, (_, i) => '<div class="row"><span>Signal card ' + String(i + 1).padStart(2, "0") + '</span><b>' + (i % 3 === 0 ? "ready" : i % 3 === 1 ? "active" : "idle") + '</b></div>').join("")
scroll.onscroll = () => { document.querySelector("#scroll-value").textContent = String(Math.round(scroll.scrollTop)) }
const updateSize = () => { viewport.textContent = innerWidth + " × " + innerHeight }
addEventListener("resize", updateSize); updateSize()
function setAgentPaused(paused) { document.body.classList.toggle("paused", paused); agent.textContent = paused ? "AGENT PAUSED" : "AGENT RUNNING" }
</script></body></html>`

export async function tab(browser: Browser): Promise<Surface.Provider> {
  const context = await browser.newContext({ viewport: { width: 1280, height: 800 }, deviceScaleFactor: 1 })
  await context.route(/^(https?|wss?):/, (route) => route.abort())
  const page = await context.newPage()
  await page.goto(`data:text/html;charset=utf-8,${encodeURIComponent(html)}`)
  await context.setOffline(true)
  const cdp = await context.newCDPSession(page)
  const flags = { pointer: true, wheel: true, keyboard: true, resize: true, clipboard: false, touch: false, ime: false }
  const special = new Set(["Backspace", "Enter", "Tab", "ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", "Escape"])
  let held = false
  let viewport = { width: 1280, height: 800 }
  return {
    capabilities: { ...flags, control_isolation: "surface" },
    async frame() {
      const { data } = await cdp.send("Page.captureScreenshot", { format: "webp", quality: 100 })
      return Buffer.from(data, "base64")
    },
    async input(event, active) {
      if (!active()) return
      if (event.kind === "keyboard") {
        if ([...event.key].length === 1 && !/\p{C}/u.test(event.key)) await page.keyboard.insertText(event.key)
        else if (special.has(event.key)) await page.keyboard.press(event.key)
        return
      }
      if (event.kind === "resize") {
        await page.setViewportSize({ width: event.width, height: event.height })
        viewport = { width: event.width, height: event.height }
        return
      }
      const x = event.x * (viewport.width - 1)
      const y = event.y * (viewport.height - 1)
      if (event.kind === "wheel") {
        await cdp.send("Input.dispatchMouseEvent", { type: "mouseWheel", x, y, deltaX: event.dx, deltaY: event.dy })
        return
      }
      await page.mouse.move(x, y)
      if (!active() || event.action === "move") return
      if (event.action === "click") return page.mouse.click(x, y)
      held = event.action === "down"
      if (held) await page.mouse.down()
      else await page.mouse.up()
    },
    async discard() {
      await page.goto("about:blank")
      await page.goto(
        `data:text/html;charset=utf-8,${encodeURIComponent(html.replace("<body>", '<body class="paused">'))}`,
      )
      await page.evaluate("setAgentPaused(true)")
    },
    async reset() {
      if (held) await page.mouse.up()
      held = false
    },
    async blackout(paused) {
      await page.evaluate(`setAgentPaused(${paused})`)
    },
  }
}
