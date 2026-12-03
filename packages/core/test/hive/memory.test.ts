import { describe, expect, test } from "bun:test"
import fs from "fs/promises"
import path from "path"
import { HiveMemoryDigest } from "../../src/hive/memory/digest"
import { HiveMemoryNotes } from "../../src/hive/memory/notes"
import { HiveMemoryOpenSpec } from "../../src/hive/memory/openspec"
import { HiveMemoryState } from "../../src/hive/memory/state"
import { HiveMemoryTouched } from "../../src/hive/memory/touched"
import { HiveMemoryVault } from "../../src/hive/memory/vault"
import { git, initRepo } from "../fixture/git"
import { tmpdir } from "../fixture/tmpdir"

const now = new Date("2026-12-01T10:00:00.000Z")

async function project() {
  const tmp = await tmpdir()
  await initRepo(tmp.path)
  const write = async (file: string, content: string) => {
    await fs.mkdir(path.dirname(path.join(tmp.path, file)), { recursive: true })
    await Bun.write(path.join(tmp.path, file), content)
  }
  await write("src/tool/a.ts", 'import { b } from "../util/b.js"\nexport const a = 1\nexport async function run() {}\nexport * as Ns from "./ns.js"\n')
  await write("src/tool/ns.ts", "export interface Shape {}\nexport type Alias = string\nexport enum Color { Red }\n")
  await write("src/util/b.ts", "export const b = 2\n")
  await write("src/util/ignored.ts", "export const hidden = 1\n")
  await write(".gitignore", "ignored.ts\n")
  await write("docs/readme.md", "hello\n")
  await git(tmp.path, "add", "-A")
  await git(tmp.path, "commit", "-m", "init")
  return { tmp, write }
}

describe("vault", () => {
  test("creates the skeleton and excludes .hive once", async () => {
    const { tmp } = await project()
    await using _ = tmp
    await HiveMemoryVault.ensure(tmp.path)
    await HiveMemoryVault.ensure(tmp.path)
    const vault = HiveMemoryVault.paths(tmp.path)
    expect(await Bun.file(vault.app).json()).toEqual({
      userIgnoreFilters: ["node_modules/", "dist/", "build/", ".git/"],
    })
    for (const dir of [vault.modules, vault.specs, vault.changes]) expect((await fs.stat(dir)).isDirectory()).toBe(true)
    const exclude = await Bun.file(path.join(tmp.path, ".git", "info", "exclude")).text()
    expect(exclude.split("\n").filter((line) => line === ".hive/")).toHaveLength(1)
    expect((await Bun.$`git -C ${tmp.path} status --porcelain`.text()).trim()).toBe("")
  })

  test("works outside a git repository", async () => {
    await using tmp = await tmpdir()
    await HiveMemoryVault.ensure(tmp.path)
    expect(await Bun.file(HiveMemoryVault.paths(tmp.path).history).exists()).toBe(true)
  })
})

describe("touched", () => {
  test("extracts paths from file tools and patches", () => {
    expect(HiveMemoryTouched.pathsOf("read", { path: "src/a.ts" }, "/p")).toEqual(["/p/src/a.ts"])
    expect(HiveMemoryTouched.pathsOf("bash", { path: "src/a.ts" }, "/p")).toEqual([])
    expect(
      HiveMemoryTouched.pathsOf(
        "patch",
        { patchText: "*** Begin Patch\n*** Add File: x/new.ts\n+a\n*** Update File: y/old.ts\n*** Move to: z/moved.ts\n*** End Patch" },
        "/p",
      ),
    ).toEqual(["/p/x/new.ts", "/p/y/old.ts", "/p/z/moved.ts"])
  })

  test("maps files and directories to folders inside the root", async () => {
    await using tmp = await tmpdir()
    await fs.mkdir(path.join(tmp.path, "src/x"), { recursive: true })
    expect(await HiveMemoryTouched.folderOf(tmp.path, path.join(tmp.path, "src/x"))).toBe("src/x")
    expect(await HiveMemoryTouched.folderOf(tmp.path, path.join(tmp.path, "src/x/gone.ts"))).toBe("src/x")
    expect(await HiveMemoryTouched.folderOf(tmp.path, path.join(tmp.path, "top.ts"))).toBe("")
    expect(await HiveMemoryTouched.folderOf(tmp.path, path.join(tmp.path, "node_modules/p/i.js"))).toBeUndefined()
    expect(await HiveMemoryTouched.folderOf(tmp.path, path.join(tmp.path, ".hive/modules/a.md"))).toBeUndefined()
    expect(await HiveMemoryTouched.folderOf(tmp.path, path.resolve(tmp.path, "..", "elsewhere/a.ts"))).toBeUndefined()
    expect(HiveMemoryTouched.isHiveAgent("hive/swarm/scout")).toBe(true)
    expect(HiveMemoryTouched.isHiveAgent("build")).toBe(false)
    expect(HiveMemoryTouched.swarmOf("hive/swarm/scout")).toBe("swarm")
  })
})

