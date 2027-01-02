import { expect, test } from "bun:test"
import { MAX_FRECENCY_ENTRIES, parseFrecency } from "../../src/prompt/frecency"
import { MAX_STASH_ENTRIES, parsePromptStash } from "../../src/prompt/stash"

test("stash JSONL skips corruption and retains newest entries", () => {
  const entries = Array.from({ length: MAX_STASH_ENTRIES + 2 }, (_, index) =>
    JSON.stringify({ prompt: { text: String(index), files: [], agents: [], pasted: [] }, timestamp: index }),
  )
  entries.splice(2, 0, "broken")
  const result = parsePromptStash(entries.join("\n"))
  expect(result).toHaveLength(MAX_STASH_ENTRIES)
  expect(result[0]?.prompt.text).toBe("2")
})

test("frecency JSONL skips corruption, keeps latest path state, and limits entries", () => {
  const entries = Array.from({ length: MAX_FRECENCY_ENTRIES + 1 }, (_, index) =>
    JSON.stringify({ path: String(index), frequency: 1, lastOpen: index }),
  )
  entries.push("broken", JSON.stringify({ path: "1000", frequency: 2, lastOpen: 2000 }))
  const result = parseFrecency(entries.join("\n"))
  expect(result).toHaveLength(MAX_FRECENCY_ENTRIES)
  expect(result[0]).toEqual({ path: "1000", frequency: 2, lastOpen: 2000 })
  expect(result.some((entry) => entry.path === "0")).toBe(false)
})

test("frecency JSONL skips lines that are not valid entries", () => {
  const valid = { path: "/a", frequency: 1, lastOpen: 10, extra: true }
  const invalid = [
    null,
    5,
    "text",
    [],
    {},
    { path: 1, frequency: 1, lastOpen: 20 },
    { path: "/b", frequency: "1", lastOpen: 20 },
    { path: "/b", frequency: 1 },
    { path: "/a", frequency: 2, lastOpen: null },
  ].map((value) => JSON.stringify(value))
  // JSON.parse reads an overflowing number as Infinity.
  const text = [JSON.stringify(valid), ...invalid, '{"path":"/b","frequency":1,"lastOpen":1e999}'].join("\n")
  expect(parseFrecency(text)).toEqual([valid])
})

test("frecency JSONL keeps any path and the file's order when lastOpen ties", () => {
  const entries = ["/z", "1", "__proto__"].map((path) => ({ path, frequency: 1, lastOpen: 20 }))
  expect(parseFrecency(entries.map((entry) => JSON.stringify(entry)).join("\n"))).toEqual(entries)
})
