import type { Locator, Page } from "@playwright/test"
import { expect, sourceURL, test } from "../../lab/playwright/test"

const png = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a4ioAAAAASUVORK5CYII=",
  "base64",
)

// A tenth of a second of 8 kHz silence: audio the browser can decode, as a gallery only keeps files that load.
const wav = (() => {
  const samples = 800
  const header = Buffer.alloc(44)
  header.write("RIFF", 0)
  header.writeUInt32LE(36 + samples, 4)
  header.write("WAVEfmt ", 8)
  header.writeUInt32LE(16, 16)
  header.writeUInt16LE(1, 20)
  header.writeUInt16LE(1, 22)
  header.writeUInt32LE(8000, 24)
  header.writeUInt32LE(8000, 28)
  header.writeUInt16LE(1, 32)
  header.writeUInt16LE(8, 34)
  header.write("data", 36)
  header.writeUInt32LE(samples, 40)

  return Buffer.concat([header, Buffer.alloc(samples, 128)])
})()

const fixture = sourceURL(new URL("./markdown.fixture.tsx", import.meta.url))

test.beforeEach(async ({ mount }) => {
  const root = await mount("components-markdown--complete-response")
  await expect(root.locator('[data-component="markdown"]')).toHaveAttribute("data-markdown-ready", "")
})

test("renders small completed Markdown immediately without skipping sanitization", async ({ page }) => {
  const result = await page.evaluate(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({
      text: '**Small response**\n\n<img src="missing" onerror="alert(1)"><script>alert(2)</script>',
    })
    const markdown = document.querySelector('[data-testid="markdown-fixture"] [data-component="markdown"]')!

    return {
      ready: markdown.hasAttribute("data-markdown-ready"),
      bold: markdown.querySelector("strong")?.textContent,
      unsafe: markdown.querySelectorAll("script, [onerror]").length,
    }
  }, fixture)

  expect(result).toEqual({ ready: true, bold: "Small response", unsafe: 0 })
  const harness = page.getByTestId("markdown-fixture")
  await harness.getByLabel("Markdown text").fill("```ts\nconst value = 42\n```")
  await expect(harness.locator('[data-component="markdown"]')).toHaveAttribute("data-markdown-ready", "")
  await expect(harness.locator("pre code")).toHaveText("const value = 42")
  await expect(harness.locator("pre.highlights")).toBeVisible()
})

test("keeps Chinese punctuation inside bold when a reply finishes streaming", async ({ page }) => {
  const text = "**这是重点。**后面接文字"
  await page.evaluate(
    async ({ fixture, text }) => {
      const { mountMarkdown, preloadMarkdown } = await import(fixture)
      await preloadMarkdown(text, "markdown-test")
      await mountMarkdown({ text: "**这是重点。", streaming: true, cached: true, dialect: "cjk-strong" })
    },
    { fixture, text },
  )

  const harness = page.getByTestId("markdown-fixture")
  const markdown = harness.locator('[data-component="markdown"]')
  await harness.getByLabel("Markdown text").fill(text)
  await expect(markdown.locator("strong")).toHaveText("这是重点。")
  await expect(markdown).toHaveText("这是重点。后面接文字")

  await harness.getByLabel("Streaming").uncheck()
  await expect(markdown).not.toHaveAttribute("data-streaming", "")
  await expect(markdown).toHaveAttribute("data-markdown-ready", "")
  await expect(markdown.locator("strong")).toHaveText("这是重点。")
  await expect(markdown).toHaveText("这是重点。后面接文字")
})

test("keeps Markdown text selectable inside a container that disables selection", async ({ page }) => {
  await page.evaluate(async (fixture) => {
    document.body.style.userSelect = "none"
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({ text: "Selectable answer text" })
  }, fixture)

  await page.getByTestId("markdown-fixture").getByText("Selectable answer text").click({ clickCount: 3 })
  expect(await page.evaluate(() => getSelection()?.toString().trim())).toBe("Selectable answer text")
})

test("sanitizes raw HTML while preserving supported Markdown markup", async ({ page }) => {
  const result = await page.evaluate(async (fixture) => {
    const { sanitizeMarkdown } = await import(fixture)

    return [
      "<p><strong>Safe</strong> <em>formatting</em> <code>const x = 1</code></p>",
      '<script>alert(1)</script><style>body { display: none }</style><img src="safe.png" onerror="alert(2)"><a href="java&#x73;cript:alert(3)">unsafe</a>',
      '<a href="https://example.com" target="_blank" rel="nofollow">external</a><a href="/local">local</a>',
      '<form id="location" name="document"><input name="cookie"></form>',
      "<math><mrow><mi>x</mi><mo>+</mo><mn>1</mn></mrow></math>",
      '<svg viewBox="0 0 10 10"><path d="M0 0L10 10" onload="alert(4)"></path><script>alert(5)</script></svg>',
    ].map(sanitizeMarkdown)
  }, fixture)

  expect(result).toEqual([
    "<p><strong>Safe</strong> <em>formatting</em> <code>const x = 1</code></p>",
    '<img data-local-image="safe.png"><a data-app-link="javascript:alert(3)">unsafe</a>',
    '<a href="https://example.com" target="_blank" rel="nofollow noopener noreferrer" class="external-link">external</a><a data-local-link="/local" role="link" tabindex="0">local</a>',
    '',
    '<math data-markdown-contain=""><mrow data-markdown-contain=""><mi data-markdown-contain="">x</mi><mo data-markdown-contain="">+</mo><mn data-markdown-contain="">1</mn></mrow></math>',
    '<svg viewBox="0 0 10 10" data-markdown-contain=""><path d="M0 0L10 10" data-markdown-contain=""></path></svg>',
  ])
})

test("authored HTML cannot supply application behavior attributes", async ({ page }) => {
  const result = await page.evaluate(async (fixture) => {
    const { sanitizeMarkdown } = await import(fixture)
    const names = ["data-owns-keyboard", "data-owns-escape", "data-prevent-autofocus", "data-floating-overlay", "data-app-link", "data-local-link", "data-local-image", "data-slot", "data-component", "data-future-marker", "aria-owns", "aria-controls", "aria-modal", "aria-hidden", "role", "class", "tabindex", "contenteditable", "draggable", "inert", "hidden", "popover", "autofocus", "slot", "part", "exportparts", "for", "form", "formaction", "command", "commandfor", "accesskey"]
    const box = document.createElement("div")
    box.innerHTML = sanitizeMarkdown(`<a href="#sample" id="sample" name="legacy" ${names.map(n => `${n}="fixture"`).join(" ")}>sample</a><label for="sample">label</label>`)
    const a = box.querySelector("a")!

    return { retained: names.filter(n => a.hasAttribute(n)), id: a.id, name: a.name, labelFor: box.querySelector("label")?.htmlFor, custom: sanitizeMarkdown('<a is="fixture-link">custom label</a>') }
  }, fixture)

  expect(result).toEqual({ retained: [], id: "user-content-sample", name: "user-content-legacy", labelFor: undefined, custom: "custom label" })
})

test("limits authored presentation to text and keeps application link hit areas inline", async ({ page }) => {
  const result = await page.evaluate(async (fixture) => {
    const { sanitizeMarkdown } = await import(fixture)
    const fragment = document.createElement("template")
    fragment.innerHTML = sanitizeMarkdown([
      '<p style="position:relative;transform:scale(2);pointer-events:none;color:teal;text-align:center">sample</p>',
      '<span popover="manual">sample</span><button commandfor="unused" command="close" popovertarget="unused">sample</button><dialog>sample</dialog>',
      '<a href="obsidian:fixture" style="font-weight:bold"><strong>Label</strong></a>',
      '<a href="mailto:fixture@example.invalid"><div>Block label</div></a>',
    ].join(""))
    const anchors = [...fragment.content.querySelectorAll("a")]

    return {
      style: fragment.content.querySelector("p")?.style.cssText,
      active: fragment.content.querySelectorAll("[popover], [commandfor], [command], [popovertarget], dialog").length,
      links: anchors.map(a => [a.dataset.appLink, a.hasAttribute("href"), a.hasAttribute("style"), a.textContent]),
    }
  }, fixture)

  expect(result).toEqual({ style: "color: teal; text-align: center;", active: 0, links: [["obsidian:fixture", false, false, "Label"], [undefined, false, false, "Block label"]] })
})

test("restores layout from the math renderer, never from markup claiming to be KaTeX", async ({ page }) => {
  await page.evaluate(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({ text: 'Real: $\\frac{x}{y}$.\n\n<span id="0123456789abcdef0123456789abcdef" class="katex" data-markdown-renderer="math" style="position:relative;top:2px">Authored</span>' })
  }, fixture)
  const md = page.getByTestId("markdown-fixture").locator('[data-component="markdown"]')
  await expect(md.locator('.katex-html [style*="top:"]')).not.toHaveCount(0)
  await expect(md.locator('.katex-html').getByText("x", { exact: true })).toBeVisible()
  const authored = md.getByText("Authored", { exact: true })
  await expect(authored).not.toHaveAttribute("style")
  await expect(authored).not.toHaveAttribute("data-markdown-renderer")
  await expect(authored).toHaveAttribute("data-markdown-contain", "")
})

test("renders task-list boxes but never authored form controls or embedded documents", async ({ page }) => {
  await page.evaluate(async url => {
    const { mountMarkdown } = await import(url)
    await mountMarkdown({ text: '- [x] Complete\n- [ ] Pending\n\n<form><button>Sample label</button><input type="checkbox" checked disabled></form>\n\n<figure><figcaption>Caption</figcaption></figure>' })
  }, fixture)
  const md = page.getByTestId("markdown-fixture").locator('[data-component="markdown"]')
  await expect(md.getByText("Sample label")).toBeVisible()
  await expect(md.locator("form,button")).toHaveCount(0)
  await expect(md.locator("input")).toHaveCount(2)
  await expect(md.locator('li input[disabled][checked]')).toHaveCount(1)
  await expect(md.locator('li input[disabled]:not([checked])')).toHaveCount(1)
  await expect(md.locator("figcaption")).toHaveText("Caption")
  // A submitted form would navigate the window to its own address and reload the app.
  await page.evaluate(() => Object.assign(window, { notReloaded: true }))
  await md.getByText("Sample label").click()
  await page.evaluate(() => new Promise((resolve) => setTimeout(resolve, 100)))
  expect(await page.evaluate(() => "notReloaded" in window)).toBe(true)
})

