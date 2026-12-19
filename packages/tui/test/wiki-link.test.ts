import { expect, test } from "bun:test"
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import path from "node:path"
import { resolveWikiLink, scanVault, vaultRoot, wikiLinkText, wikiLinks, type VaultIndex } from "../src/ui/wiki-link"

test("finds plain, labelled, rooted and referenced wikilinks", () => {
  expect(wikiLinks("See [[Note]] and [[folder/Other|label]].")).toEqual([
    { target: "Note", label: undefined, start: 4, end: 12 },
    { target: "folder/Other", label: "label", start: 17, end: 39 },
  ])
  // A heading or block reference opens the note, so the note is what the link resolves.
  expect(wikiLinks("[[Note#Heading]] and [[Note^block]] and [[#local]]")).toEqual([
    { target: "Note", label: undefined, start: 0, end: 16 },
    { target: "Note", label: undefined, start: 21, end: 35 },
  ])
  // A code span still parses here; the hook leaves it alone because OpenTUI marks it `code`.
  expect(wikiLinks("`[[code]]` [[ spaced | label ]]")).toEqual([
    { target: "code", label: undefined, start: 1, end: 9 },
    { target: "spaced", label: "label", start: 11, end: 31 },
  ])
  expect(wikiLinks("[[unclosed and [single] and [][]]")).toEqual([])
})

test("shows the label, or the target's last segment", () => {
  expect(wikiLinkText({ target: "folder/Note", label: undefined, start: 0, end: 0 })).toBe("Note")
  expect(wikiLinkText({ target: "folder/Note", label: "Shown", start: 0, end: 0 })).toBe("Shown")
})

test("finds the vault root by its .obsidian folder", () => {
  const root = mkdtempSync(path.join(tmpdir(), "oc-wikilink-"))
  try {
    mkdirSync(path.join(root, ".obsidian"))
    mkdirSync(path.join(root, "notes", "deep"), { recursive: true })
    expect(vaultRoot(path.join(root, "notes", "deep"))).toBe(path.resolve(root))
    // A folder that is no vault has no root, so links stay text.
    expect(vaultRoot(path.join(root, "notes"))).toBe(path.resolve(root))
    expect(vaultRoot(path.sep)).toBeUndefined()
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test("scans notes and resolves a link like Obsidian", () => {
  const root = mkdtempSync(path.join(tmpdir(), "oc-wikilink-"))
  try {
    mkdirSync(path.join(root, ".obsidian"))
    mkdirSync(path.join(root, "a"), { recursive: true })
    mkdirSync(path.join(root, "b"), { recursive: true })
    mkdirSync(path.join(root, "node_modules"), { recursive: true })
    writeFileSync(path.join(root, "Home.md"), "# Home\n")
    writeFileSync(path.join(root, "a", "Same.md"), "")
    writeFileSync(path.join(root, "b", "Same.md"), "")
    writeFileSync(path.join(root, "a", "Only.md"), "")
    writeFileSync(path.join(root, "node_modules", "Skipped.md"), "")
    writeFileSync(path.join(root, "image.png"), "")

    const index = scanVault(root)
    // A path wins over a bare name, which skips node_modules and keeps notes only.
    expect(resolveWikiLink(index, "a/Only")).toBe(path.join(root, "a", "Only.md"))
    expect(resolveWikiLink(index, "./Home")).toBe(path.join(root, "Home.md"))
    expect(resolveWikiLink(index, "home.md")).toBe(path.join(root, "Home.md"))
    // A repeated name resolves to the note closest to the root, and a miss is undefined.
    expect(resolveWikiLink(index, "Same")).toBe(path.join(root, "a", "Same.md"))
    expect(resolveWikiLink(index, "b/Same")).toBe(path.join(root, "b", "Same.md"))
    expect(resolveWikiLink(index, "Missing")).toBeUndefined()
    expect(resolveWikiLink(index, "Skipped")).toBeUndefined()
    expect(index.byPath.has("image")).toBe(false)
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test("an empty index resolves nothing", () => {
  const empty: VaultIndex = { byPath: new Map(), byName: new Map() }
  expect(resolveWikiLink(empty, "Note")).toBeUndefined()
})
