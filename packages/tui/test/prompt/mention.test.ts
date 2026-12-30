import { expect, test } from "bun:test"
import { measureEditText } from "@opentui/core"
import type { PromptInput } from "@opencode/schema"
import {
  expandPromptInputPastedText,
  promptMentionsToCells,
  realignPromptInputMentions,
  realignPromptMentions,
  currentSkillMentions,
  typedSkillMentions,
} from "../../src/prompt/mention"

const realign = (content: string, mentions: Parameters<typeof realignPromptMentions>[1]) =>
  realignPromptMentions(content, mentions, "unicode")

test("realigns reordered, duplicate, deleted, and prefix-related mentions", () => {
  const mentions = [
    { start: 0, end: 4, text: "@one" },
    { start: 5, end: 10, text: "@same" },
    { start: 11, end: 15, text: "@two" },
    { start: 16, end: 21, text: "@same" },
    { start: 22, end: 27, text: "@gone" },
  ]
  const before = structuredClone(mentions)
  expect(realign("@two @same @one @same", mentions)).toEqual([
    { start: 11, end: 15, text: "@one" },
    { start: 5, end: 10, text: "@same" },
    { start: 0, end: 4, text: "@two" },
    { start: 16, end: 21, text: "@same" },
    undefined,
  ])
  expect(mentions).toEqual(before)
  expect(
    realign("@foobar @foo", [
      { start: 0, end: 4, text: "@foo" },
      { start: 5, end: 12, text: "@foobar" },
    ]),
  ).toEqual([
    { start: 8, end: 12, text: "@foo" },
    { start: 0, end: 7, text: "@foobar" },
  ])
  expect(
    realign("@foobar @foobar", [
      { start: 0, end: 4, text: "@foo" },
      { start: 13, end: 20, text: "@foobar" },
    ]),
  ).toEqual([undefined, { start: 8, end: 15, text: "@foobar" }])
  expect(
    realign("@same @same", [
      { start: 100, end: 105, text: "@same" },
      { start: 4, end: 9, text: "@same" },
    ]),
  ).toEqual([
    { start: 6, end: 11, text: "@same" },
    { start: 0, end: 5, text: "@same" },
  ])
})

test("realigns mixed prompt attachments without mutation", () => {
  const input = {
    text: "@file @gone @agent",
    files: [
      { uri: "file:///file", mention: { start: 0, end: 5, text: "@file" } },
      { uri: "data:image/png;base64,YWJj", name: "image.png" },
      { uri: "file:///gone", mention: { start: 6, end: 11, text: "@gone" } },
    ],
    agents: [{ name: "agent", mention: { start: 12, end: 18, text: "@agent" } }],
  } satisfies PromptInput.Prompt
  const before = structuredClone(input)
  const output = realignPromptInputMentions("@agent then @file", input, "unicode")
  expect(output).toEqual({
    text: "@agent then @file",
    files: [
      { uri: "file:///file", mention: { start: 12, end: 17, text: "@file" } },
      { uri: "data:image/png;base64,YWJj", name: "image.png", mention: undefined },
    ],
    agents: [{ name: "agent", mention: { start: 0, end: 6, text: "@agent" } }],
  })
  expect(input).toEqual(before)
  expect(output.files).not.toBe(input.files)
  expect(output.agents).not.toBe(input.agents)
})

test.each(["wcwidth", "unicode"] as const)("shifts mention hints past pasted text under %s", (widthMethod) => {
  const measure = (text: string) => measureEditText(text, { widthMethod })
  const input = {
    text: "[Pasted text #1] @same @same",
    files: [{ uri: "file:///same", mention: { start: 23, end: 28, text: "@same" } }],
  } satisfies PromptInput.Prompt
  const expanded = expandPromptInputPastedText(
    input,
    [{ text: "a\tmuch 中文👨‍👩‍👧 longer\fpasted\r\nvalue", source: { start: 0, end: 16 } }],
    widthMethod,
  )
  const mention = {
    start: measure(expanded.text.slice(0, -5)),
    end: measure(expanded.text),
    text: "@same",
  }
  expect(expanded.files?.[0]?.mention).toEqual(mention)
  expect(realignPromptInputMentions(expanded.text, expanded, widthMethod).files?.[0]?.mention).toEqual(mention)
})

// The web composer writes string indexes, the TUI writes cells; in "\t中 @f x" they are 3..5 and 5..7.
test.each([
  ["string indexes", "\t中 @f x", "@f", 3, 5, 5, 7],
  ["cells", "\t中 @f x", "@f", 5, 7, 5, 7],
  ["ASCII", "see @f x", "@f", 4, 6, 4, 6],
  // "@@" is at string index 2 and at cell 2.
  ["either unit, cells first", "\t@@@", "@@", 2, 4, 2, 4],
  ["neither unit", "\t中 @f x", "@f", 0, 2, 0, 2],
])("restored mentions in %s come back in cells", (_, text, label, start, end, cellStart, cellEnd) => {
  const mention = { start, end, text: label }
  const prompt = { text, files: [{ uri: "file:///f", mention }], agents: [{ name: "f", mention }] }
  const cells = { start: cellStart, end: cellEnd, text: label }
  expect(promptMentionsToCells(prompt, "unicode")).toEqual({
    text,
    files: [{ uri: "file:///f", mention: cells }],
    agents: [{ name: "f", mention: cells }],
  })
})