describe("notes", () => {
  test("exports regex", () => {
    expect(
      HiveMemoryNotes.exportsOf(
        "export const z = 1\nexport default x\nexport abstract class K {}\nexport declare function f(): void\nconst q = 1\n  export const indented = 1\nexport * as Ns from './n'\n",
      ),
    ).toEqual(["K", "Ns", "f", "z"])
  })

  test("writes a full note for touched folders and stubs for import neighbours, git-visible files only", async () => {
    const { tmp, write } = await project()
    await using _ = tmp
    await HiveMemoryVault.ensure(tmp.path)
    await write("src/util/untracked.ts", "export const fresh = 1\n")
    const changed = await HiveMemoryNotes.rebuild({ root: tmp.path, now, touched: new Set(["src/tool"]) })
    const modules = HiveMemoryVault.paths(tmp.path).modules
    expect(changed.map((file) => path.basename(file))).toEqual(["src.tool.md", "src.util.md"])

    const full = await Bun.file(path.join(modules, "src.tool.md")).text()
    expect(full).toBe(`---
title: "src/tool"
type: module
path: "src/tool"
updated: 2026-12-01T10:00:00.000Z
tags: [hive, module]
---

# src/tool

## Files
- \`a.ts\`
  - exports: \`Ns\`, \`a\`, \`run\`
- \`ns.ts\`
  - exports: \`Alias\`, \`Color\`, \`Shape\`

## Imports
- [[src.util]]
`)
    const stub = await Bun.file(path.join(modules, "src.util.md")).text()
    expect(stub).toContain("type: stub")
    expect(stub).toContain("- [[src.tool]]")
    expect(stub).not.toContain("exports")
  })

  test("is deterministic and keeps updated stable when nothing else changed", async () => {
    const { tmp } = await project()
    await using _ = tmp
    await HiveMemoryVault.ensure(tmp.path)
    await HiveMemoryNotes.rebuild({ root: tmp.path, now, touched: new Set(["src/tool"]) })
    const file = path.join(HiveMemoryVault.paths(tmp.path).modules, "src.tool.md")
    const before = await Bun.file(file).text()
    const again = await HiveMemoryNotes.rebuild({
      root: tmp.path,
      now: new Date("2027-01-01T00:00:00.000Z"),
      touched: new Set(["src/tool"]),
    })
    expect(again).toEqual([])
    expect(await Bun.file(file).text()).toBe(before)
  })

  test("a touched folder replaces its stub with a full note and the stub never overwrites a full note", async () => {
    const { tmp } = await project()
    await using _ = tmp
    await HiveMemoryVault.ensure(tmp.path)
    const modules = HiveMemoryVault.paths(tmp.path).modules
    await HiveMemoryNotes.rebuild({ root: tmp.path, now, touched: new Set(["src/tool"]) })
    await HiveMemoryNotes.rebuild({ root: tmp.path, now, touched: new Set(["src/util"]) })
    expect(await Bun.file(path.join(modules, "src.util.md")).text()).toContain("type: module")
    await HiveMemoryNotes.rebuild({ root: tmp.path, now, touched: new Set(["src/tool"]) })
    expect(await Bun.file(path.join(modules, "src.util.md")).text()).toContain("type: module")
  })

  test("a root folder note is _root", async () => {
    const { tmp } = await project()
    await using _ = tmp
    await HiveMemoryVault.ensure(tmp.path)
    await HiveMemoryNotes.rebuild({ root: tmp.path, now, touched: new Set([""]) })
    expect(await Bun.file(path.join(HiveMemoryVault.paths(tmp.path).modules, "_root.md")).exists()).toBe(true)
  })

  test("STATE.md indexes modules, specs and recent history", async () => {
    const { tmp } = await project()
    await using _ = tmp
    await HiveMemoryVault.ensure(tmp.path)
    await HiveMemoryNotes.rebuild({ root: tmp.path, now, touched: new Set(["src/tool"]) })
    await HiveMemoryVault.writeState(tmp.path, { swarm: "alpha" })
    await fs.mkdir(path.join(HiveMemoryVault.paths(tmp.path).specs, "auth"), { recursive: true })
    for (let index = 0; index < 12; index++)
      await HiveMemoryVault.appendHistory(tmp.path, { date: now, note: `n${index}`, summary: `change ${index}` })
    expect(await HiveMemoryState.write(tmp.path, now)).toBe(true)
    const state = await Bun.file(HiveMemoryVault.paths(tmp.path).stateFile).text()
    expect(state).toContain("## Active swarm\nalpha")
    expect(state).toContain("- [[src.tool]]\n- [[src.util]]")
    expect(state).toContain("- [[openspec/specs/auth/spec]]")
    expect(state).not.toContain("[[n1]]")
    expect(state).toContain("[[n2]] change 2")
    expect(state).toContain("[[n11]] change 11")
    expect(await HiveMemoryState.write(tmp.path, new Date("2030-01-01T00:00:00.000Z"))).toBe(false)
  })
})

