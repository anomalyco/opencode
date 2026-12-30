import { describe, expect, test } from "bun:test"
import { ConfigMarkdown } from "@opencode/core/config/markdown"

const invalidYaml = `---
description: Use when the user needs to crawl pages. Keywords: crawl, scrape
---
body`

describe("ConfigMarkdown.parse", () => {
  test("recovers unquoted-colon frontmatter via the sanitize fallback", () => {
    const parsed = ConfigMarkdown.parse(invalidYaml)
    expect(parsed.data.description).toBe("Use when the user needs to crawl pages. Keywords: crawl, scrape")
    expect(parsed.content.trim()).toBe("body")
  })

  test("recovers a frontmatter value that starts with a bracketed tag", () => {
    const parsed = ConfigMarkdown.parse("---\ndescription: [Team] Does a thing\ntools: [read, edit]\n---\nbody")
    expect(parsed.data.description).toBe("[Team] Does a thing")
    expect(parsed.data.tools).toEqual(["read", "edit"])
  })

  test("repairs values under hyphenated and dotted keys", () => {
    const parsed = ConfigMarkdown.parse(
      "---\nname: git-review\nargument-hint: [file:line] target\ntools.read: Read files. Scope: src\n---\nbody",
    )
    expect(parsed.data["argument-hint"]).toBe("[file:line] target")
    expect(parsed.data["tools.read"]).toBe("Read files. Scope: src")
    expect(parsed.content.trim()).toBe("body")
  })

  test("recovers values without a colon that start with a YAML indicator", () => {
    const parsed = ConfigMarkdown.parse(`---
name: bisect
description: \`git bisect\` helper
summary: @scope helper
note: *important* step
hint: % done
prompt: |- # see: docs
  Review carefully.
---
body`)
    expect(parsed.data.name).toBe("bisect")
    expect(parsed.data.description).toBe("`git bisect` helper")
    expect(parsed.data.summary).toBe("@scope helper")
    expect(parsed.data.note).toBe("*important* step")
    expect(parsed.data.hint).toBe("% done")
    expect(parsed.data.prompt).toBe("Review carefully.")
    expect(parsed.content.trim()).toBe("body")
  })

  test("recovers values that start with a quoted word", () => {
    const parsed = ConfigMarkdown.parse(`---
description: "Ship it" checklist for releases
summary: 'Fast' code reviewer
note: "Review": checks code
hint: "say \\"hi\\"" politely
owner: 'User''s' follow up
---
body`)
    expect(parsed.data.description).toBe('"Ship it" checklist for releases')
    expect(parsed.data.summary).toBe("'Fast' code reviewer")
    expect(parsed.data.note).toBe('"Review": checks code')
    expect(parsed.data.hint).toBe('"say \\"hi\\"" politely')
    expect(parsed.data.owner).toBe("'User''s' follow up")
    expect(parsed.content.trim()).toBe("body")
  })

  test("preserves quoted values when repairing another field", () => {
    const parsed = ConfigMarkdown.parse(`---
description: Review changes. Keywords: review, audit
summary: "Ship: it" # comment: with colon
note: 'User''s
  "own" checklist'
hint: "say \\"hi\\"
  politely"
usage: 'Use before a release.
Example: "ship it" and deploy
Run: build: all'
---
body`)
    expect(parsed.data.description).toBe("Review changes. Keywords: review, audit")
    expect(parsed.data.summary).toBe("Ship: it")
    expect(parsed.data.note).toBe('User\'s "own" checklist')
    expect(parsed.data.hint).toBe('say "hi" politely')
    expect(parsed.data.usage).toBe('Use before a release. Example: "ship it" and deploy Run: build: all')
  })

  test("preserves flow mappings and flow sequences when repairing another field", () => {
    const parsed = ConfigMarkdown.parse(`---
description: Review changes. Keywords: review, audit
model: { providerID: example, model: chat, variant: high }
tools: { edit: false }
metadata: { "opencode/autoinvoke": false }
permissions: [{ action: edit, resource: "*", effect: deny }]
---
body`)
    expect(parsed.data.description).toBe("Review changes. Keywords: review, audit")
    expect(parsed.data.model).toEqual({ providerID: "example", model: "chat", variant: "high" })
    expect(parsed.data.tools).toEqual({ edit: false })
    expect(parsed.data.metadata).toEqual({ "opencode/autoinvoke": false })
    expect(parsed.data.permissions).toEqual([{ action: "edit", resource: "*", effect: "deny" }])
    expect(parsed.content.trim()).toBe("body")
  })

  test("preserves nested flow collections, quoted delimiters, and inline comments during repair", () => {
    const parsed = ConfigMarkdown.parse(`---
description: Review changes. Keywords: review, audit
nested: [[read], [edit]]
tools: [read, edit] # comment: with colon
quoted: ["a]b", 'c''}d', don't]
---
body`)
    expect(parsed.data.description).toBe("Review changes. Keywords: review, audit")
    expect(parsed.data.nested).toEqual([["read"], ["edit"]])
    expect(parsed.data.tools).toEqual(["read", "edit"])
    expect(parsed.data.quoted).toEqual(["a]b", "c'}d", "don't"])
  })

  test("preserves multi-line flow collections while repairing fields before and after", () => {
    const parsed = ConfigMarkdown.parse(`---
description: Review changes. Keywords: review, audit
model: { providerID: example, # note: don't close } here
  model: chat,
  variant: high
} # trailing: comment
permissions: [{ action: edit,
resource: "*",
effect: deny }]
note: Remember: check tests
---
body`)
    expect(parsed.data.description).toBe("Review changes. Keywords: review, audit")
    expect(parsed.data.model).toEqual({ providerID: "example", model: "chat", variant: "high" })
    expect(parsed.data.permissions).toEqual([{ action: "edit", resource: "*", effect: "deny" }])
    expect(parsed.data.note).toBe("Remember: check tests")
  })

  test("recovers leading bracketed and braced tags with colons or apostrophes", () => {
    const parsed = ConfigMarkdown.parse(`---
description: [Team: Core] Does a thing
summary: {Team} Review changes
owner: [User's] Follow up
model: { providerID: example, model: chat }
---
body`)
    expect(parsed.data.description).toBe("[Team: Core] Does a thing")
    expect(parsed.data.summary).toBe("{Team} Review changes")
    expect(parsed.data.owner).toBe("[User's] Follow up")
    expect(parsed.data.model).toEqual({ providerID: "example", model: "chat" })
  })

  test("preserves flow collections with CRLF line endings during repair", () => {
    const parsed = ConfigMarkdown.parse(
      "---\r\ndescription: Review changes. Keywords: review, audit\r\nmodel: { providerID: example, model: chat }\r\n---\r\nbody",
    )
    expect(parsed.data.description).toBe("Review changes. Keywords: review, audit")
    expect(parsed.data.model).toEqual({ providerID: "example", model: "chat" })
  })

  test("keeps block scalar headers with commented colons during repair", () => {
    const parsed = ConfigMarkdown.parse(`---
description: Review changes. Keywords: review, audit
prompt: |- # see: docs
  Review carefully.
---
body`)
    expect(parsed.data.description).toBe("Review changes. Keywords: review, audit")
    expect(parsed.data.prompt).toBe("Review carefully.")
  })

  test("still throws on unclosed or mismatched flow collections", () => {
    expect(() => ConfigMarkdown.parse("---\nmodel: { providerID: example\n---\nbody")).toThrow()
    expect(() => ConfigMarkdown.parse("---\ndescription: [Tag} text\n---\nbody")).toThrow()
  })

  test("still throws on unterminated quoted values", () => {
    expect(() => ConfigMarkdown.parse('---\ndescription: "Ship it\n---\nbody')).toThrow()
    expect(() => ConfigMarkdown.parse("---\ndescription: 'User''s guide\n---\nbody")).toThrow()
  })

  test("recovers the same content again after a previous failed parse", () => {
    // gray-matter caches by content before parsing; a poisoned entry used to
    // make every later parse of the same text return silently without data.
    expect(() => ConfigMarkdown.parse("---\ndescription: [unclosed\n---\nbody")).toThrow()
    const parsed = ConfigMarkdown.parse(invalidYaml)
    expect(parsed.data.description).toBe("Use when the user needs to crawl pages. Keywords: crawl, scrape")
  })

  test("keeps throwing for the same unparseable content on every call", () => {
    const input = "---\ndescription: [unclosed\n---\nbody"
    expect(() => ConfigMarkdown.parse(input)).toThrow()
    expect(() => ConfigMarkdown.parse(input)).toThrow()
  })

  test("parses plain content without frontmatter", () => {
    const parsed = ConfigMarkdown.parse("just body")
    expect(parsed.content).toBe("just body")
    expect(parsed.data).toEqual({})
  })
})