test("finds skills typed as @skill-id without the popup", () => {
  const typed = (text: string, prompt: Partial<PromptInput.Prompt> = {}) =>
    typedSkillMentions({ text, ...prompt } as PromptInput.Prompt, ["triage", "audit"], "unicode")
  expect(typed("@triage https://example.com")).toEqual([
    { id: "triage", mention: { start: 0, end: 7, text: "@triage" } },
  ])
  expect(typed("check @audit and @triage, then @audit")).toEqual([
    { id: "audit", mention: { start: 6, end: 12, text: "@audit" } },
    { id: "triage", mention: { start: 17, end: 24, text: "@triage" } },
  ])
  expect(typed("use @triage.")).toEqual([{ id: "triage", mention: { start: 4, end: 11, text: "@triage" } }])
  expect(typedSkillMentions({ text: "@v1.2 @v1.2." } as PromptInput.Prompt, ["v1.2"], "unicode")).toEqual([
    { id: "v1.2", mention: { start: 0, end: 5, text: "@v1.2" } },
  ])
  expect(typed("@tri @triagex me@triage @unknown")).toEqual([])
  const picked = {
    skills: [{ id: "triage", mention: { start: 0, end: 7, text: "@triage" } }],
  } as unknown as Partial<PromptInput.Prompt>
  expect(typed("@triage @triage", picked)).toEqual([])
  const file = { files: [{ mention: { start: 0, end: 7, text: "@triage" } }] } as unknown as Partial<PromptInput.Prompt>
  expect(typed("@triage", file)).toEqual([])
})

test("a picked skill extended into a longer skill ID is replaced by the typed one", () => {
  const ids = ["grill-me", "grill-me-html"]
  const cell = (text: string) => measureEditText(text, { widthMethod: "unicode" })
  const picked = { id: "grill-me", mention: { start: 0, end: 9, text: "@grill-me" } }
  const prompt = { text: "@grill-me-html review this", skills: [picked] } as unknown as PromptInput.Prompt
  expect(currentSkillMentions(prompt, [picked], ids, "unicode")).toEqual([])
  expect(typedSkillMentions(prompt, ids, "unicode")).toEqual([
    { id: "grill-me-html", mention: { start: 0, end: 14, text: "@grill-me-html" } },
  ])
  // An unchanged chip, one followed by punctuation, or one extended into unknown text keeps its skill.
  for (const text of ["@grill-me review", "@grill-me, review", "@grill-mex review"])
    expect(currentSkillMentions({ text }, [picked], ids, "unicode")).toEqual([picked])

  // Cell offsets after a tab and wide character, with prose punctuation after the longer skill ID.
  const prefix = "\t中 "
  const start = cell(prefix)
  const widePicked = {
    id: "grill-me",
    mention: { start, end: start + cell("@grill-me"), text: "@grill-me" },
  }
  const widePrompt = { text: prefix + "@grill-me-html, review", skills: [widePicked] } as unknown as PromptInput.Prompt
  expect(currentSkillMentions(widePrompt, [widePicked], ids, "unicode")).toEqual([])
  expect(typedSkillMentions(widePrompt, ids, "unicode")).toEqual([
    {
      id: "grill-me-html",
      mention: { start, end: start + cell("@grill-me-html"), text: "@grill-me-html" },
    },
  ])

  // The longer skill already picked stays once; a second plain-typed shorter skill still attaches.
  const duplicateText = "@grill-me-html and @grill-me-html"
  const long = {
    id: "grill-me-html",
    mention: {
      start: cell("@grill-me-html and "),
      end: cell(duplicateText),
      text: "@grill-me-html",
    },
  }
  const duplicate = { text: duplicateText, skills: [picked, long] } as unknown as PromptInput.Prompt
  expect(currentSkillMentions(duplicate, [picked, long], ids, "unicode")).toEqual([long])
  expect(typedSkillMentions(duplicate, ids, "unicode")).toEqual([])
  const second = { text: "@grill-me-html and @grill-me", skills: [picked] } as unknown as PromptInput.Prompt
  expect(typedSkillMentions(second, ids, "unicode")).toEqual([
    { id: "grill-me-html", mention: { start: 0, end: 14, text: "@grill-me-html" } },
    {
      id: "grill-me",
      mention: { start: cell("@grill-me-html and "), end: cell("@grill-me-html and @grill-me"), text: "@grill-me" },
    },
  ])
})