test("keeps the document markup models write", async ({ page }) => {
  await page.evaluate(async (url) => {
    const { mountMarkdown } = await import(url)
    await mountMarkdown({
      text: [
        "<details open><summary>Summary</summary>Press <kbd>Enter</kbd>: H<sub>2</sub>O, x<sup>2</sup>, <mark>marked</mark>, <abbr title=\"HyperText\">HTML</abbr><br>next</details>",
        "<center>Centred</center>\n\n<hr>\n\n<figure><img width=\"64\" alt=\"Figure\" src=\"https://example.invalid/figure.png\"><figcaption>Caption</figcaption></figure>",
        "<div align=\"center\"><span style=\"color:teal\">Teal</span></div>",
        "<table><caption>Rows</caption><thead><tr><th>A</th></tr></thead><tbody><tr><td>1</td></tr></tbody><tfoot><tr><td>Sum</td></tr></tfoot></table>",
      ].join("\n\n"),
    })
  }, fixture)
  const md = page.getByTestId("markdown-fixture").locator('[data-component="markdown"]')
  await expect(md.locator("details[open] > summary")).toHaveText("Summary")

  for (const tag of ["kbd", "sub", "sup", "mark", "abbr[title]", "br", "hr", "center", "figure", "figcaption", "img[width]", "caption", "thead", "tbody", "tfoot", "div[align]"])
    await expect(md.locator(tag), tag).toHaveCount(1)
  await expect(md.getByText("Teal", { exact: true })).toHaveCSS("color", "rgb(0, 128, 128)")
})

// What chat rendered before its allow-list: text-level, legacy and sectioning tags, and their harmless attributes.
test("keeps the text-level, legacy and sectioning markup chat rendered before", async ({ page }) => {
  await page.evaluate(async (url) => {
    const { mountMarkdown } = await import(url)
    await mountMarkdown({
      text: [
        '<p><u>under</u> <ins datetime="2026-01-01" cite="https://example.invalid/why">inserted</ins> <cite>Work</cite> <q cite="https://example.invalid/q">quoted</q> <var>n</var> <samp>out</samp> <dfn>term</dfn> <time datetime="2026-01-01">New year</time> <data value="7">seven</data> <bdi>isolated</bdi> <bdo dir="rtl">override</bdo> long<wbr>word <ruby>漢<rp>(</rp><rt>kan</rt><rp>)</rp></ruby></p>',
        '<p><acronym title="Hypertext">HTML</acronym> <big>big</big> <tt>mono</tt> <strike>struck</strike> <nobr>no break</nobr> <font color="teal">font</font></p>',
        '<section><header>Header</header><article>Article</article><aside>Aside</aside><nav>Nav</nav><main>Main</main><search>Search</search><address>Address</address><footer>Footer</footer></section>',
      ].join("\n\n"),
    })
  }, fixture)
  const md = page.getByTestId("markdown-fixture").locator('[data-component="markdown"]')

  for (const tag of ["u", "ins[datetime][cite]", "cite", "q[cite]", "var", "samp", "dfn", "time[datetime]", "data[value]", "bdi", 'bdo[dir="rtl"]', "wbr", "ruby", "rt", "rp", "acronym[title]", "big", "tt", "strike", "nobr", "font[color]", "section", "header", "article", "aside", "nav", "main", "search", "address", "footer"])
    await expect(md.locator(tag).first(), tag).toBeAttached()
  await expect(md.getByText("font", { exact: true })).toHaveCSS("color", "rgb(0, 128, 128)")
})

// Media renders as it did before the allow-list, sized and painted inside its message.
test("keeps video and audio inside their message", async ({ page }) => {
  await page.route("https://example.invalid/**", (route) => route.fulfill({ status: 404, body: "" }))
  await page.evaluate(async (url) => {
    const { mountMarkdown } = await import(url)
    await mountMarkdown({
      text: '<video controls width="5000" height="3000" poster="https://example.invalid/poster.png" onplay="alert(1)"><source src="https://example.invalid/clip.mp4" type="video/mp4"><track kind="captions" src="https://example.invalid/clip.vtt" srclang="en" label="English"></video>\n\n<audio controls loop src="https://example.invalid/clip.mp3" style="position:fixed;inset:0"></audio>',
    })
  }, fixture)
  const md = page.getByTestId("markdown-fixture").locator('[data-component="markdown"]')
  const video = md.locator("video[controls]")
  await expect(video).toHaveAttribute("width", "2048")
  await expect(video).not.toHaveAttribute("onplay")
  await expect(md.locator('video > source[type="video/mp4"]')).toHaveAttribute("src", "https://example.invalid/clip.mp4")
  await expect(md.locator('video > track[kind="captions"]')).toHaveAttribute("srclang", "en")
  await expect(md.locator("audio[controls][loop]")).not.toHaveAttribute("style")
  await expect(md).toHaveCSS("contain", "paint")

  const fits = await md.evaluate((root) => {
    const bounds = root.getBoundingClientRect()

    return Array.from(root.querySelectorAll("video, audio")).map((node) => {
      const box = node.getBoundingClientRect()

      return box.left >= bounds.left - 1 && box.right <= bounds.right + 1
    })
  })

  expect(fits).toEqual([true, true])
})

test("keeps safe presentation and labels on inline SVG, images and links", async ({ page }) => {
  const result = await page.evaluate(async (fixture) => {
    const { sanitizeMarkdown } = await import(fixture)
    const box = document.createElement("div")
    box.innerHTML = sanitizeMarkdown([
      '<svg width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" onload="alert(1)">',
      '<path d="M5 12h14" fill="url(#paint)" stroke="#ff0000" opacity="0.5" stroke-dasharray="2 2"></path>',
      '<use href="#paint"></use><image href="https://example.invalid/a.png"></image><foreignObject><p>embedded</p></foreignObject>',
      '<a href="https://example.invalid/"><path d="M0 0"></path></a></svg>',
      '<svg width="99999" height="10%"></svg>',
      '<a href="https://example.invalid/" aria-label="Home" aria-describedby="x">home</a><img alt="" aria-label="Chart" src="https://example.invalid/b.png"><div aria-label="Region">text</div>',
    ].join(""))
    const [icon, large] = box.querySelectorAll("svg")
    const attributes = (node: Element | null) => Object.fromEntries(Array.from(node?.attributes ?? [], (a) => [a.name, a.value]))

    return {
      icon: attributes(icon),
      path: attributes(icon.querySelector("path")),
      children: Array.from(icon.children, (child) => child.localName),
      large: attributes(large),
      link: attributes(box.querySelector("a")),
      image: box.querySelector("img")?.getAttribute("aria-label"),
      region: box.querySelector("div")?.hasAttribute("aria-label"),
    }
  }, fixture)

  expect(result).toEqual({
    icon: { width: "24", height: "24", viewBox: "0 0 24 24", fill: "none", stroke: "currentColor", "stroke-width": "2", "stroke-linecap": "round", "stroke-linejoin": "round", "aria-hidden": "true", "data-markdown-contain": "" },
    path: { d: "M5 12h14", stroke: "#ff0000", opacity: "0.5", "stroke-dasharray": "2 2", "data-markdown-contain": "" },
    children: ["path"],
    large: { width: "2048", height: "10%", "data-markdown-contain": "" },
    link: { href: "https://example.invalid/", "aria-label": "Home" },
    image: "Chart",
    region: false,
  })
})

test("keeps a formula inside an application link label", async ({ page }) => {
  await page.evaluate(async (url) => {
    const { mountMarkdown } = await import(url)
    await mountMarkdown({ text: "[See $x^2$ <b>bold</b>](obsidian://open?file=a)" })
  }, fixture)
  const link = page.getByTestId("markdown-fixture").locator("a[data-app-link]")
  await expect(link).toHaveAttribute("data-app-link", "obsidian://open?file=a")
  await expect(link.locator(".katex")).toHaveCount(1)
  await expect(link.locator("b")).toHaveCount(0)
  await expect(link).toContainText("bold")
})

test("a display formula in an application link label disarms the link", async ({ page }) => {
  await page.evaluate(async (url) => {
    const { mountMarkdown } = await import(url)
    await mountMarkdown({
      text: '<a href="obsidian://open?vault=a">$$\\rule{10em}{10em}$$</a> and <a href="obsidian://open?vault=b">$x^2$</a>',
    })
  }, fixture)
  const md = page.getByTestId("markdown-fixture").locator('[data-component="markdown"]')
  // Armed, the formula's box, up to 10 em high and a line wide, would be the link's hit area.
  await expect(md.locator("a .katex-display")).toHaveCount(1)
  await expect(md.locator("a[data-app-link]")).toHaveCount(1)
  await expect(md.locator("a[data-app-link]")).toHaveAttribute("data-app-link", "obsidian://open?vault=b")
  await expect(md.locator("a[data-app-link] .katex")).toHaveCount(1)
  await expect(md.locator("[data-display]")).toHaveCount(0)
})

test("bounds author-sized math to its own line box", async ({ page }) => {
  await page.evaluate(async (url) => {
    const { mountMarkdown } = await import(url)
    await mountMarkdown({ text: "Before $\\raisebox{-40em}{\\colorbox{red}{\\rule{60em}{30em}}}$ after.\n\nNext paragraph." })
  }, fixture)
  const md = page.getByTestId("markdown-fixture").locator('[data-component="markdown"]')
  await expect(md.locator(".katex")).toHaveCount(1)

  const box = await md.evaluate((root) => ({
    widest: Math.max(...Array.from(root.querySelectorAll(".katex-html *"), (node) => node.getBoundingClientRect().width)),
    em: parseFloat(getComputedStyle(root.querySelector(".katex")!).fontSize),
    overflow: getComputedStyle(root.querySelector(".katex .katex-base")!).overflow,
  }))
  // KaTeX caps every authored size at maxSize (10em, plus the colour box's padding), and each line box clips the ink
  // that offsets and negative margins push out.

  expect(box.widest).toBeLessThan(box.em * 11)
  expect(box.overflow).toBe("clip")
})

test("retains local and download link routing and bounds untrusted application metadata", async ({ page }) => {
  const result = await page.evaluate(async (fixture) => {
    const { sanitizeMarkdown } = await import(fixture)

    return [
      '<a href="file:///C:/workspace/a.ts">file</a>', '<a href="src/a.ts">relative</a>',
      '<a download href="obsidian:fixture">download</a>', '<a href="opencode:fixture">deep link</a>',
      '<a data-app-link="forged">text</a>', '<a href="DaTa:text/plain,test">data</a>',
      `<a href="obsidian:${"a".repeat(2048)}">long</a>`, '<a href="obsidian:a&lt;b">angle</a>',
      '<a download="report" href="mailto:fixture@example.invalid?attach=fixture">mail</a>',
      '<a download href="https://example.invalid/report.csv">web download</a>',
    ].map(html => {
      const parent = document.createElement("div")
      parent.innerHTML = sanitizeMarkdown(html)
      const a = parent.querySelector("a")!

      return [a.dataset.localLink, a.dataset.appLink, a.hasAttribute("href"), a.hasAttribute("download")]
    })
  }, fixture)

  // Only a web link downloads. Another app's address loses `download` and is reviewed like every app link.
  expect(result).toEqual([["C:/workspace/a.ts", undefined, false, false], ["src/a.ts", undefined, false, false],
    [undefined, "obsidian:fixture", false, false], [undefined, "opencode:fixture", false, false], [undefined, undefined, false, false],
    [undefined, "DaTa:text/plain,test", false, false], [undefined, undefined, false, false], [undefined, undefined, false, false],
    [undefined, "mailto:fixture@example.invalid?attach=fixture", true, false], [undefined, undefined, true, true]])
})