describe("digests", () => {
  const text = `Done.\n<scout_digest target="src/tool">\nfiles: a.ts\n</scout_digest>\nnotes <research_brief target='src/util/b.ts'>x ### y</research_brief>`

  test("extracts blocks verbatim with their targets", () => {
    const blocks = HiveMemoryDigest.extract(text)
    expect(blocks.map((block) => [block.kind, block.target])).toEqual([
      ["scout_digest", "src/tool"],
      ["research_brief", "src/util/b.ts"],
    ])
    expect(blocks[0].raw).toBe('<scout_digest target="src/tool">\nfiles: a.ts\n</scout_digest>')
  })

  test("resolves targets, falling back to mentioned paths", async () => {
    const { tmp } = await project()
    await using _ = tmp
    const [first, second] = HiveMemoryDigest.extract(text)
    expect(await HiveMemoryDigest.folders(tmp.path, first)).toEqual(["src/tool"])
    expect(await HiveMemoryDigest.folders(tmp.path, second)).toEqual(["src/util"])
    const loose = HiveMemoryDigest.extract("<scout_digest>see src/tool/a.ts and docs/readme.md and nope/x.ts</scout_digest>")[0]
    expect(await HiveMemoryDigest.folders(tmp.path, loose)).toEqual(["docs", "src/tool"])
  })

  test("stores digests, marks them stale when files change, drops them at the next rebuild", async () => {
    const { tmp, write } = await project()
    await using _ = tmp
    await HiveMemoryVault.ensure(tmp.path)
    const modules = HiveMemoryVault.paths(tmp.path).modules
    const file = path.join(modules, "src.tool.md")
    const block = HiveMemoryDigest.extract(text)[0]
    const ts = new Date(Date.now() + 60_000).toISOString()
    const stored = { ts, kind: block.kind, raw: block.raw, stale: false }
    await HiveMemoryNotes.rebuild({
      root: tmp.path,
      now,
      touched: new Set(["src/tool"]),
      digests: new Map([["src/tool", [stored]]]),
    })
    const note = await Bun.file(file).text()
    expect(note).toContain(`## Digests\n\n### ${ts} scout_digest\n\n${block.raw}`)
    expect(HiveMemoryDigest.parse(note)).toEqual([stored])

    // File mtime (now) is older than the digest timestamp: still fresh after a rebuild.
    await HiveMemoryNotes.rebuild({ root: tmp.path, now, touched: new Set(["src/tool"]) })
    expect(HiveMemoryDigest.parse(await Bun.file(file).text())[0].stale).toBe(false)

    // Backdate the digest so the files are newer than it.
    await Bun.write(file, note.replace(ts, "2020-01-01T00:00:00.000Z"))
    await HiveMemoryNotes.markStale(tmp.path, now)
    const marked = HiveMemoryDigest.parse(await Bun.file(file).text())
    expect(marked).toHaveLength(1)
    expect(marked[0].stale).toBe(true)
    expect(await Bun.file(file).text()).toContain("stale: true")

    await write("src/tool/a.ts", "export const a = 3\n")
    await HiveMemoryNotes.rebuild({ root: tmp.path, now, touched: new Set(["src/tool"]) })
    const after = await Bun.file(file).text()
    expect(after).not.toContain("## Digests")
    expect(after).not.toContain("scout_digest")
  })
})

