import { expect, test } from "bun:test"
import { permissionPresentation } from "../../src/util/permission"

test("preserves permission roots and self-contained metadata", () => {
  expect(permissionPresentation({ action: "external_directory", resources: ["/*"] }).title).toBe(
    "Access external directory /",
  )
  expect(permissionPresentation({ action: "external_directory", resources: ["C:/*"] }).title).toBe(
    "Access external directory C:/",
  )
  expect(
    permissionPresentation({ action: "webfetch", resources: [], metadata: { url: "https://example.com" } }),
  ).toMatchObject({
    title: "WebFetch https://example.com",
    lines: ["URL: https://example.com"],
  })
  expect(permissionPresentation({ action: "websearch", resources: [], metadata: { query: "releases" } })).toMatchObject(
    {
      title: 'Web Search "releases"',
      lines: ["Query: releases"],
    },
  )
  expect(
    permissionPresentation({
      action: "artifact_publish",
      resources: ["console:opencode.ai:org_1:private"],
      metadata: {
        title: "Report",
        provider: "console",
        destination: "console:opencode.ai:org_1",
        visibility: "private",
      },
    }),
  ).toMatchObject({ title: 'Publish "Report" to console:opencode.ai:org_1 (private)', lines: [] })
})

test("lists a tool's arguments one line each", () => {
  const present = (metadata: unknown, input?: unknown) =>
    permissionPresentation({ action: "tracker_create_issue", resources: ["*"], metadata, input })

  expect(
    present({
      input: { title: "one\r\ntwo", estimate: 3, notify: false, parent: null, labels: ["a\nb"], by: { id: 1 } },
    }),
  ).toEqual({
    icon: "⚙",
    title: "Call tool tracker_create_issue",
    lines: ["Tool: tracker_create_issue"],
    args: [
      { key: "title", value: "one two" },
      { key: "estimate", value: "3" },
      { key: "notify", value: "false" },
      { key: "parent", value: "null" },
      { key: "labels", value: '["a\\nb"]' },
      { key: "by", value: '{"id":1}' },
    ],
  })
  expect(present({ input: { from: "request" } }, { from: "call" }).args).toEqual([{ key: "from", value: "request" }])
  expect(present({}, { from: "call" }).args).toEqual([{ key: "from", value: "call" }])
})

test("cuts long and numerous arguments", () => {
  const present = (input: unknown) => permissionPresentation({ action: "tool", resources: [], metadata: { input } })

  expect(present({ fits: "x".repeat(200), long: "x".repeat(201) }).args).toEqual([
    { key: "fits", value: "x".repeat(200) },
    { key: "long", value: "x".repeat(199) + "…" },
  ])
  const many = (count: number) =>
    Object.fromEntries(Array.from({ length: count }, (_, index) => [`arg${index}`, index]))
  expect(present(many(12)).args).toHaveLength(12)
  expect(present(many(12)).argsOmitted).toBeUndefined()
  expect(present(many(15)).args).toHaveLength(12)
  expect(present(many(15)).argsOmitted).toBe(3)
})

test.each([undefined, null, "text", 3, ["a"], {}])("has no argument rows for the input %p", (input) => {
  expect(permissionPresentation({ action: "tool", resources: [], metadata: { input } })).toEqual({
    icon: "⚙",
    title: "Call tool tool",
    lines: ["Tool: tool"],
  })
})

test("leaves out the arguments shown elsewhere, before it counts the rest", () => {
  const present = (input: unknown, shown?: string[]) =>
    permissionPresentation({ action: "tool", resources: ["*"], metadata: { input }, shown })

  expect(present({ title: "one", estimate: 3 }, ["title"]).args).toEqual([{ key: "estimate", value: "3" }])
  expect(present({ title: "one" }, ["title"])).not.toHaveProperty("args")
  expect(present({ title: "one" }, ["other"]).args).toEqual([{ key: "title", value: "one" }])

  const input = Object.fromEntries(Array.from({ length: 14 }, (_, index) => [`arg${index}`, index]))
  expect(present(input).argsOmitted).toBe(2)
  const filtered = present(input, ["arg0", "arg1"])
  expect(filtered.args?.map((arg) => arg.key)).toEqual(Array.from({ length: 12 }, (_, index) => `arg${index + 2}`))
  expect(filtered.argsOmitted).toBeUndefined()
})