test("keeps Markdown sanitization and link protections after Mermaid renders", async ({ page }) => {
  const result = await page.evaluate(async (fixture) => {
    const { renderMermaidSvg, sanitizeMarkdown } = await import(fixture)

    const html =
      '<a href="https://example.com" target="_blank" rel="nofollow">external</a><img src="safe.png" onerror="alert(1)">'

    const before = sanitizeMarkdown(html)
    const renders = []

    for (const source of [
      "flowchart LR\n A[Start] --> B[End]",
      "sequenceDiagram\n Alice->>Bob: Hello",
      '%%{init: {"flowchart": {"htmlLabels": true}}}%%\nflowchart LR\n A["<a href=\'https://example.com\' target=\'_blank\'>External</a>"] --> B[End]\n click A "https://example.com" _blank',
    ]) {
      const svg = await renderMermaidSvg(source)
      const document = new DOMParser().parseFromString(svg, "image/svg+xml")
      renders.push({
        root: document.documentElement.localName,
        text: document.documentElement.textContent,
        unsafe: document.querySelectorAll('script, [onerror], [onload], [href^="javascript:"]').length,
        links: Array.from(document.querySelectorAll("a")).map((link) => ({
          href: link.getAttribute("href"),
          target: link.getAttribute("target"),
          rel: link.getAttribute("rel"),
        })),
        markdown: sanitizeMarkdown(html),
      })
    }

    return {
      before,
      renders,
      invalid: await renderMermaidSvg("not a diagram"),
      afterInvalid: sanitizeMarkdown(html),
    }
  }, fixture)

  expect(result.before).toBe(
    '<a href="https://example.com" target="_blank" rel="nofollow noopener noreferrer" class="external-link">external</a><img data-local-image="safe.png">',
  )
  expect(result.renders).toEqual([
    { root: "svg", text: expect.stringContaining("Start"), unsafe: 0, links: [], markdown: result.before },
    { root: "svg", text: expect.stringContaining("Hello"), unsafe: 0, links: [], markdown: result.before },
    {
      root: "svg",
      text: expect.stringContaining("External"),
      unsafe: 0,
      links: [{ href: "https://example.com/", target: "_blank", rel: "noopener noreferrer" }],
      markdown: result.before,
    },
  ])
  expect(result.invalid).toBeUndefined()
  expect(result.afterInvalid).toBe(result.before)
})

for (const cached of [false, true]) {
  test(`decorates known inline paths before insertion with cached Markdown ${cached}`, async ({ page }) => {
    const initial = await page.evaluate(
      async ({ fixture, cached }) => {
        const { mountMarkdown } = await import(fixture)

        return mountMarkdown({
          text: "`src/file.ts` and `src/file.ts` and `missing.ts` and [`src/file.ts`](https://example.com)",
          cached,
          synchronousFiles: true,
        })
      },
      { fixture, cached },
    )

    expect(initial).toEqual([
      { text: "src/file.ts", kind: "path" },
      { text: "src/file.ts", kind: "path" },
      { text: "missing.ts", kind: null },
      { text: "src/file.ts", kind: null },
    ])
  })
}

test("does not report completed Markdown ready until all inline path checks settle", async ({ page }) => {
  const checks = await page.evaluateHandle(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    const existing = Promise.withResolvers<boolean>()
    const missing = Promise.withResolvers<boolean>()
    const requested: string[] = []
    await mountMarkdown({
      text: "`src/file.ts` and `src/file.ts` and `missing/file.ts`",
      localFileExists: (path: string) => {
        requested.push(path)

        return path === "src/file.ts" ? existing.promise : missing.promise
      },
    })

    return { requested, existing: () => existing.resolve(true), missing: () => missing.reject(new Error("Offline")) }
  }, fixture)

  const markdown = page.getByTestId("markdown-fixture").locator('[data-component="markdown"]')
  await expect(markdown.locator("code")).toHaveCount(3)
  expect(await checks.evaluate((state) => state.requested)).toEqual(["src/file.ts", "missing/file.ts"])
  await expect(markdown).not.toHaveAttribute("data-markdown-ready")
  await checks.evaluate((state) => state.existing())
  await expect(markdown.locator('code[data-inline-code-kind="path"]')).toHaveCount(2)
  await expect(markdown).not.toHaveAttribute("data-markdown-ready")
  await checks.evaluate((state) => state.missing())
  await expect(markdown).toHaveAttribute("data-markdown-ready", "")
  await expect(markdown.getByText("missing/file.ts", { exact: true })).not.toHaveAttribute("data-inline-code-kind")
  await checks.dispose()
})

test("ignores stale inline path results when completed Markdown is replaced", async ({ page }) => {
  const checks = await page.evaluateHandle(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    const first = Promise.withResolvers<boolean>()
    const next = Promise.withResolvers<boolean>()
    const requested: string[] = []
    await mountMarkdown({
      text: "Before `src/file.ts`",
      cached: true,
      localFileExists: (path: string) => {
        requested.push(path)

        return requested.length === 1 ? first.promise : next.promise
      },
    })

    return { requested, first: () => first.resolve(true), next: () => next.resolve(false) }
  }, fixture)

  const harness = page.getByTestId("markdown-fixture")
  const markdown = harness.locator('[data-component="markdown"]')
  await expect(markdown.locator("p")).toHaveText("Before src/file.ts")
  await expect(markdown).not.toHaveAttribute("data-markdown-ready")
  await harness.getByLabel("Markdown text").fill("Replacement `src/file.ts`")
  await expect(markdown.locator("p")).toHaveText("Replacement src/file.ts")
  expect(await checks.evaluate((state) => state.requested)).toEqual(["src/file.ts", "src/file.ts"])
  await checks.evaluate((state) => state.first())
  await expect(markdown).not.toHaveAttribute("data-markdown-ready")
  await checks.evaluate((state) => state.next())
  await expect(markdown).toHaveAttribute("data-markdown-ready", "")
  await expect(markdown.locator('code[data-inline-code-kind="path"]')).toHaveCount(0)
  await checks.dispose()
})

test("keeps streaming Markdown ready while a completed prefix waits for a path check", async ({ page }) => {
  const checks = await page.evaluateHandle(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    const existing = Promise.withResolvers<boolean>()
    const requested: string[] = []
    await mountMarkdown({
      text: "Completed `src/file.ts`.\n\nStreaming **answer**",
      streaming: true,
      localFileExists: (path: string) => {
        requested.push(path)

        return existing.promise
      },
    })

    return { requested, resolve: () => existing.resolve(true) }
  }, fixture)

  const harness = page.getByTestId("markdown-fixture")
  const markdown = harness.locator('[data-component="markdown"]')
  await expect(markdown.locator("strong")).toHaveText("answer")
  await expect(markdown).toHaveAttribute("data-markdown-ready", "")
  expect(await checks.evaluate((state) => state.requested)).toEqual(["src/file.ts"])
  await harness.getByLabel("Streaming").uncheck()
  await expect(markdown).not.toHaveAttribute("data-markdown-ready")
  await checks.evaluate((state) => state.resolve())
  await expect(markdown).toHaveAttribute("data-markdown-ready", "")
  await expect(markdown.locator('code[data-inline-code-kind="path"]')).toHaveText("src/file.ts")
  await checks.dispose()
})

test("mounts cached completed Markdown with sanitized HTML and decorations", async ({ page }) => {
  await page.evaluate(
    async ({ fixture, text }) => {
      const { mountMarkdown } = await import(fixture)
      await mountMarkdown({ text, cached: true })
    },
    {
      fixture,
      text: [
        "# Completed response",
        "`src/file.ts` and `missing.ts` and `https://example.com/docs` and [link](https://example.com)",
        '<img src="missing" onerror="alert(1)"><script>alert(2)</script><a href="javascript:alert(3)">unsafe</a>',
        "```ts\nconst answer = 42\n```",
      ].join("\n\n"),
    },
  )
  const harness = page.getByTestId("markdown-fixture")
  const markdown = harness.locator('[data-component="markdown"]')
  await expect(markdown).toHaveAttribute("data-markdown-ready", "")
  await expect(markdown.getByRole("heading")).toHaveText("Completed response")
  await expect(markdown.locator("script, [onerror], [href^='javascript:']")).toHaveCount(0)
  await expect(markdown.locator('code[data-inline-code-kind="path"]')).toHaveText("src/file.ts")
  await expect(markdown.locator('code[data-inline-code-kind="path"]')).toHaveCSS(
    "color",
    await resolvedColor(page, "--v2-text-text-code-path"),
  )
  await expect(markdown.locator('code[data-inline-code-kind="path"]')).toHaveCSS("background-color", "rgba(0, 0, 0, 0)")
  await expect(markdown.getByRole("link", { name: "https://example.com/docs" })).toHaveAttribute("target", "_blank")
  await expect(markdown.getByRole("link", { name: "https://example.com/docs" })).toHaveAttribute(
    "rel",
    "noopener noreferrer",
  )
  await expect(markdown.locator("pre code")).toContainText("const answer = 42")
  await expect(markdown.getByRole("button", { name: "Copy", exact: true })).toBeVisible()
  await expect(markdown.locator("[data-markdown-word]")).toHaveCount(0)

  await harness.getByLabel("Markdown text").fill("## Replacement\n\n`new/file.ts`")
  await expect(markdown.getByRole("heading")).toHaveText("Replacement")
  await expect(markdown).toHaveAttribute("data-markdown-ready", "")
  await expect(markdown.locator("pre, h1, a")).toHaveCount(0)
  await expect(markdown.locator('code[data-inline-code-kind="path"]')).toHaveText("new/file.ts")
  await harness.getByRole("button", { name: "Toggle Markdown" }).click()
  await expect(markdown).toHaveCount(0)
  await harness.getByRole("button", { name: "Toggle Markdown" }).click()
  await expect(markdown.getByRole("heading")).toHaveText("Replacement")
  await expect(markdown).toHaveAttribute("data-markdown-ready", "")
  await harness.getByLabel("Markdown text").fill("")
  await expect(markdown).toBeEmpty()
  await expect(markdown).toHaveAttribute("data-markdown-ready", "")
})

test("shows a stable GitHub mark without changing link text or other sites", async ({ page }) => {
  await page.evaluate(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({
      text: [
        "[#540](https://github.com/anomalyco/opencode/pull/540)",
        "[GitHub](https://github.com)",
        "[other site](https://example.com/docs)",
        "[lookalike](https://github.com.evil.example/pull/540)",
      ].join(" · "),
      cached: true,
    })
  }, fixture)

  const markdown = page.getByTestId("markdown-fixture").locator('[data-component="markdown"]')
  await expect(markdown).toHaveAttribute("data-markdown-ready", "")
  const github = markdown.getByRole("link", { name: "#540" })
  await expect(github).toHaveAttribute("href", "https://github.com/anomalyco/opencode/pull/540")
  await expect(github).toHaveText("#540")
  const mark = github.locator(".markdown-link-favicon[data-github]")
  expect(await mark.evaluate((icon) => getComputedStyle(icon, "::before").width)).toBe("14px")
  expect(await mark.evaluate((icon) => getComputedStyle(icon, "::before").maskImage)).toContain("data:image/svg+xml")
  await expect(mark.locator("img")).toHaveCount(0)
  await expect(
    markdown.getByRole("link", { name: "GitHub" }).locator(".markdown-link-favicon[data-github]"),
  ).toHaveCount(1)

  for (const name of ["other site", "lookalike"]) {
    await expect(markdown.getByRole("link", { name }).locator(".markdown-link-favicon[data-github]")).toHaveCount(0)
  }
})