describe("note frontmatter", () => {
  test("markStale ignores a path folder outside the project", async () => {
    const { tmp } = await project()
    await using _ = tmp
    await using outside = await tmpdir()
    await Bun.write(path.join(outside.path, "x.ts"), "export const x = 1\n")
    await HiveMemoryVault.ensure(tmp.path)
    const modules = HiveMemoryVault.paths(tmp.path).modules
    const block = HiveMemoryDigest.extract(`<scout_digest target="src/tool">\nfiles: a.ts\n</scout_digest>`)[0]
    const ts = new Date(Date.now() + 60_000).toISOString()
    const stored = { ts, kind: block.kind, raw: block.raw, stale: false }
    await HiveMemoryNotes.rebuild({ root: tmp.path, now, touched: new Set(["src/tool"]), digests: new Map([["src/tool", [stored]]]) })
    // Backdated, so every folder's files are newer than the digest and a scanned note would be marked stale.
    const original = (await Bun.file(path.join(modules, "src.tool.md")).text()).replace(ts, "2020-01-01T00:00:00.000Z")
    const escapes = ["../outside", path.relative(tmp.path, outside.path), outside.path, "src/../../outside"]
    for (const [index, folder] of escapes.entries()) {
      const file = path.join(modules, `evil${index}.md`)
      await Bun.write(file, original.replace(/^path: .*$/m, `path: ${JSON.stringify(folder)}`))
      const before = await Bun.file(file).text()
      expect(await HiveMemoryNotes.markStale(tmp.path, now)).not.toContain(file)
      expect(await Bun.file(file).text()).toBe(before)
    }
    // The same note with a folder inside the project is still marked.
    await Bun.write(path.join(modules, "src.tool.md"), original)
    expect(await HiveMemoryNotes.markStale(tmp.path, now)).toContain(path.join(modules, "src.tool.md"))
  })
})

