// Renders public/product-videos/heroes/ai-landscape-{light,dark}.webp (1920×1200) and
// public/product-videos/card-loops/ai.webp (1064×1330) directly from the `#region docs` slice of
// packages/ai/examples/basics/text.ts, matching sdk-landscape-*.webp and card-loops/sdk.webp's
// editor framing, studio backdrop (#161616 light, #1e1e1e dark), and OpenCode syntax palette.
import { createHash } from "node:crypto"
import path from "node:path"
import { chromium } from "playwright-core"
import sharp from "sharp"

const root = path.resolve(import.meta.dir, "..")
const repo = path.resolve(root, "../..")
const examplePath = path.join(repo, "packages/ai/examples/basics/text.ts")

function extractRegion(source: string, id: string) {
  const lines = source.split("\n")
  const marker = /^\s*\/\/ #(?:region|endregion)\b/
  const parts: string[] = []
  for (let i = 0; i < lines.length; i++) {
    if (lines[i].trim() !== `// #region ${id}`) continue
    const end = lines.findIndex((line, at) => {
      if (at <= i) return false
      const m = /^\s*\/\/ #endregion(?:\s+(\S+))?\s*$/.exec(line)
      return m !== null && (m[1] === undefined || m[1] === id)
    })
    if (end === -1) throw new Error(`Region ${id} has no #endregion`)
    const slice = lines.slice(i + 1, end).filter((l) => !marker.test(l))
    const indent = Math.min(...slice.filter((l) => l.trim() !== "").map((l) => /^ */.exec(l)![0].length))
    parts.push(slice.map((l) => l.slice(indent)).join("\n").trimEnd())
  }
  if (!parts.length) throw new Error(`Region ${id} not found`)
  return parts.join("\n\n")
}