for (const mode of ["cached", "streamed"] as const) {
  test(`keeps the whole label of a link that contains inline code (${mode})`, async ({ page }) => {
    await page.evaluate(
      async ({ fixture, mode }) => {
        const { mountMarkdown } = await import(fixture)
        await mountMarkdown({
          text: [
            "Console [removes `providerCost` from managed standard and Go events](https://github.com/anomalyco/opencode/pull/1) **before** [writing them to the log queue](https://github.com/anomalyco/opencode/pull/2).",
            "[`providerCost`](https://github.com/anomalyco/opencode/pull/3) and [`https://example.com/code`](https://example.com/target)",
          ].join("\n\n"),
          cached: mode === "cached",
          streaming: mode === "streamed",
        })
      },
      { fixture, mode },
    )

    const harness = page.getByTestId("markdown-fixture")
    const markdown = harness.locator('[data-component="markdown"]')

    if (mode === "streamed") await harness.getByLabel("Streaming").uncheck()
    await expect(markdown).toHaveAttribute("data-markdown-ready", "")

    const mixed = markdown.getByRole("link", { name: "removes providerCost from managed standard and Go events" })
    await expect(mixed).toHaveAttribute("href", "https://github.com/anomalyco/opencode/pull/1")
    await expect(mixed.locator("code")).toHaveText("providerCost")
    await expect(mixed.locator(".markdown-link-favicon[data-github]")).toHaveCount(1)
    await expect(markdown.getByRole("link", { name: "writing them to the log queue" })).toHaveAttribute(
      "href",
      "https://github.com/anomalyco/opencode/pull/2",
    )
    await expect(markdown.locator("p").first()).toHaveText(
      "Console removes providerCost from managed standard and Go events before writing them to the log queue.",
    )

    const code = markdown.getByRole("link", { name: "providerCost", exact: true })
    await expect(code).toHaveAttribute("href", "https://github.com/anomalyco/opencode/pull/3")
    await expect(code.locator("code")).toHaveText("providerCost")
    await expect(markdown.getByRole("link", { name: "https://example.com/code" })).toHaveAttribute(
      "href",
      "https://example.com/target",
    )
  })
}

for (const theme of ["dark"]) {
  test(`styles inline code inside a link like the link label in ${theme}`, async ({ mount, page }) => {
    await mount("components-markdown--complete-response", { globals: { theme } })
    await expect(page.locator("html")).toHaveClass(new RegExp(theme))
    await page.evaluate(async (fixture) => {
      const { mountMarkdown } = await import(fixture)
      await mountMarkdown({
        text: "[removes `providerCost` from events](https://github.com/anomalyco/opencode/pull/1) and `plainCode`",
        cached: true,
      })
    }, fixture)

    const markdown = page.getByTestId("markdown-fixture").locator('[data-component="markdown"]')
    await expect(markdown).toHaveAttribute("data-markdown-ready", "")
    const link = markdown.getByRole("link", { name: "removes providerCost from events" })
    const code = link.locator("code")

    const style = () =>
      code.evaluate((code) => {
        const style = getComputedStyle(code)

        return {
          color: style.color,
          background: style.backgroundColor,
          padding: style.padding,
          font: style.fontFamily,
        }
      })

    const plain = await markdown.locator("code", { hasText: "plainCode" }).evaluate((code) => {
      const style = getComputedStyle(code)

      return { color: style.color, backgroundColor: style.backgroundColor, fontFamily: style.fontFamily }
    })

    expect(await style()).toEqual({
      color: await resolvedColor(page, "--v2-text-text-accent"),
      background: "rgba(0, 0, 0, 0)",
      padding: "0px",
      font: plain.fontFamily,
    })
    expect(plain.backgroundColor).not.toBe("rgba(0, 0, 0, 0)")
    expect(plain.color).not.toBe(await resolvedColor(page, "--v2-text-text-accent"))

    await link.hover()
    await expect(link).toHaveCSS("text-decoration-line", "underline")
    const hover = await resolvedColor(page, "--v2-text-text-accent-hover")
    await expect.poll(async () => (await style()).color).toBe(hover)
  })
}

test("keeps favicon space stable across loading and failure without fetching private hosts", async ({ page }) => {
  const requested: string[] = []
  let release: () => void = () => undefined
  const loading = new Promise<void>((resolve) => (release = resolve))
  await page.route("https://www.google.com/s2/favicons?**", async (route) => {
    requested.push(route.request().url())

    if (route.request().url().includes("developer.mozilla.org")) await loading

    if (route.request().url().includes("broken.example.org")) return route.abort()
    await route.fulfill({ status: 200, contentType: "image/png", body: png })
  })

  await page.evaluate(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({
      text: [
        "[docs](https://developer.mozilla.org/docs)",
        "[missing](https://broken.example.org/docs)",
        "[private](http://localhost:8080/docs)",
        "[GitHub](https://github.com/anomalyco/opencode)",
      ].join(" · "),
      cached: true,
    })
  }, fixture)

  const markdown = page.getByTestId("markdown-fixture").locator('[data-component="markdown"]')
  await expect(markdown).toHaveAttribute("data-markdown-ready", "")
  const docs = markdown.getByRole("link", { name: "docs" })
  const mark = docs.locator(".markdown-link-favicon")

  const artwork = (mark: Locator) =>
    mark.evaluate((icon) => {
      const style = getComputedStyle(icon, "::before")

      return { mask: style.maskImage, background: style.backgroundImage }
    })

  await expect.poll(() => requested.some((url) => url.includes("developer.mozilla.org"))).toBe(true)
  await expect(mark).not.toHaveAttribute("data-loaded", "")
  expect((await artwork(mark)).mask).toContain("data:image/svg+xml")
  expect((await mark.boundingBox())?.width).toBe(14)
  // A late web font swap also changes the link width; measure after fonts settle.
  await page.evaluate(() => document.fonts.ready.then(() => undefined))
  const width = await docs.evaluate((link) => link.getBoundingClientRect().width)
  release()
  await expect(mark).toHaveAttribute("data-loaded", "")
  expect(await artwork(mark)).toEqual({
    mask: "none",
    background: expect.stringContaining("https://www.google.com/s2/favicons?domain=developer.mozilla.org"),
  })
  await expect(mark.locator("img")).toBeHidden()
  expect(await docs.evaluate((link) => link.getBoundingClientRect().width)).toBe(width)

  const missing = markdown.getByRole("link", { name: "missing" }).locator(".markdown-link-favicon")
  await expect(missing).not.toHaveAttribute("data-loaded", "")
  expect((await artwork(missing)).mask).toContain("data:image/svg+xml")
  await expect(markdown.getByRole("link", { name: "private" }).locator(".markdown-link-favicon img")).toHaveCount(0)
  await expect(markdown.getByRole("link", { name: "GitHub" }).locator(".markdown-link-favicon img")).toHaveCount(0)

  // Routing disables the browser cache, so a loaded favicon's CSS artwork requests its URL again here. That includes
  // the page's own example.com link, whose favicon can load before this route exists and its artwork after.
  const domains = new Set(requested.map((url) => new URL(url).searchParams.get("domain")))
  domains.delete("example.com")

  expect(domains).toEqual(new Set(["developer.mozilla.org", "broken.example.org"]))
  expect(requested.every((url) => !url.includes("localhost") && !url.includes("github.com"))).toBe(true)
})

test("keeps link icons on the same line as the start of their label", async ({ page }) => {
  await page.route("https://www.google.com/s2/favicons?**", (route) =>
    route.fulfill({ status: 200, contentType: "image/png", body: png }),
  )
  await page.evaluate(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({
      text: [
        "Read the [MDN reference](https://developer.mozilla.org/docs) and",
        "[#540](https://github.com/anomalyco/opencode/pull/540) then",
        "https://developer.mozilla.org/en-US/docs/Web/CSS/Reference/Properties/white-space/long-path",
      ].join(" "),
      cached: true,
    })
  }, fixture)
  const markdown = page.getByTestId("markdown-fixture").locator('[data-component="markdown"]')
  await expect(markdown).toHaveAttribute("data-markdown-ready", "")
  await expect(markdown.locator(".markdown-link-favicon img")).toHaveCount(2)
  await page.evaluate(() => document.fonts.ready.then(() => undefined))

  const result = await markdown.evaluate((root: HTMLElement) => {
    const links = Array.from(root.querySelectorAll<HTMLAnchorElement>("a.external-link"))

    // An icon is orphaned when the link's first line fragment, which holds the icon, sits above the label's first glyph.
    const orphaned = (link: HTMLAnchorElement) => {
      const text = document.createTreeWalker(link, NodeFilter.SHOW_TEXT).nextNode()!
      const range = document.createRange()
      range.setStart(text, 0)
      range.setEnd(text, 1)

      return range.getBoundingClientRect().top - link.getClientRects()[0].top > 1
    }

    const widths = Array.from({ length: 400 }, (_, index) => 120 + index).filter((width) => {
      root.style.width = `${width}px`

      return links.some(orphaned)
    })

    root.style.width = "160px"

    return { widths, long: links[2].getClientRects().length }
  })

  expect(result.widths).toEqual([])
  expect(result.long).toBeGreaterThan(1)
})

test("selects the whole paragraph on triple click across link icons", async ({ page }) => {
  await page.route("https://www.google.com/s2/favicons?**", (route) =>
    route.fulfill({ status: 200, contentType: "image/png", body: png }),
  )
  await page.evaluate(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({
      text: "The release is running ([run 41750815701](https://github.com/anomalyco/strobe/actions/runs/41750815701)), see [MDN](https://developer.mozilla.org/docs) for more.",
      cached: true,
    })
  }, fixture)
  const markdown = page.getByTestId("markdown-fixture").locator('[data-component="markdown"]')
  await expect(markdown).toHaveAttribute("data-markdown-ready", "")
  await expect(markdown.locator(".markdown-link-favicon img[data-loaded]")).toHaveCount(1)

  // Click the plain text after the last link, so the selection has to extend back across both icons.
  const point = await markdown.evaluate((root: HTMLElement) => {
    const text = root.querySelector("p")!.lastChild!
    const range = document.createRange()
    range.setStart(text, text.textContent!.indexOf("more"))
    range.setEnd(text, text.textContent!.indexOf("more") + 4)
    const box = range.getBoundingClientRect()

    return { x: box.x + box.width / 2, y: box.y + box.height / 2 }
  })

  await page.mouse.click(point.x, point.y, { clickCount: 3 })

  expect(await page.evaluate(() => getSelection()?.toString().trim())).toBe(
    "The release is running (run 41750815701), see MDN for more.",
  )
})

