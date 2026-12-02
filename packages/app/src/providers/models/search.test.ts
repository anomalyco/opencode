import { expect, test } from "bun:test"
import { compareModelNames, matchesModelSearch } from "./search"

test.each([
  ["gpt 5", ["GPT-5.5"], true],
  ["gpt-5", ["GPT-5.5"], true],
  ["gpt5", ["GPT-5.5"], true],
  ["open ai", ["GPT-5.5", "gpt-5.5", "OpenAI"], true],
  ["gpt 5", ["GPT-5.5", "gpt-5.5", "OpenAI"], true],
  ["claude", ["GPT-5.5", "gpt-5.5", "OpenAI"], false],
])("matchesModelSearch(%p, %p) is %p", (query, fields, expected) => {
  expect(matchesModelSearch(query, fields)).toBe(expected)
})

test.each([
  [
    ["Opus 4.6", "Opus 4.7", "Opus 4.8", "Opus 5", "Opus 5.5"],
    ["Opus 5.5", "Opus 5", "Opus 4.8", "Opus 4.7", "Opus 4.6"],
  ],
  [
    ["GPT-5", "Claude Sonnet 4.5", "GPT-5.5", "Claude Haiku 4.5", "GPT-4.1", "Claude Opus 5.5"],
    ["Claude Haiku 4.5", "Claude Opus 5.5", "Claude Sonnet 4.5", "GPT-5.5", "GPT-5", "GPT-4.1"],
  ],
  [
    ["Gemini 2.5 Pro", "Gemini 2.5 Flash", "Gemini 3 Pro", "Qwen3 Coder 30B", "Qwen3 Coder 480B"],
    ["Gemini 3 Pro", "Gemini 2.5 Flash", "Gemini 2.5 Pro", "Qwen3 Coder 480B", "Qwen3 Coder 30B"],
  ],
])("compareModelNames lists names alphabetically and versions newest first: %p", (names, expected) => {
  expect(names.toSorted(compareModelNames)).toEqual(expected)
})