const keywords = new Set(["const", "let", "var", "await", "async", "import", "from", "export", "return", "new", "for"])
const tokenPattern =
  /\/\/[^\n]*|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|\b\d+(?:_\d+)*(?:\.\d+)?\b|\b[A-Za-z_$][\w$]*(?=\s*\()|\b[A-Za-z_$][\w$]*\b/g

function escapeHtml(text: string) {
  return text.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;")
}

function highlightLine(line: string, cursorAtEnd = false) {
  let out = ""
  let pos = 0
  for (const m of line.matchAll(tokenPattern)) {
    const start = m.index ?? 0
    if (start > pos) out += `<span class="p">${escapeHtml(line.slice(pos, start))}</span>`
    const val = m[0]
    const next = line[start + val.length]
    const cls = val.startsWith("//")
      ? "c"
      : val.startsWith('"') || val.startsWith("'")
        ? "s"
        : /^\d/.test(val)
          ? "o"
          : keywords.has(val)
            ? "k"
            : next === "("
              ? "f"
              : "i"
    out += `<span class="${cls}">${escapeHtml(val)}</span>`
    pos = start + val.length
  }
  if (pos < line.length) out += `<span class="p">${escapeHtml(line.slice(pos))}</span>`
  if (cursorAtEnd) out += `<span class="cursor"></span>`
  return out || "&nbsp;"
}

const code = extractRegion(await Bun.file(examplePath).text(), "docs")
const lines = code.split("\n")

const sharedCss = `
  * { box-sizing: border-box; margin: 0; padding: 0; }
  body {
    width: 100vw;
    height: 100vh;
    display: grid;
    place-items: center;
    font-family: "IBM Plex Mono", "SF Mono", Menlo, Monaco, monospace;
    -webkit-font-smoothing: antialiased;
  }
  .k { color: #9d7cd8; }
  .f { color: #fab283; }
  .s { color: #7fd88f; }
  .o { color: #56b6c2; }
  .c { color: #808080; }
  .i { color: #eeeeee; }
  .p { color: #d4d4d4; }
  .cursor {
    display: inline-block;
    width: 0.6ch;
    height: 1.05em;
    vertical-align: -0.14em;
    margin-left: 2px;
    background: #eeeeee;
  }
`

function heroHtml(backdrop: string) {
  const rows = lines
    .map(
      (line, idx) =>
        `<div class="row"><span class="ln">${idx + 1}</span><span class="src">${highlightLine(line, idx === lines.length - 1)}</span></div>`,
    )
    .join("")
  return `<!doctype html><html><head><style>
    ${sharedCss}
    body { background: ${backdrop}; }
    .window {
      width: 1410px;
      height: 770px;
      background: #0a0a0a;
      border: 1px solid rgba(255, 255, 255, 0.08);
      box-shadow: 0 32px 80px rgba(0, 0, 0, 0.55);
      display: flex;
      flex-direction: column;
      overflow: hidden;
    }
    .tabbar {
      display: flex;
      align-items: center;
      height: 66px;
      padding: 0 28px 0 88px;
      background: #0d0d0d;
      font-size: 32px;
      font-weight: 600;
      letter-spacing: -0.01em;
    }
    .tab {
      background: #1a1a1a;
      color: #f4f4f4;
      padding: 12px 28px;
      height: 100%;
      display: flex;
      align-items: center;
    }
    .dir {
      color: #6f6f6f;
      font-weight: 400;
      margin-left: 24px;
    }
    .code {
      flex: 1;
      padding: 28px 44px;
      display: flex;
      flex-direction: column;
      justify-content: center;
      gap: 4px;
      font-size: 34px;
      line-height: 1.48;
      white-space: pre;
    }
    .row {
      display: flex;
      align-items: baseline;
    }
    .ln {
      width: 56px;
      margin-right: 32px;
      text-align: right;
      color: #555555;
      user-select: none;
      flex-shrink: 0;
    }
  </style></head><body>
    <div class="window">
      <div class="tabbar"><span class="tab">ask.ts</span><span class="dir">~/app</span></div>
      <div class="code">${rows}</div>
    </div>
  </body></html>`
}

// Card still (4:5 portrait, 1064x1330): first 5 non-empty lines of the same synced example, huge and centered like card-loops/sdk.webp
const cardLines = [
  lines[0], // import { ai } from "@opencode/ai"
  lines[1], // import { openai } from "@opencode/ai/providers"
  "",
  lines[3], // const model = openai().model("gpt-4.1-mini")
  "",
  ...lines.slice(5, 9), // const answer = await ai.text({ ... })
]

function cardHtml() {
  const rows = cardLines
    .map(
      (line, idx) =>
        `<div class="row">${highlightLine(line, idx === cardLines.length - 1)}</div>`,
    )
    .join("")
  return `<!doctype html><html><head><style>
    ${sharedCss}
    body { background: #161616; }
    .code {
      width: 920px;
      font-size: 29px;
      line-height: 1.6;
      white-space: pre;
    }
  </style></head><body><div class="code">${rows}</div></body></html>`
}

const candidates = [
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  "/Applications/Chromium.app/Contents/MacOS/Chromium",
]
let executablePath
for (const c of candidates) {
  if (await Bun.file(c).exists()) {
    executablePath = c
    break
  }
}

const browser = await chromium.launch({ headless: true, ...(executablePath ? { executablePath } : {}) })
try {
  for (const [theme, bg] of [
    ["light", "#161616"],
    ["dark", "#1e1e1e"],
  ] as const) {
    const page = await browser.newPage({ viewport: { width: 1920, height: 1200 }, deviceScaleFactor: 1 })
    await page.setContent(heroHtml(bg))
    const png = await page.screenshot({ type: "png" })
    const out = path.join(root, `public/product-videos/heroes/ai-landscape-${theme}.webp`)
    await sharp(png).webp({ quality: 92 }).toFile(out)
    await page.close()
  }
  const cardPage = await browser.newPage({ viewport: { width: 1064, height: 1330 }, deviceScaleFactor: 1 })
  await cardPage.setContent(cardHtml())
  const cardPng = await cardPage.screenshot({ type: "png" })
  await sharp(cardPng).webp({ quality: 92 }).toFile(path.join(root, "public/product-videos/card-loops/ai.webp"))
  await cardPage.close()
} finally {
  await browser.close()
}
const stamp = {
  source: "packages/ai/examples/basics/text.ts",
  region: "docs",
  sha256: createHash("sha256").update(code).digest("hex").slice(0, 16),
}
await Bun.write(path.join(root, "src/component/site/ai-stills.json"), JSON.stringify(stamp, null, 2) + "\n")
console.log("rendered ai hero and card stills", stamp.sha256)