test("scrolls fragment links to their heading inside the document's scroller", async ({ page }) => {
  await page.evaluate(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    const filler = Array.from({ length: 40 }, (_, index) => `Paragraph ${index}`).join("\n\n")
    await mountMarkdown({
      text: `See [Host services](#host-services) and [the second usage](#usage-1).\n\n## Usage\n\n${filler}\n\n## Host services\n\n${filler}\n\n## Usage\n\n${filler}`,
    })
    const host = document.querySelector<HTMLElement>('[data-testid="markdown-fixture"]')!
    host.style.height = "240px"
    host.style.overflowY = "auto"
  }, fixture)
  const host = page.getByTestId("markdown-fixture")
  const markdown = host.locator('[data-component="markdown"]')
  await expect(markdown).toHaveAttribute("data-markdown-ready", "")
  const url = page.url()

  const offset = (index: number) =>
    host.evaluate(
      (host, index) =>
        host.querySelectorAll("h2")[index]!.getBoundingClientRect().top - host.getBoundingClientRect().top,
      index,
    )

  await expect(markdown.getByRole("link", { name: "Host services" })).not.toHaveAttribute("target", "_blank")
  await markdown.getByRole("link", { name: "Host services" }).click()
  await expect.poll(() => offset(1)).toBeCloseTo(0, 0)

  await host.evaluate((host) => host.scrollTo({ top: 0 }))
  await markdown.getByRole("link", { name: "the second usage" }).click()
  await expect.poll(() => offset(2)).toBeCloseTo(0, 0)
  expect(page.url()).toBe(url)
})

async function resolvedColor(page: Page, token: string) {
  return page.evaluate((token) => {
    const probe = document.createElement("span")
    probe.style.color = `var(${token})`
    document.body.append(probe)
    const color = getComputedStyle(probe).color
    probe.remove()

    return color
  }, token)
}

test("keeps inline code backgrounds 18px tall", async ({ page }) => {
  await page.evaluate(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({ text: "`value` and `src/file.ts`" })
  }, fixture)
  const code = page.getByTestId("markdown-fixture").locator(":not(pre) > code")
  await expect(code).toHaveCount(2)
  await expect(code.nth(1)).toHaveAttribute("data-inline-code-kind", "path")
  expect(
    await code.evaluateAll((elements) => elements.map((element) => element.getBoundingClientRect().height)),
  ).toEqual([18, 18])
})

test("keeps inline code geometry when a completed stream turns it into a file link", async ({ page }) => {
  await page.evaluate(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({ text: "Edit `src/file.ts` to fix it", streaming: true })
  }, fixture)
  await page.evaluate(() => document.fonts.ready.then(() => undefined))
  const harness = page.getByTestId("markdown-fixture")
  const code = harness.locator(":not(pre) > code")
  await expect(code).toHaveText("src/file.ts")
  await expect(code).not.toHaveAttribute("data-inline-code-kind")

  const geometry = () =>
    code.evaluate((element) => {
      const next = document.createRange()
      next.selectNodeContents(element.nextSibling!)
      const box = element.getBoundingClientRect()

      return { left: box.left, right: box.right, next: next.getBoundingClientRect().left }
    })

  const before = await geometry()
  await harness.getByLabel("Streaming").uncheck()
  await expect(code).toHaveAttribute("data-inline-code-kind", "path")
  expect(await geometry()).toEqual(before)
})

test("shares in-flight Markdown rendering without overwriting a reclaimed cache entry", async ({ page }) => {
  const result = await page.evaluate(async (fixture) => {
    const { getCachedMarkdown, renderCachedMarkdown } = await import(fixture)
    const raw = "**Shared result**"
    const first = renderCachedMarkdown({ raw, src: raw }, "in-flight")
    const second = renderCachedMarkdown({ raw, src: raw }, "in-flight")
    const [left, right] = await Promise.all([first, second])
    const abandoned = renderCachedMarkdown({ raw: "abandoned", src: "abandoned" }, "in-flight")
    await renderCachedMarkdown({ raw, src: raw }, "in-flight")
    await abandoned

    return {
      shared: left === right,
      html: left.html,
      cached: getCachedMarkdown("in-flight") === left,
    }
  }, fixture)

  expect(result).toMatchObject({ shared: true, cached: true })
  expect(result.html).toContain("<strong>Shared result</strong>")
})

test("keeps an in-flight parse shared after a readiness check reads the cached entry", async ({ page }) => {
  const result = await page.evaluate(async (fixture) => {
    const { getCachedMarkdown, getReadyMarkdown, renderCachedMarkdown, touchCachedMarkdown } = await import(fixture)
    const previous = "**Previous answer**"
    touchCachedMarkdown("ready-check", { raw: previous, src: previous, hash: "previous", html: "<p>previous</p>" })
    const raw = "```typescript\nconst next = true\n```"
    const first = renderCachedMarkdown({ raw, src: raw }, "ready-check")
    // The timeline asks whether the cached answer is ready while the new one still parses.
    const ready = getReadyMarkdown({ raw: previous, src: previous }, "ready-check")
    const second = renderCachedMarkdown({ raw, src: raw }, "ready-check")
    const [left, right] = await Promise.all([first, second])

    return { ready: ready?.html, shared: left === right, cached: getCachedMarkdown("ready-check") === left }
  }, fixture)

  expect(result).toEqual({ ready: "<p>previous</p>", shared: true, cached: true })
})

test("settles an abandoned parse and permits immediate cache-key reuse", async ({ page }) => {
  const result = await page.evaluate(async (fixture) => {
    const { getCachedMarkdown, renderCachedMarkdown, MarkdownWorkerDisposedError } = await import(fixture)
    const controller = new AbortController()
    const raw = "```typescript\nconst abandoned = true\n```"

    const pending = renderCachedMarkdown({ raw, src: raw }, "released", controller.signal).catch(
      (error: Error) => error instanceof MarkdownWorkerDisposedError,
    )

    controller.abort()
    const rejected = await pending
    const empty = getCachedMarkdown("released") === undefined
    const replacement = "```typescript\nconst replacement = true\n```"
    const rendered = await renderCachedMarkdown({ raw: replacement, src: replacement }, "released")

    return { rejected, empty, cached: getCachedMarkdown("released") === rendered, html: rendered.html }
  }, fixture)

  expect(result).toMatchObject({ rejected: true, empty: true, cached: true })
  expect(result.html).toContain("replacement")
  expect(result.html).not.toContain("abandoned")
})

for (const owned of [true, false]) {
  test(
    `preserves a shared parse for ${owned ? "another mounted consumer" : "an explicit preload"}`,
    async ({ page }) => {
      const result = await page.evaluate(
        async ({ fixture, owned }) => {
          const { getCachedMarkdown, renderCachedMarkdown, MarkdownWorkerDisposedError } = await import(fixture)
          const first = new AbortController()
          const second = new AbortController()
          const raw = "```typescript\nconst shared = true\n```"

          const pending = renderCachedMarkdown({ raw, src: raw }, "shared-lifetime", first.signal).catch(
            (error: Error) => error instanceof MarkdownWorkerDisposedError,
          )

          let complete = false

          const survivor = renderCachedMarkdown(
            { raw, src: raw },
            "shared-lifetime",
            owned ? second.signal : undefined,
          ).then((value: { html: string }) => {
            complete = true

            return value
          })

          first.abort()
          const rejected = await pending
          const independent = !complete
          const rendered = await survivor
          second.abort()

          return {
            rejected,
            independent,
            cached: getCachedMarkdown("shared-lifetime") === rendered,
            html: rendered.html,
          }
        },
        { fixture, owned },
      )

      expect(result).toMatchObject({ rejected: true, independent: true, cached: true })
      expect(result.html).toContain("shared")
    },
  )
}

test("does not admit an already disposed Markdown consumer", async ({ page }) => {
  const result = await page.evaluate(async (fixture) => {
    const { getCachedMarkdown, renderCachedMarkdown, MarkdownWorkerDisposedError } = await import(fixture)
    const controller = new AbortController()
    controller.abort()
    const raw = "```typescript\nconst ignored = true\n```"

    const rejected = await renderCachedMarkdown({ raw, src: raw }, "already-disposed", controller.signal).then(
      () => false,
      (error: Error) => error instanceof MarkdownWorkerDisposedError,
    )

    return { rejected, empty: getCachedMarkdown("already-disposed") === undefined }
  }, fixture)

  expect(result).toEqual({ rejected: true, empty: true })
})

test("releases a timeline preload without cancelling a mounted shared consumer", async ({ page }) => {
  const result = await page.evaluate(async (fixture) => {
    const { getCachedMarkdown, preloadMarkdown, renderCachedMarkdown, MarkdownWorkerDisposedError } = await import(
      fixture
    )

    const controller = new AbortController()
    const raw = "```typescript\nconst preloaded = true\n```"

    const preload = preloadMarkdown(raw, "timeline-preload", controller.signal).then(
      () => false,
      (error: Error) => error instanceof MarkdownWorkerDisposedError,
    )

    const mounted = renderCachedMarkdown({ raw, src: raw }, "timeline-preload:0:full")
    controller.abort()
    const rejected = await preload
    const rendered = await mounted

    return { rejected, cached: getCachedMarkdown("timeline-preload:0:full") === rendered, html: rendered.html }
  }, fixture)

  expect(result).toMatchObject({ rejected: true, cached: true })
  expect(result.html).toContain("preloaded")
})

test("keeps a reopened cached answer recent under cache pressure", async ({ page }) => {
  await page.evaluate(async (fixture) => {
    const { mountMarkdown, touchCachedMarkdown } = await import(fixture)
    await mountMarkdown({ text: "**Cached answer**", cached: true })
    Array.from({ length: 199 }, (_, index) =>
      touchCachedMarkdown(`filler-${index}`, { raw: "filler", hash: "filler", html: "<p>filler</p>" }),
    )
  }, fixture)
  const harness = page.getByTestId("markdown-fixture")
  const markdown = harness.locator('[data-component="markdown"]')
  await expect(markdown.locator("strong")).toHaveText("Cached answer")
  await harness.getByRole("button", { name: "Toggle Markdown" }).click()
  await expect(markdown).toHaveCount(0)
  await harness.getByRole("button", { name: "Toggle Markdown" }).click()
  await expect(markdown.locator("strong")).toHaveText("Cached answer")

  const cached = await page.evaluate(async (fixture) => {
    const { getCachedMarkdown, touchCachedMarkdown } = await import(fixture)
    touchCachedMarkdown("newest", { raw: "newest", hash: "newest", html: "<p>newest</p>" })

    return getCachedMarkdown("markdown-test:0:full")?.raw
  }, fixture)

  expect(cached).toBe("**Cached answer**")
})

test("renders cached Mermaid blocks and falls back to code for invalid diagrams", async ({ page }) => {
  await page.evaluate(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({ text: "```mermaid\nflowchart LR\n A[Start] --> B[End]\n```", cached: true })
  }, fixture)
  const harness = page.getByTestId("markdown-fixture")
  const markdown = harness.locator('[data-component="markdown"]')
  await expect(markdown.locator('[data-component="markdown-mermaid"] > svg.pele')).toBeVisible()
  await harness.getByRole("button", { name: "Toggle Markdown" }).click()
  await expect(markdown).toHaveCount(0)
  await harness.getByRole("button", { name: "Toggle Markdown" }).click()
  await expect(markdown.locator('[data-component="markdown-mermaid"] > svg')).toBeVisible()
  await harness.getByLabel("Markdown text").fill("```mermaid\nflowchart LR; A[broken\n```")
  await expect(markdown.locator('[data-component="markdown-mermaid"]')).toHaveCount(0)
  await expect(markdown.locator("pre code")).toBeVisible()
  await expect(markdown.locator("pre code")).toHaveText("flowchart LR; A[broken")
  await expect(markdown.getByRole("button", { name: "Copy", exact: true })).toBeVisible()
})

