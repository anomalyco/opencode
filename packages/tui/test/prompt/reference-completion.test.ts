import { describe, expect, test } from "bun:test"
import {
  joinServerPath,
  listReferenceEntries,
  matchReferenceQuery,
  mentionSearchBase,
  resolveReferenceFile,
  serverFileURL,
  serverPathFlavor,
} from "../../src/prompt/reference-completion"

const references = [
  { name: "home", path: "/Users/alice/notes", hidden: false },
  { name: "docs", path: "/refs/docs", hidden: false },
  { name: "secret", path: "/refs/secret", hidden: true },
] as const

describe("matchReferenceQuery and mentionSearchBase", () => {
  test("preserves bare alias, routes nested @alias/ queries, and strips ranges + trailing #", () => {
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
    expect(matchReferenceQuery("home/guides/intro.md#", references)).toEqual({
      reference: references[0],
      nested: true,
      subquery: "guides/intro.md",
      lineRange: undefined,
    })
    expect(mentionSearchBase("home/guides/intro.md#bad")).toBe("home/guides/intro.md#bad")
    expect(mentionSearchBase("#")).toBe("#")
  })

  test("respects hidden references and exact alias boundaries", () => {
    expect(matchReferenceQuery("secret", references)).toBeUndefined()
    expect(matchReferenceQuery("secret/", references)).toBeUndefined()
    expect(matchReferenceQuery("homepage", references)).toBeUndefined()
    expect(matchReferenceQuery("homepage/index.ts", references)).toBeUndefined()
  })
})

describe("resolveReferenceFile and serverFileURL", () => {
  test("handles POSIX, Windows drive, and UNC paths and rejects escapes", () => {
    expect(serverPathFlavor("/srv/docs")).not.toBe(serverPathFlavor("C:\\srv\\docs"))
    expect(joinServerPath("/srv/docs", "a/b.ts")).toBe("/srv/docs/a/b.ts")
    expect(joinServerPath("C:\\srv\\docs", "a\\b.ts")).toBe("C:\\srv\\docs\\a\\b.ts")

    expect(resolveReferenceFile("/Users/alice/notes", "home", { path: "sub/", type: "directory" })).toEqual({
      displayPath: "home/sub/",
      serverPath: "/Users/alice/notes/sub/",
    })
    expect(resolveReferenceFile("/Users/alice/notes", "home", { path: "a\\b.txt", type: "file" })).toEqual({
      displayPath: "home/a\\b.txt",
      serverPath: "/Users/alice/notes/a\\b.txt",
    })
    expect(resolveReferenceFile("C:\\Users\\dev\\docs", "win", { path: "src\\", type: "directory" })).toEqual({
      displayPath: "win/src/",
      serverPath: "C:\\Users\\dev\\docs\\src\\",
    })
    expect(resolveReferenceFile("\\\\server\\share\\docs", "unc", { path: "sub\\a.md", type: "file" })).toEqual({
      displayPath: "unc/sub/a.md",
      serverPath: "\\\\server\\share\\docs\\sub\\a.md",
    })
    expect(resolveReferenceFile("/Users/alice/notes", "home", { path: "../secret.txt", type: "file" })).toBeUndefined()
    expect(resolveReferenceFile("/Users/alice/notes", "home", { path: "/etc/passwd", type: "file" })).toBeUndefined()
    expect(
      resolveReferenceFile("C:\\Users\\dev\\docs", "win", { path: "..\\secret.txt", type: "file" }),
    ).toBeUndefined()

    expect(serverFileURL("/srv/docs/a b#1?2%3.md").href).toBe("file:///srv/docs/a%20b%231%3F2%253.md")
    expect(serverFileURL("/srv/docs/tab\tcr\rlf\n.txt").href).toBe("file:///srv/docs/tab%09cr%0Dlf%0A.txt")
    expect(serverFileURL("/srv/docs/back\\slash.txt").href).toBe("file:///srv/docs/back%5Cslash.txt")
    expect(serverFileURL("C:\\Users\\dev\\docs\\a b.md").href).toBe("file:///C:/Users/dev/docs/a%20b.md")
    expect(serverFileURL("\\\\server\\share\\docs\\a b.md").href).toBe("file://server/share/docs/a%20b.md")
    expect(serverFileURL("//server/share/docs/a b.md").href).toBe("file://server/share/docs/a%20b.md")
  })
})

describe("listReferenceEntries", () => {
  test("walks POSIX and Windows slash-suffixed directory entries in active location and blocks escapes and unlisted segments", async () => {
    const calls: Array<{ location?: { directory?: string }; path?: string }> = []
    const posixFile = {
      list: async (input: { location?: { directory?: string }; path?: string }) => {
        calls.push(input)
        const data =
          input.path === "/refs/home/guides"
            ? [{ path: "../refs/home/guides/intro.md", type: "file" as const }]
            : [
                { path: "../refs/home/guides/", type: "directory" as const },
                { path: "../refs/home/README.md", type: "file" as const },
                { path: "../other/leak.txt", type: "file" as const },
              ]
        return {
          location: { directory: "/project", project: { id: "proj", directory: "/project", canonical: "/project" } },
          data,
        }
      },
    } as Parameters<typeof listReferenceEntries>[0]

    expect(await listReferenceEntries(posixFile, { directory: "/project" }, "/refs/home", "")).toEqual([
      { path: "guides/", type: "directory" },
      { path: "README.md", type: "file" },
    ])
    expect(await listReferenceEntries(posixFile, { directory: "/project" }, "/refs/home", "guides/in")).toEqual([
      { path: "guides/intro.md", type: "file" },
    ])
    // Unlisted segments (including broken or looping symlinks omitted by /api/fs/list) are not descended into.
    expect(await listReferenceEntries(posixFile, { directory: "/project" }, "/refs/home", "broken/")).toEqual([])
    expect(calls.some((call) => call.path === "/refs/home/broken")).toBe(false)
    expect(await listReferenceEntries(posixFile, { directory: "/project" }, "/refs/home", "../etc/passwd")).toEqual([])
    expect(calls.some((call) => call.path?.includes("etc"))).toBe(false)

    const winFile = {
      list: async () => ({
        location: { directory: "C:\\proj", project: { id: "proj", directory: "C:\\proj", canonical: "C:\\proj" } },
        data: [
          { path: "..\\refs\\docs\\src\\", type: "directory" as const },
          { path: "..\\refs\\docs\\README.md", type: "file" as const },
        ],
      }),
    } as Parameters<typeof listReferenceEntries>[0]
    expect(await listReferenceEntries(winFile, { directory: "C:\\proj" }, "C:\\refs\\docs", "")).toEqual([
      { path: "src\\", type: "directory" },
      { path: "README.md", type: "file" },
    ])
  })
})
