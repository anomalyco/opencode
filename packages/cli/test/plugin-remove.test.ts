import { expect, test } from "bun:test"
import { readFile, writeFile } from "node:fs/promises"
import path from "node:path"
import { parse } from "jsonc-parser"
import { removePluginConfig } from "../src/commands/handlers/plugin/remove"
import { tmpdir } from "./fixture/tmpdir"

const target = "@example/opencode-plugin"
const keep = "@example/keep-plugin"

test("removes a legacy plugin string and preserves siblings and comments", async () => {
  await using root = await tmpdir()
  const file = path.join(root.path, "opencode.jsonc")
  const header = '// Keep this comment\n{\n  "model"  : "example/chat",\n'
  await writeFile(file, `${header}  "plugin": [${JSON.stringify(target)}, ${JSON.stringify(keep)}]\n}\n`)

  expect(await removePluginConfig(file, target)).toBe(true)
  const saved = await readFile(file, "utf8")
  expect(saved.startsWith(header)).toBe(true)
  expect(parse(saved)).toEqual({ model: "example/chat", plugin: [keep] })
  expect(saved.endsWith("\n")).toBe(true)
})

test("removes a legacy plugin tuple without touching other package options", async () => {
  await using root = await tmpdir()
  const file = path.join(root.path, "opencode.jsonc")
  const text = `{
  // Legacy plugin entries
  "plugin": [
    ["${target}", { "enabled": true }],
    ["${keep}", { "enabled": false, "nested": { "retained": true } }]
  ]
}
`
  await writeFile(file, text)

  expect(await removePluginConfig(file, target)).toBe(true)
  const saved = await readFile(file, "utf8")
  expect(saved).toContain("// Legacy plugin entries")
  expect(parse(saved)).toEqual({
    plugin: [[keep, { enabled: false, nested: { retained: true } }]],
  })
  expect(await removePluginConfig(file, target)).toBe(false)
  expect(await readFile(file, "utf8")).toBe(saved)
})

test("removes a package configured in both legacy plugin and native plugins", async () => {
  await using root = await tmpdir()
  const file = path.join(root.path, "opencode.jsonc")
  const text = `{
  // Legacy list
  "plugin": [["${target}", { "enabled": true }], "@example/legacy-keep"],
  // Native list
  "plugins": ["${target}", { "package": "@example/native-keep", "options": { "enabled": false } }]
}
`
  await writeFile(file, text)

  expect(await removePluginConfig(file, target)).toBe(true)
  const saved = await readFile(file, "utf8")
  expect(saved).toContain("// Legacy list")
  expect(saved).toContain("// Native list")
  expect(parse(saved)).toEqual({
    plugin: ["@example/legacy-keep"],
    plugins: [{ package: "@example/native-keep", options: { enabled: false } }],
  })
  expect(await removePluginConfig(file, target)).toBe(false)
})

test("preserves inline plugin list formatting", async () => {
  await using root = await tmpdir()
  const file = path.join(root.path, "opencode.json")
  await writeFile(file, `{"plugin":["${target}","${keep}"]}\n`)

  expect(await removePluginConfig(file, target)).toBe(true)
  expect(await readFile(file, "utf8")).toBe(`{"plugin":["${keep}"]}\n`)
})

test("preserves comments and layout around removed entries", async () => {
  await using root = await tmpdir()
  const file = path.join(root.path, "opencode.jsonc")
  const text = `{
  "plugin": [
    /* remove */ "${target}", // trailing note
    // keep entry
    ["${keep}", { "enabled": true }],
  ],
  "model": "example/chat"
}
`
  await writeFile(file, text)

  expect(await removePluginConfig(file, target)).toBe(true)
  const saved = await readFile(file, "utf8")
  expect(saved).toContain("/* remove */")
  expect(saved).toContain("// trailing note")
  expect(saved).toContain("// keep entry")
  expect(parse(saved, [], { allowTrailingComma: true })).toEqual({
    plugin: [[keep, { enabled: true }]],
    model: "example/chat",
  })
})

test("removes native plugin strings and objects", async () => {
  await using root = await tmpdir()
  const file = path.join(root.path, "opencode.jsonc")
  await writeFile(
    file,
    JSON.stringify(
      {
        plugins: [target, { package: target, options: { enabled: true } }, { package: keep, options: { keep: true } }],
      },
      null,
      2,
    ),
  )

  expect(await removePluginConfig(file, target)).toBe(true)
  expect(await Bun.file(file).json()).toEqual({ plugins: [{ package: keep, options: { keep: true } }] })
})

test("returns false without rewriting or creating a file when nothing matches", async () => {
  await using root = await tmpdir()
  const file = path.join(root.path, "opencode.jsonc")
  const text = `// Preserve original bytes
{
  "plugin": ["${keep}", ["${keep}", { "enabled": true }]],
  "plugins": ["${keep}"]
}
`
  await writeFile(file, text)

  expect(await removePluginConfig(file, target)).toBe(false)
  expect(await readFile(file, "utf8")).toBe(text)

  const missing = path.join(root.path, "missing.json")
  expect(await removePluginConfig(missing, target)).toBe(false)
  expect(await Bun.file(missing).exists()).toBe(false)
})

test("rejects invalid plugin lists and malformed JSON without writing", async () => {
  await using root = await tmpdir()
  const file = path.join(root.path, "opencode.jsonc")
  const cases = [
    { text: JSON.stringify({ plugin: { package: target } }), error: "Invalid plugin configuration" },
    { text: JSON.stringify({ plugin: target, plugins: [target] }), error: "Invalid plugin configuration" },
    { text: JSON.stringify({ plugins: { package: target } }), error: "Invalid plugins configuration" },
    { text: "{", error: "Invalid global configuration" },
    { text: "[]", error: "Invalid global configuration" },
  ]

  for (const item of cases) {
    await writeFile(file, item.text)
    await expect(removePluginConfig(file, target)).rejects.toThrow(`${item.error}: ${file}`)
    expect(await readFile(file, "utf8")).toBe(item.text)
  }
})