test("renders the trailing chunk while the stream is paused", async ({ page }) => {
  await page.evaluate(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({ text: "Checking **the project** before running the comm", streaming: true, cached: true })
  }, fixture)
  const harness = page.getByTestId("markdown-fixture")
  const markdown = harness.locator('[data-component="markdown"]')
  await expect(markdown).toHaveAttribute("data-markdown-ready", "")
  await expect(markdown.locator("p")).toHaveText("Checking the project before running the comm")
  await harness.getByLabel("Markdown text").fill("Checking **the project** before running the command.")
  await expect(markdown.locator("p")).toHaveText("Checking the project before running the command.")
  await expect(markdown).toHaveAttribute("data-markdown-ready", "")
  await expect(markdown.locator("strong")).toHaveText("the project")
  await expect(harness.getByLabel("Streaming")).toBeChecked()
})

test("keeps live elements and selection when a stream completes and later changes", async ({ page }) => {
  await page.evaluate(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({ text: "Hello **world**", streaming: true, synchronousFiles: true })
  }, fixture)
  const harness = page.getByTestId("markdown-fixture")
  const markdown = harness.locator('[data-component="markdown"]')
  const paragraph = markdown.locator("p")
  await expect(markdown.locator("[data-markdown-word]")).toHaveCount(2)
  await paragraph.evaluate((element) => element.setAttribute("data-retained", "true"))
  await harness.getByLabel("Markdown text").fill("Hello **world** again")
  await expect(markdown.locator("[data-markdown-word]")).toHaveCount(3)
  await expect(paragraph).toHaveAttribute("data-retained", "true")
  await expect(markdown.locator("[data-markdown-enter]")).not.toHaveCount(0)
  await paragraph.evaluate((element) => {
    const range = document.createRange()
    range.selectNodeContents(element.querySelector("strong")!)
    window.getSelection()!.removeAllRanges()
    window.getSelection()!.addRange(range)
    // Change the control without moving browser focus or selection.
    const input = document.querySelector<HTMLInputElement>('[data-testid="markdown-fixture"] input')!
    input.checked = false
    input.dispatchEvent(new Event("change", { bubbles: true }))
  })
  await expect(harness.getByLabel("Streaming")).not.toBeChecked()
  await expect(markdown).toHaveAttribute("data-markdown-ready", "")
  await expect(paragraph).toHaveAttribute("data-retained", "true")
  expect(await page.evaluate(() => window.getSelection()?.toString())).toBe("world")
  await harness.getByLabel("Markdown text").fill("Changed **content** in `new/file.ts` and `new/file.ts`")
  await expect(paragraph).toHaveText("Changed content in new/file.ts and new/file.ts")
  await expect(markdown.locator('code[data-inline-code-kind="path"]')).toHaveText(["new/file.ts", "new/file.ts"])
  await expect(paragraph).toHaveAttribute("data-retained", "true")
  await expect(markdown.locator("[data-markdown-word]")).toHaveCount(0)
  await harness.getByRole("button", { name: "Toggle Markdown" }).click()
  await expect(markdown).toHaveCount(0)
})

test("replaces completed DOM before live rendering and retains streamed code copy actions", async ({ page }) => {
  await page.evaluate(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({ text: "Initial **content**" })
  }, fixture)
  const harness = page.getByTestId("markdown-fixture")
  const markdown = harness.locator('[data-component="markdown"]')
  await expect(markdown.locator("p")).toHaveText("Initial content")
  await harness.getByLabel("Streaming").check()
  await harness.getByLabel("Markdown text").fill("Initial **content** continues")
  await expect(markdown.locator("p")).toHaveCount(1)
  await expect(markdown.locator("[data-markdown-word]")).toHaveCount(3)
  await harness.getByLabel("Markdown text").fill("```sh\necho hello\n")
  await expect(markdown.locator("pre code")).toHaveText("echo hello\n")
  await expect(markdown.locator("p")).toHaveCount(0)
  await expect(markdown.locator('[data-component="markdown-code"]')).toHaveAttribute("data-code-kind", "shell")
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"])
  await markdown.getByRole("button", { name: "Copy" }).click()
  await expect(markdown.getByRole("button", { name: "Copied" })).toBeVisible()
  expect((await page.evaluate(() => navigator.clipboard.readText())).replaceAll("\r\n", "\n")).toBe("echo hello\n")
  await harness.getByLabel("Streaming").uncheck()
  await expect(markdown.locator("[data-markdown-complete]")).toHaveAttribute("data-markdown-complete", "true")
  await expect(markdown.locator("pre code")).toHaveText("echo hello\n")
  await harness.getByLabel("Markdown text").fill("Replacement prose")
  await expect(markdown.locator("p")).toHaveText("Replacement prose")
  await expect(markdown.locator('pre, [data-slot="markdown-copy-button"]')).toHaveCount(0)
  await harness.getByRole("button", { name: "Toggle Markdown" }).click()
  await expect(markdown).toHaveCount(0)
})

test("relabels streamed code copy actions when the language changes", async ({ page }) => {
  await page.evaluate(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({ text: "```sh\necho hello\n", streaming: true })
  }, fixture)
  const harness = page.getByTestId("markdown-fixture")
  const markdown = harness.locator('[data-component="markdown"]')
  await expect(markdown.getByRole("button", { name: "Copy" })).toHaveCount(1)
  await harness.getByLabel("Markdown text").fill("```sh\necho hello\n```\n\nStreaming continues")
  await expect(markdown.locator("p")).toHaveText("Streaming continues")
  await harness.getByLabel("German").check()
  await expect(markdown.getByRole("button", { name: "Kopieren" })).toHaveCount(1)
  await expect(markdown.getByRole("button", { name: "Copy" })).toHaveCount(0)
})

test("highlights streamed code across comment and string boundaries", async ({ page }) => {
  await page.evaluate(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({ text: "```ts\n", streaming: true })
  }, fixture)
  const harness = page.getByTestId("markdown-fixture")
  const markdown = harness.locator('[data-component="markdown"]')
  const code = markdown.locator("pre code")
  const chunks = ["/* multi", "line\ncomment *", "/\nconst message = `hel", "lo ${1 + 2}`\n", "const pattern = /a+b/g"]

  for (let index = 1; index <= chunks.length; index++) {
    const text = chunks.slice(0, index).join("")
    await harness.getByLabel("Markdown text").fill(`\`\`\`ts\n${text}`)
    await expect(code).toHaveText(text)
  }

  await expect(code.locator('span[style*="color"]')).not.toHaveCount(0)
  await harness.getByLabel("Markdown text").fill(`\`\`\`ts\n${chunks.join("")}\n\`\`\``)
  await harness.getByLabel("Streaming").uncheck()
  await expect(markdown.locator("[data-markdown-complete]")).toHaveAttribute("data-markdown-complete", "true")
  await expect(code).toHaveText(chunks.join(""))
  await expect(code).toContainText("const pattern = /a+b/g")
  expect(
    await code
      .locator("span[style]")
      .evaluateAll((spans) => new Set(spans.map((span) => getComputedStyle(span).color)).size),
  ).toBeGreaterThan(1)
  await harness.getByRole("button", { name: "Toggle Markdown" }).click()
  await harness.getByRole("button", { name: "Toggle Markdown" }).click()
  await expect(code).toHaveText(chunks.join(""))
  await expect(code.locator('span[style*="color"]')).not.toHaveCount(0)
  await harness.getByLabel("Markdown text").fill("```unknown-language\n<plain> & text\n```")
  await expect(code).toHaveText("<plain> & text")
  await expect(code.locator("plain")).toHaveCount(0)
})

test("highlights every block of a streamed answer with more than 200 code blocks", async ({ page }) => {
  // The worker client used to keep 200 highlight keys and dispose the oldest, rejecting block 1's highlight in flight.
  const blocks = Array.from({ length: 205 }, (_, index) => `\`\`\`ts\nconst value${index} = ${index}\n\`\`\``)
  const text = blocks.join("\n\n")

  await page.evaluate(
    async ({ fixture, text }) => {
      const { mountMarkdown } = await import(fixture)
      await mountMarkdown({ text, streaming: true })
    },
    { fixture, text },
  )
  const markdown = page.getByTestId("markdown-fixture").locator('[data-component="markdown"]')
  await expect(markdown).toHaveAttribute("data-markdown-ready", "")
  const code = markdown.locator("pre code")
  await expect(code).toHaveCount(205)
  await expect(code.first().locator('span[style*="color"]')).not.toHaveCount(0)
  await expect(code.last().locator('span[style*="color"]')).not.toHaveCount(0)
})

test("preserves streamed math through completion and a fresh render", async ({ page }) => {
  await page.evaluate(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({ text: "Formula: \\(P(x_{t+1})\\)", streaming: true })
  }, fixture)
  const harness = page.getByTestId("markdown-fixture")
  const markdown = harness.locator('[data-component="markdown"]')
  await expect(markdown.locator(".katex")).toHaveCount(1)
  await expect(markdown.locator(".katex-mathml")).toContainText("P(x_{t+1})")
  expect(await markdown.locator(".katex").evaluate((element) => element.nextSibling?.textContent ?? "")).toBe("")
  await harness.getByLabel("Markdown text").fill("Formula: \\(P(x_{t+1})\\) and \\(w^{*}\\).\n\n$$\nx^2 + y^2\n$$\n")
  await expect(markdown.locator(".katex")).toHaveCount(3)
  await expect(markdown.locator(".katex-display")).toHaveCount(1)
  await expect(markdown.locator(".katex-mathml")).toContainText(["P(x_{t+1})", "w^{*}", "x^2 + y^2"])
  await expect(markdown.locator(".katex-error, em, strong")).toHaveCount(0)
  await harness.getByLabel("Streaming").uncheck()
  await expect(markdown.locator(".katex")).toHaveCount(3)
  await harness.getByRole("button", { name: "Toggle Markdown" }).click()
  await harness.getByRole("button", { name: "Toggle Markdown" }).click()
  await expect(markdown.locator(".katex")).toHaveCount(3)
  await expect(markdown.locator(".katex-display")).toHaveCount(1)
  await expect(markdown.locator(".katex-error")).toHaveCount(0)
})

