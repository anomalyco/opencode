import { expect, test } from "bun:test"
import { SyntaxStyle, type MarkdownInlineHook, type MarkdownRenderable } from "@opentui/core"
import { createTestRenderer } from "@opentui/core/testing"
import { render } from "@opentui/solid"
import { createSignal } from "solid-js"
import type { InlineMathRenderer } from "@opencode/plugin/tui/context"
import { createInlineMath } from "../src/ui/inline-math"

const upper: InlineMathRenderer = (tex) => (tex === "bad" ? undefined : `<${tex.toUpperCase()}>`)

async function setup(input: {
  content: string
  renderer?: InlineMathRenderer
  conceal?: boolean
  previous?: { hook: MarkdownInlineHook; filter?: readonly string[] }
}) {
  const output = await createTestRenderer({ width: 80, height: 6, remote: true })
  const [renderer, setRenderer] = createSignal<InlineMathRenderer | undefined>(input.renderer)
  let markdown: MarkdownRenderable | undefined
  await render(() => {
    const math = createInlineMath(renderer)
    return (
      <markdown
        ref={(renderable) => {
          markdown = renderable
          if (input.previous) {
            renderable.inlineHook = input.previous.hook
            renderable.inlineHookFilter = input.previous.filter
          }
          math(renderable)
        }}
        syntaxStyle={SyntaxStyle.fromStyles({ default: { fg: "#ffffff" } }, output.renderer.nativeScene)}
        content={input.content}
        conceal={input.conceal ?? true}
        streaming={false}
      />
    )
  }, output.renderer)
  await output.renderOnce()
  return { ...output, setRenderer, markdown: () => markdown! }
}

test("draws inline math through the renderer and keeps other dollars", async () => {
  const output = await setup({ content: "Both $x^2$ and \\(y\\) cost $5 or $10.", renderer: upper })
  try {
    expect(output.captureCharFrame()).toContain("Both <X^2> and <Y> cost $5 or $10.")
  } finally {
    output.renderer.destroy()
  }
})

test("shows TeX that does not render as typed, with its delimiters", async () => {
  const output = await setup({ content: "Here $bad$ and \\(bad\\) stay, $a$ and $bad$ too.", renderer: upper })
  try {
    expect(output.captureCharFrame()).toContain("Here $bad$ and \\(bad\\) stay, <A> and $bad$ too.")
  } finally {
    output.renderer.destroy()
  }
})

test("leaves Markdown as typed without a renderer, and follows the renderer when it changes", async () => {
  const output = await setup({ content: "Energy is $E$." })
  try {
    expect(output.captureCharFrame()).toContain("Energy is $E$.")
    output.setRenderer(() => upper)
    await output.renderOnce()
    expect(output.captureCharFrame()).toContain("Energy is <E>.")
    output.setRenderer(() => (tex: string) => `[${tex}]`)
    await output.renderOnce()
    expect(output.captureCharFrame()).toContain("Energy is [E].")
    output.setRenderer(undefined)
    await output.renderOnce()
    expect(output.captureCharFrame()).toContain("Energy is $E$.")
  } finally {
    output.renderer.destroy()
  }
})

test("keeps the source with markers shown", async () => {
  const output = await setup({ content: "Energy is $E$.", renderer: upper, conceal: false })
  try {
    expect(output.captureCharFrame()).toContain("Energy is $E$.")
  } finally {
    output.renderer.destroy()
  }
})

test("runs after an earlier hook's filter and widens it to math", async () => {
  const seen: string[] = []
  const hook: MarkdownInlineHook = (spans, context) => {
    seen.push(context.source)
    return spans.map((span) => ({ ...span, text: span.text.replace("ses_1", "@Session") }))
  }
  const output = await setup({
    content: "Open ses_1.\n\nMath $a$.\n\nPlain text.",
    renderer: upper,
    previous: { hook, filter: ["ses_"] },
  })
  try {
    const frame = output.captureCharFrame()
    expect(frame).toContain("Open @Session.")
    expect(frame).toContain("Math <A>.")
    expect(output.markdown().inlineHookFilter).toEqual(["ses_", "$", "\\("])
    expect(seen.some((source) => source.includes("Plain text"))).toBe(false)
  } finally {
    output.renderer.destroy()
  }
})