describe("openspec", () => {
  test("archive hands its abort signal to the generator and the runner", async () => {
    await using tmp = await tmpdir()
    const controller = new AbortController()
    const seen: Array<AbortSignal | undefined> = []
    const result = await HiveMemoryOpenSpec.archive({
      root: tmp.path,
      spec: "# S",
      signal: controller.signal,
      generator: {
        generate: async (_input, signal) => {
          seen.push(signal)
          return { id: "x", proposal: "p", design: "", tasks: "t", specs: [] }
        },
      },
      runner: async (_args, _cwd, signal) => {
        seen.push(signal)
        return { code: 0, stdout: "{}", stderr: "" }
      },
    })
    expect(result.status).toBe("archived")
    expect(seen.every((signal) => signal === controller.signal)).toBe(true)
    expect(seen).toHaveLength(3)
  })

  const spec = (items: string) => `# Spec\n\n## 3. Plan\n- [ ] not part of verification\n\n## 4. Verification Criteria\n${items}\n\n## 5. Notes\n- [ ] later\n`

  test("verified needs at least one item and every item ticked", () => {
    expect(HiveMemoryOpenSpec.verified(spec("- [x] a\n- [X] b"))).toBe(true)
    expect(HiveMemoryOpenSpec.verified(spec("- [x] a\n- [ ] b"))).toBe(false)
    expect(HiveMemoryOpenSpec.verified(spec("no items"))).toBe(false)
    expect(HiveMemoryOpenSpec.verified("# no section\n- [x] a")).toBe(false)
  })

  test("parses a generator reply wrapped in a code fence", () => {
    const change = HiveMemoryOpenSpec.parse('```json\n{"id":"a","proposal":"p","design":"","tasks":"t","specs":[]}\n```')
    expect(change.id).toBe("a")
    expect(() => HiveMemoryOpenSpec.parse("nope")).toThrow()
    expect(() => HiveMemoryOpenSpec.parse('{"id":1}')).toThrow()
  })

  const valid: HiveMemoryOpenSpec.Change = {
    id: "Add Login",
    proposal: "## Why\nUsers need access.\n\n## What Changes\n- Add login\n",
    design: "",
    tasks: "## 1. Implementation\n- [x] 1.1 Add login\n",
    specs: [
      {
        capability: "auth",
        content:
          "## ADDED Requirements\n### Requirement: Login\nThe system SHALL allow login.\n\n#### Scenario: Success\n- **WHEN** the user signs in\n- **THEN** a session starts\n",
      },
    ],
  }
  const invalid: HiveMemoryOpenSpec.Change = {
    ...valid,
    specs: [{ capability: "auth", content: "## ADDED Requirements\n### Requirement: Login\nNo normative keyword.\n" }],
  }

  test("validates and archives a generated change with the real openspec CLI", async () => {
    await using tmp = await tmpdir()
    await HiveMemoryVault.ensure(tmp.path)
    const seen: Array<string | undefined> = []
    const result = await HiveMemoryOpenSpec.archive({
      root: tmp.path,
      spec: "spec",
      generator: {
        generate: async (input) => {
          seen.push(input.feedback)
          return valid
        },
      },
    })
    expect(result.status).toBe("archived")
    expect(seen).toEqual([undefined])
    expect(result.archived).toMatch(/^openspec\/changes\/archive\/\d{4}-\d{2}-\d{2}-add-login$/)
    const vault = HiveMemoryVault.paths(tmp.path)
    expect(await Bun.file(path.join(vault.vault, result.archived!, "proposal.md")).exists()).toBe(true)
    expect(await Bun.file(path.join(vault.specs, "auth", "spec.md")).text()).toContain("Requirement: Login")
  }, 60_000)

  test("retries once with validation errors, then archives without specs", async () => {
    await using tmp = await tmpdir()
    await HiveMemoryVault.ensure(tmp.path)
    const seen: Array<string | undefined> = []
    const result = await HiveMemoryOpenSpec.archive({
      root: tmp.path,
      spec: "spec",
      generator: {
        generate: async (input) => {
          seen.push(input.feedback)
          return invalid
        },
      },
    })
    expect(seen).toHaveLength(2)
    expect(seen[0]).toBeUndefined()
    expect(seen[1]).toContain("SHALL")
    expect(result.message).toContain("Validation failed twice")
    expect(result.status).toBe("archived-without-specs")
    const vault = HiveMemoryVault.paths(tmp.path)
    expect(await Bun.file(path.join(vault.specs, "auth", "spec.md")).exists()).toBe(false)
    expect(await Bun.file(path.join(vault.vault, result.archived!, "proposal.md")).exists()).toBe(true)
  }, 60_000)

  test("a retry that fixes the change archives it normally", async () => {
    await using tmp = await tmpdir()
    await HiveMemoryVault.ensure(tmp.path)
    let calls = 0
    const result = await HiveMemoryOpenSpec.archive({
      root: tmp.path,
      spec: "spec",
      generator: { generate: async () => (++calls === 1 ? invalid : valid) },
    })
    expect(calls).toBe(2)
    expect(result.status).toBe("archived")
  }, 60_000)

  test("appends HISTORY entries", async () => {
    await using tmp = await tmpdir()
    await HiveMemoryVault.ensure(tmp.path)
    await HiveMemoryVault.appendHistory(tmp.path, { date: now, note: "openspec/changes/archive/x/proposal", summary: "Archived  Spec" })
    expect(await Bun.file(HiveMemoryVault.paths(tmp.path).history).text()).toBe(
      "# History\n\n- 2026-12-01T10:00:00.000Z [[openspec/changes/archive/x/proposal]] Archived Spec\n",
    )
  })
})

describe("HiveMemoryOpenSpec.command", () => {
  const entry = "/pkg/bin/openspec.js"

  test("a compiled opencode binary runs the entry as a plain bun, without a node lookup", () => {
    expect(HiveMemoryOpenSpec.command({ execPath: "/usr/bin/opencode", node: "/usr/bin/node", entry })).toEqual({
      argv: ["/usr/bin/opencode", entry],
      env: { BUN_BE_BUN: "1" },
    })
    expect(HiveMemoryOpenSpec.command({ execPath: "C:\\bin\\opencode.exe", node: null, entry }).env).toEqual({ BUN_BE_BUN: "1" })
  })

  test("under node or bun, node is preferred and nothing is set", () => {
    expect(HiveMemoryOpenSpec.command({ execPath: "/usr/bin/bun", node: "/usr/bin/node", entry })).toEqual({
      argv: ["/usr/bin/node", entry],
      env: {},
    })
    expect(HiveMemoryOpenSpec.command({ execPath: "/usr/bin/bun", node: null, entry })).toEqual({
      argv: ["/usr/bin/bun", entry],
      env: {},
    })
  })
})