test("keeps an unchanged streamed formula, and a selection in it, while text after it streams", async ({ page }) => {
  await page.evaluate(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({ text: "Formula $x^2$ and", streaming: true })
  }, fixture)
  const harness = page.getByTestId("markdown-fixture")
  const markdown = harness.locator('[data-component="markdown"]')
  const math = await markdown.locator("math").elementHandle()
  await markdown.locator("math").evaluate((node) => getSelection()?.selectAllChildren(node))
  // Typing would move the selection into the field; the stream changes the text without focus.
  await harness.getByLabel("Markdown text").evaluate((field: HTMLTextAreaElement) => {
    field.value = "Formula $x^2$ and more words"
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await expect(markdown).toContainText("more words")
  expect(await markdown.locator("math").evaluate((node, kept) => [node === kept, getSelection()?.anchorNode === kept], math)).toEqual([true, true])
})

for (const theme of ["light", "dark"]) {
  test(`renders class and connected subgraph diagrams in ${theme}`, async ({ mount, page }) => {
    await page.setViewportSize({ width: 390, height: 900 })
    await mount("components-markdown--complete-response", { globals: { theme } })
    await expect(page.locator("html")).toHaveClass(new RegExp(theme))
    await page.evaluate(async (fixture) => {
      const { mountMarkdown } = await import(fixture)
      await mountMarkdown({
        text: [
          "```mermaid\nclassDiagram\nAnimal <|-- Duck\nAnimal : +int age\nDuck : +swim()\n```",
          "```mermaid\nflowchart LR\nsubgraph Input\ndirection TB\nA[Prompt] --> B[Parse]\nend\nsubgraph Output\ndirection TB\nC[Render] --> D[Display]\nend\nB --> C\n```",
        ].join("\n\n"),
        streaming: true,
      })
    }, fixture)
    const harness = page.getByTestId("markdown-fixture")
    const diagrams = harness.locator('[data-component="markdown-mermaid"] > svg')
    await expect(diagrams).toHaveCount(2)
    await expect(diagrams.nth(0)).toBeVisible()
    await expect(diagrams.nth(0)).toContainText("swim()")
    await expect(diagrams.nth(1)).toBeVisible()
    await expect(diagrams.nth(1)).toContainText("Display")
    await expect(diagrams.nth(1).locator(".pele-edge")).toHaveCount(3)
    await expect(harness.locator('[data-mermaid-ready="true"] > pre:visible')).toHaveCount(0)
    await harness.getByLabel("Streaming").uncheck()
    await expect(diagrams).toHaveCount(2)
    await expect(diagrams.nth(0)).toBeVisible()
    await expect(diagrams.nth(1)).toBeVisible()
  })
}

for (const streaming of [false, true]) {
  test(
    `loads local images in ${streaming ? "streaming" : "cached"} Markdown and releases their URLs`,
    async ({ page }) => {
      const requests: string[] = []
      await page.route("**/api/fs/read/**", async (route) => {
        expect(route.request().headers().authorization).toBe(
          `Basic ${Buffer.from("opencode:fixture").toString("base64")}`,
        )
        requests.push(route.request().url())
        await route.fulfill({ contentType: "image/png", body: png })
      })
      await page.evaluate(
        async ({ fixture, streaming }) => {
          const { mountMarkdown } = await import(fixture)
          await mountMarkdown({
            text: "![Chart](C:/tmp/chart%20one.png)\n\n![Again](C:/tmp/chart%20one.png)",
            streaming,
            cached: !streaming,
            images: true,
          })
        },
        { fixture, streaming },
      )
      const harness = page.getByTestId("markdown-fixture")
      const image = harness.getByRole("button", { name: "Chart", exact: true })
      await expect.poll(() => image.evaluate((image: HTMLImageElement) => image.naturalWidth)).toBe(1)
      await expect(harness.getByRole("button", { name: "Again", exact: true })).toHaveAttribute("src", /^blob:/)
      expect(requests).toHaveLength(1)
      expect(new URL(requests[0]).searchParams.get("location[directory]")).toBe("C:/tmp/")
      const url = await image.getAttribute("src")
      await harness.getByLabel("Streaming").uncheck()
      await expect(harness.locator('[data-component="markdown"]')).toHaveAttribute("data-markdown-ready", "")
      await expect(image).toHaveAttribute("src", url!)
      await harness.getByLabel("Markdown text").fill("![Replacement](./images/next.png)")
      await expect
        .poll(() =>
          harness
            .getByRole("button", { name: "Replacement" })
            .evaluate((image: HTMLImageElement) => image.naturalWidth),
        )
        .toBe(1)
      expect(requests).toHaveLength(2)
      expect(
        await page.evaluate(
          (url) =>
            fetch(url!).then(
              () => false,
              () => true,
            ),
          url,
        ),
      ).toBe(true)
      const next = await harness.getByRole("button", { name: "Replacement" }).getAttribute("src")
      await harness.getByRole("button", { name: "Toggle Markdown" }).click()
      await expect(harness.locator("img")).toHaveCount(0)
      expect(
        await page.evaluate(
          (url) =>
            fetch(url!).then(
              () => false,
              () => true,
            ),
          next,
        ),
      ).toBe(true)
    },
  )
}

for (const streaming of [false, true]) {
  test(
    `shows the media that ${streaming ? "streamed" : "cached"} Markdown names in inline code under its line`,
    async ({ page }) => {
      const requests: string[] = []

      const svg = (width: number, height: number) =>
        `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}"><rect width="100%" height="100%" fill="teal"/></svg>`

      await page.route("**/api/fs/read/**", async (route) => {
        const url = new URL(route.request().url())
        const directory = url.searchParams.get("location[directory]")
        requests.push(`${directory} ${decodeURIComponent(url.pathname.slice("/api/fs/read/".length))}`)

        if (directory === "/out/" || url.pathname.endsWith("missing.mp3"))
          return route.fulfill({
            status: 404,
            // oxlint-disable-next-line anti-slop-effect/no-manual-tagged-construction -- the JSON error body the server sends
            json: { _tag: "FileNotFoundError", path: url.pathname, message: "File not found" },
          })

        if (url.pathname.endsWith("wide.svg")) return route.fulfill({ body: svg(1600, 900) })

        if (url.pathname.endsWith("tall.svg")) return route.fulfill({ body: svg(600, 800) })

        if (url.pathname.endsWith(".mp3")) return route.fulfill({ contentType: "application/octet-stream", body: wav })

        await route.fulfill({ contentType: "application/octet-stream", body: png })
      })
      await page.evaluate(
        async ({ fixture, streaming }) => {
          const { mountMarkdown } = await import(fixture)
          await mountMarkdown({
            text: [
              'Forged <code data-local-media="/tmp/forged.mp4">mention</code>.',
              "Drew `out/wide.svg` and captured `/out/shot.png`, with `out/voice.mp3` but not `missing.mp3`.",
              "See `out/wide.svg` again, then `out/tall.svg` and `out/broken.mp4`.",
            ].join("\n\n"),
            streaming,
            cached: !streaming,
            images: true,
            media: "line",
          })
        },
        { fixture, streaming },
      )
      const harness = page.getByTestId("markdown-fixture")
      const galleries = harness.locator("[data-markdown-gallery]")

      // The placed files of each gallery, with the start of the line the gallery sits under.
      const shown = () =>
        galleries.evaluateAll((galleries) =>
          galleries.map((gallery) => [
            gallery.previousElementSibling?.textContent?.trim().split(" ")[0],
            ...Array.from(gallery.querySelectorAll("[data-placed]"), (tile) =>
              tile.getAttribute("data-markdown-embed"),
            ),
          ]),
        )

      if (streaming) {
        // The last block may still be half written, so it names nothing until the stream completes.
        await expect.poll(shown).toEqual([["Drew", "out/wide.svg", "/out/shot.png"]])
        await harness.getByLabel("Streaming").uncheck()
      }

      // Each file shows once, under the line that names it first, in the order the line names them.
      await expect.poll(shown).toEqual([
        ["Drew", "out/wide.svg", "/out/shot.png"],
        ["See", "out/tall.svg"],
      ])
      // The audio player sits under the pictures of its line.
      await expect(galleries.nth(0).locator("audio")).toHaveAttribute("data-markdown-embed", "out/voice.mp3")
      await expect(galleries.nth(0).locator("audio")).toHaveAttribute("controls", "")
      // A video that cannot be decoded leaves its gallery, so it takes no tile and leaves no gap.
      await expect(galleries.nth(1).locator("video")).toHaveCount(0)

      // One picture stands alone; two share the width without overlapping or leaving the gallery.
      const bento = galleries.nth(0).locator('[data-slot="markdown-gallery-bento"]')
      await expect(galleries.nth(1).locator('[data-slot="markdown-gallery-bento"]')).toHaveAttribute(
        "data-arrangement",
        "single",
      )
      await expect(bento).toHaveAttribute("data-arrangement", "pair")
      const frame = (await bento.boundingBox())!

      const tiles = await bento
        .locator("[data-placed]")
        .evaluateAll((tiles) => tiles.map((tile) => tile.getBoundingClientRect().toJSON()))

      expect(tiles[0].left).toBeCloseTo(frame.x, 0)
      expect(tiles[1].right).toBeCloseTo(frame.x + frame.width, 0)
      expect(tiles[0].right).toBeLessThanOrEqual(tiles[1].left + 0.5)
      expect(Math.max(...tiles.map((tile) => tile.bottom))).toBeCloseTo(frame.y + frame.height, 0)

      // The image is read from the project once the absolute path has no file, and opens the image preview.
      await galleries.nth(0).getByRole("button", { name: "shot.png", exact: true }).click()
      await expect(page.getByRole("dialog")).toBeVisible()
      await page.keyboard.press("Escape")
      await expect(page.getByRole("dialog")).toHaveCount(0)
      expect(requests).toContain("/out/ shot.png")
      expect(requests).toContain("C:/project out/shot.png")
      expect(requests.filter((request) => request.includes("forged"))).toEqual([])
      expect(requests.filter((request) => request.endsWith("wide.svg"))).toHaveLength(1)

      // New text moves the gallery to the line that names the file now, between that line and the next.
      await harness.getByLabel("Markdown text").fill("Only `out/tall.svg` now.\n\nAnd a closing line.")
      await expect.poll(shown).toEqual([["Only", "out/tall.svg"]])
      await expect(galleries.locator("audio")).toHaveCount(0)
      await expect(harness.locator('[data-component="markdown"]')).toHaveText(/now\.\s*And a closing line\.\s*$/)
    },
  )
}

// A 1x1 PNG for every file but the two SVGs, which have shapes of their own.
const mediaRoute = (page: Page, requests: string[]) =>
  page.route("**/api/fs/read/**", async (route) => {
    const url = new URL(route.request().url())
    requests.push(decodeURIComponent(url.pathname.slice("/api/fs/read/".length)))

    const svg = (width: number, height: number) =>
      `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}"><rect width="100%" height="100%" fill="teal"/></svg>`

    if (url.pathname.endsWith("wide.svg")) return route.fulfill({ body: svg(1600, 900) })

    if (url.pathname.endsWith("tall.svg")) return route.fulfill({ body: svg(600, 800) })

    if (url.pathname.endsWith(".mp3")) return route.fulfill({ contentType: "application/octet-stream", body: wav })

    await route.fulfill({ contentType: "application/octet-stream", body: png })
  })

const mediaText = "Drew `out/wide.svg` and `out/shot.png`.\n\n- Then `out/tall.svg`\n- and `out/wide.svg` again."

const placedFiles = (galleries: Locator) =>
  galleries.evaluateAll((galleries) =>
    galleries.map((gallery) =>
      Array.from(gallery.querySelectorAll("[data-placed]"), (tile) => tile.getAttribute("data-markdown-embed")),
    ),
  )

for (const streaming of [false, true]) {
  test(
    `gathers the media of ${streaming ? "streamed" : "cached"} Markdown at the end of the reply`,
    async ({ page }) => {
      await mediaRoute(page, [])
      await page.evaluate(
        async ({ fixture, streaming, text }) => {
          const { mountMarkdown } = await import(fixture)
          await mountMarkdown({ text, streaming, cached: !streaming, images: true, media: "reply" })
        },
        { fixture, streaming, text: mediaText },
      )
      const harness = page.getByTestId("markdown-fixture")
      const galleries = harness.locator("[data-markdown-gallery]")

      if (streaming) {
        await expect.poll(() => placedFiles(galleries)).toEqual([["out/wide.svg", "out/shot.png"]])
        await harness.getByLabel("Streaming").uncheck()
      }

      // One gallery, after all the text, with each file once in the order the reply names them.
      await expect.poll(() => placedFiles(galleries)).toEqual([["out/wide.svg", "out/shot.png", "out/tall.svg"]])
      await expect(galleries.locator('[data-slot="markdown-gallery-bento"]')).toHaveAttribute(
        "data-arrangement",
        /^hero-/,
      )
      expect(
        await harness
          .locator('[data-component="markdown"]')
          .evaluate((markdown) => [
            markdown.lastElementChild?.lastElementChild?.hasAttribute("data-markdown-gallery"),
            markdown.textContent?.trim().endsWith("again."),
          ]),
      ).toEqual([true, true])
    },
  )
}

test("shows nothing for mentions while the experiment is off", async ({ page }) => {
  const requests: string[] = []
  await mediaRoute(page, requests)
  await page.evaluate(
    async ({ fixture, text }) => {
      const { mountMarkdown } = await import(fixture)
      await mountMarkdown({ text, cached: true, images: true })
    },
    { fixture, text: mediaText },
  )
  const harness = page.getByTestId("markdown-fixture")
  await expect(harness.locator('[data-component="markdown"]')).toHaveAttribute("data-markdown-ready", "")
  await expect(harness.locator("code[data-local-media]")).toHaveCount(4)
  await expect(harness.locator("[data-markdown-gallery]")).toHaveCount(0)
  expect(requests).toEqual([])
})

test(
  "shows a turn's media in its own gallery, with the files past the limit behind its last tile",
  async ({ page }) => {
    const requests: string[] = []
    await mediaRoute(page, requests)
    await page.evaluate(
      async ({ fixture, text }) => {
        const { mountMarkdown } = await import(fixture)
        await mountMarkdown({
          text,
          cached: true,
          images: true,
          media: "line",
          mediaLimit: "2",
          turnMedia: ["out/tall.svg", "out/wide.svg", "out/shot.png", "out/voice.mp3"],
        })
      },
      { fixture, text: "A reply that names no files." },
    )
    const harness = page.getByTestId("markdown-fixture")
    const turn = harness.locator('[data-component="turn-media"]')

    // The turn's files show after the reply, in the order given. Past the limit they wait behind the last tile.
    await expect
      .poll(() => placedFiles(turn.locator("[data-markdown-gallery]")))
      .toEqual([["out/tall.svg", "out/wide.svg"]])
    await expect(turn.locator('[data-slot="markdown-gallery-more"]')).toHaveText("+1")
    await expect(turn.locator('img[data-markdown-embed="out/shot.png"]')).toBeHidden()
    await expect(turn.locator("audio")).toHaveAttribute("data-markdown-embed", "out/voice.mp3")
    await expect(harness.locator('[data-component="markdown"] [data-markdown-gallery]')).toHaveCount(0)
    expect(requests.toSorted()).toEqual(["out/shot.png", "out/tall.svg", "out/voice.mp3", "out/wide.svg"])
    // The last tile is under "+N", so the first one opens the preview.
    await turn.getByRole("button", { name: "tall.svg", exact: true }).click()
    await expect(page.getByRole("dialog")).toBeVisible()
    await page.keyboard.press("Escape")
    await expect(page.getByRole("dialog")).toBeHidden()

    // "+N" opens the gallery to the files past its limit.
    await turn.getByRole("button", { name: "Show 1 more" }).click()
    await expect
      .poll(() => placedFiles(turn.locator("[data-markdown-gallery]")))
      .toEqual([["out/tall.svg", "out/wide.svg", "out/shot.png"]])
  },
)

test("keeps remote images browser-owned and rejects unsafe image sources", async ({ page }) => {
  await page.route("https://images.example/chart.png", (route) => {
    expect(route.request().headers().authorization).toBeUndefined()

    return route.fulfill({ contentType: "image/png", body: png })
  })
  await page.evaluate(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({
      images: true,
      text: '<img alt="Remote" src="https://images.example/chart.png"><img alt="Unsafe" src="javascript:alert(1)" onerror="alert(2)" data-local-image="/tmp/forged.png">',
    })
  }, fixture)
  const harness = page.getByTestId("markdown-fixture")
  await expect
    .poll(() =>
      harness.getByRole("button", { name: "Remote" }).evaluate((image: HTMLImageElement) => image.naturalWidth),
    )
    .toBe(1)
  await expect(harness.getByRole("button", { name: "Remote" })).toHaveAttribute(
    "src",
    "https://images.example/chart.png",
  )
  await expect(harness.locator("[onerror], [src^='javascript:'], [data-local-image]")).toHaveCount(0)
})

