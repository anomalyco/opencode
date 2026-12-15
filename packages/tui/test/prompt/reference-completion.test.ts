import { describe, expect, test } from "bun:test"
import {
  joinServerPath,
  matchReferenceQuery,
  mentionSearchBase,
  resolveReferenceFile,
  serverFileURL,
  serverPathFlavor,
} from "../../src/prompt/reference-completion"

const references = [
  { name: "home", path: "/Users/alice/notes", hidden: false },
  { name: "docs", path: "/refs/docs", hidden: false },
  { name: "docs/api", path: "/refs/docs-api", hidden: false },
  { name: "secret", path: "/refs/secret", hidden: true },
] as const

describe("matchReferenceQuery", () => {
  test("preserves bare alias matches without a trailing slash", () => {
    expect(matchReferenceQuery("home", references)).toEqual({
      reference: references[0],
      nested: false,
      subquery: "",
      lineRange: undefined,
    })
    expect(matchReferenceQuery("home#10-20", references)).toEqual({
      reference: references[0],
      nested: false,
      subquery: "",
      lineRange: { startLine: 10, endLine: 20 },
    })
  })

  test("routes nested alias/ queries and preserves line ranges", () => {
    expect(matchReferenceQuery("home/", references)).toEqual({
      reference: references[0],
      nested: true,
      subquery: "",
      lineRange: undefined,
    })
    expect(matchReferenceQuery("home/guides/intro.md#12-20", references)).toEqual({
      reference: references[0],
      nested: true,
      subquery: "guides/intro.md",
      lineRange: { startLine: 12, endLine: 20 },
    })
    expect(matchReferenceQuery("home/guides/intro.md#7-", references)).toEqual({
      reference: references[0],
      nested: true,
      subquery: "guides/intro.md",
      lineRange: { startLine: 7, endLine: undefined },
    })
    expect(matchReferenceQuery("home/guides/intro.md#", references)).toEqual({
      reference: references[0],
      nested: true,
      subquery: "guides/intro.md",
      lineRange: undefined,
    })
    expect(mentionSearchBase("home/guides/intro.md#")).toBe("home/guides/intro.md")
    expect(mentionSearchBase("home/guides/intro.md#bad")).toBe("home/guides/intro.md#bad")
    expect(mentionSearchBase("#")).toBe("#")
  })

  test("prefers exact matches and longest matching reference alias", () => {
    expect(matchReferenceQuery("docs/api", references)).toEqual({
      reference: references[2],
      nested: false,
      subquery: "",
      lineRange: undefined,
    })
    expect(matchReferenceQuery("docs/api/routes.ts", references)).toEqual({
      reference: references[2],
      nested: true,
      subquery: "routes.ts",
      lineRange: undefined,
    })
    expect(matchReferenceQuery("docs/guide.md", references)).toEqual({
      reference: references[1],
      nested: true,
      subquery: "guide.md",
      lineRange: undefined,
    })
  })

  test("respects hidden references and exact alias boundaries", () => {
    expect(matchReferenceQuery("secret", references)).toBeUndefined()
    expect(matchReferenceQuery("secret/", references)).toBeUndefined()
    expect(matchReferenceQuery("secret/file.md", references)).toBeUndefined()
    expect(matchReferenceQuery("homepage", references)).toBeUndefined()
    expect(matchReferenceQuery("homepage/index.ts", references)).toBeUndefined()
  })
})

describe("resolveReferenceFile", () => {
  test("prefixes POSIX files and directories with the alias and preserves literal backslashes", () => {
    expect(resolveReferenceFile("/Users/alice/notes", "home", { path: "./README.md", type: "file" })).toEqual({
      displayPath: "home/README.md",
      serverPath: "/Users/alice/notes/README.md",
    })
    expect(resolveReferenceFile("/Users/alice/notes", "home", { path: "sub/", type: "directory" })).toEqual({
      displayPath: "home/sub/",
      serverPath: "/Users/alice/notes/sub/",
    })
    expect(resolveReferenceFile("/Users/alice/notes", "home", { path: "a\\b.txt", type: "file" })).toEqual({
      displayPath: "home/a\\b.txt",
      serverPath: "/Users/alice/notes/a\\b.txt",
    })
  })

  test("normalizes remote Windows drive and UNC paths", () => {
    expect(resolveReferenceFile("C:\\Users\\dev\\docs", "win", { path: "src\\app.ts", type: "file" })).toEqual({
      displayPath: "win/src/app.ts",
      serverPath: "C:\\Users\\dev\\docs\\src\\app.ts",
    })
    expect(resolveReferenceFile("C:\\Users\\dev\\docs", "win", { path: "src\\", type: "directory" })).toEqual({
      displayPath: "win/src/",
      serverPath: "C:\\Users\\dev\\docs\\src\\",
    })
    expect(resolveReferenceFile("\\\\server\\share\\docs", "unc", { path: "sub\\a.md", type: "file" })).toEqual({
      displayPath: "unc/sub/a.md",
      serverPath: "\\\\server\\share\\docs\\sub\\a.md",
    })
  })

  test("rejects paths that escape the referenced directory", () => {
    expect(resolveReferenceFile("/Users/alice/notes", "home", { path: "../secret.txt", type: "file" })).toBeUndefined()
    expect(resolveReferenceFile("/Users/alice/notes", "home", { path: "/etc/passwd", type: "file" })).toBeUndefined()
    expect(resolveReferenceFile("/Users/alice/notes", "home", { path: ".", type: "directory" })).toBeUndefined()
    expect(resolveReferenceFile("C:\\Users\\dev\\docs", "win", { path: "..\\secret.txt", type: "file" })).toBeUndefined()
    expect(resolveReferenceFile("C:\\Users\\dev\\docs", "win", { path: "D:\\other\\a.ts", type: "file" })).toBeUndefined()
  })
})

describe("serverFileURL and joinServerPath", () => {
  test("handles POSIX, Windows drive, and UNC paths regardless of client platform", () => {
    expect(serverPathFlavor("/srv/docs")).not.toBe(serverPathFlavor("C:\\srv\\docs"))
    expect(joinServerPath("/srv/docs", "a/b.ts")).toBe("/srv/docs/a/b.ts")
    expect(joinServerPath("C:\\srv\\docs", "a\\b.ts")).toBe("C:\\srv\\docs\\a\\b.ts")

    expect(serverFileURL("/srv/docs/a b#1?2%3.md").href).toBe("file:///srv/docs/a%20b%231%3F2%253.md")
    expect(serverFileURL("/srv/docs/tab\tcr\rlf\n.txt").href).toBe("file:///srv/docs/tab%09cr%0Dlf%0A.txt")
    expect(serverFileURL("/srv/docs/back\\slash.txt").href).toBe("file:///srv/docs/back%5Cslash.txt")
    expect(serverFileURL("C:\\Users\\dev\\docs\\a b.md").href).toBe("file:///C:/Users/dev/docs/a%20b.md")
    expect(serverFileURL("\\\\server\\share\\docs\\a b.md").href).toBe("file://server/share/docs/a%20b.md")
    expect(serverFileURL("//server/share/docs/a b.md").href).toBe("file://server/share/docs/a%20b.md")
  })
})