test("keeps scripts and external resources inactive inside local SVG images", async ({ page }) => {
  const external: string[] = []
  await page.context().route("https://images.example/**", async (route) => {
    external.push(route.request().url())
    await route.abort()
  })
  await page.route("**/api/fs/read/chart.svg?*", (route) =>
    route.fulfill({
      contentType: "image/svg+xml",
      body: `<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">
        <script>parent.document.title = "image-script-ran"; fetch("https://images.example/script")</script>
        <image href="https://images.example/nested.png" width="32" height="32" />
        <rect width="32" height="32" fill="green" />
      </svg>`,
    }),
  )
  await page.evaluate(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({ images: true, text: "![SVG](Z:/charts/chart.svg)" })
  }, fixture)
  const image = page.getByTestId("markdown-fixture").getByRole("button", { name: "SVG" })
  await expect.poll(() => image.evaluate((image: HTMLImageElement) => image.naturalWidth)).toBe(32)
  await expect(image).toHaveAttribute("src", /^data:image\/svg\+xml;/)
  await expect(page).not.toHaveTitle("image-script-ran")
  expect(external).toEqual([])
  // Opening an image as a document must not give its contents the app's origin.
  const preview = await page.context().newPage()
  await preview.goto((await image.getAttribute("src"))!)
  expect(await preview.evaluate(() => location.origin)).toBe("null")
  await preview.close()
})

test("loads file URLs and Windows paths, and leaves unreadable images as alt text", async ({ page }) => {
  const requested = new Set<string>()
  await page.route("**/api/fs/read/**", async (route) => {
    const url = new URL(route.request().url())
    requested.add(url.pathname)
    await route.fulfill(
      url.pathname.endsWith("missing.png")
        ? { status: 404, body: "Not found" }
        : { contentType: "image/png", body: png },
    )
  })
  await page.evaluate(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({
      images: true,
      // Marked percent-encodes the backslashes of a Windows image path, here inside a table cell.
      text: "![Available](file:///C:/tmp/chart%25.png)\n\n![Unavailable](file:///tmp/missing.png)\n\n| Windows |\n| --- |\n| ![Windows](C:\\tmp\\windows.png) |",
    })
  }, fixture)
  const harness = page.getByTestId("markdown-fixture")

  for (const name of ["Available", "Windows"])
    await expect
      .poll(() =>
        harness.getByRole("button", { name, exact: true }).evaluate((image: HTMLImageElement) => image.naturalWidth),
      )
      .toBe(1)
  await expect
    .poll(() => [...requested].sort())
    .toEqual(["/api/fs/read/chart%25.png", "/api/fs/read/missing.png", "/api/fs/read/windows.png"])
  await expect(harness.getByRole("button", { name: "Unavailable" })).not.toHaveAttribute("src")
  await harness.getByLabel("Markdown text").fill("Still usable")
  await expect(harness.locator('[data-component="markdown"]')).toHaveText("Still usable")
})

async function copySelection(page: Page, select: "markdown" | "harness") {
  await page.evaluate((select) => {
    const harness = document.querySelector('[data-testid="markdown-fixture"]')!
    const range = document.createRange()
    range.selectNodeContents(select === "markdown" ? harness.querySelector('[data-component="markdown"]')! : harness)
    getSelection()!.removeAllRanges()
    getSelection()!.addRange(range)
    document.addEventListener(
      "copy",
      (event) => {
        document.body.dataset.copiedText = event.clipboardData?.getData("text/plain")
        document.body.dataset.copiedHtml = event.clipboardData?.getData("text/html")
      },
      { once: true },
    )
  }, select)
  await page.keyboard.press("ControlOrMeta+C")

  return page.evaluate(() => ({ text: document.body.dataset.copiedText, html: document.body.dataset.copiedHtml }))
}

test("copies selected Markdown as semantic HTML without theme or highlight colours", async ({ page }) => {
  await page.evaluate(async (fixture) => {
    document.body.style.color = "rgb(237, 237, 237)"
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({
      text: "## Answer\n\nSome **bold** and [docs](https://opencode.ai/docs).\n\n- one\n- two\n\n```ts\nconst value = 42\n```",
    })
  }, fixture)
  const harness = page.getByTestId("markdown-fixture")
  await expect(harness.locator('[data-component="markdown"]')).toHaveAttribute("data-markdown-ready", "")
  await expect(harness.locator("pre code span[style]").first()).toBeAttached()

  const copied = await copySelection(page, "markdown")

  expect(copied.text).toContain("Some bold and docs.")
  expect(copied.text).toContain("const value = 42")
  expect(copied.html).toContain("<h2>Answer</h2>")
  expect(copied.html).toContain('<p>Some <strong>bold</strong> and <a href="https://opencode.ai/docs">docs</a>.</p>')
  expect(copied.html).toContain("<li>one</li>")
  expect(copied.html).toMatch(/<pre><code>(<span>[^<]*<\/span>)+<\/code><\/pre>/)
  expect(copied.html).not.toMatch(/style=|class=|<button|<svg/)
})

test("keeps the browser copy for selections that leave the Markdown", async ({ page }) => {
  await page.evaluate(async (fixture) => {
    const { mountMarkdown } = await import(fixture)
    await mountMarkdown({ text: "Some **bold** text" })
  }, fixture)
  await expect(page.getByTestId("markdown-fixture").locator('[data-component="markdown"]')).toHaveAttribute(
    "data-markdown-ready",
    "",
  )

  const copied = await copySelection(page, "harness")

  expect(copied.html).toBe("")
  expect(copied.text).toBe("")
})
