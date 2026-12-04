import { describe, expect, test } from "bun:test"
import { createPathHelpers, samePath, stripQueryAndHash, unquoteGitPath } from "./path"

describe("file path helpers", () => {
  test.each([
    ["/repo", "file:///repo/src/app.ts?x=1#h", "src/app.ts"],
    ["/repo", "/repo/src/app.ts", "src/app.ts"],
    ["/repo", "./src/app.ts", "src/app.ts"],
    ["/repo", "file://src/app.ts", "src/app.ts"],
    ["C:\\repo", "C:\\repo\\src\\app.ts", "src\\app.ts"],
    ["C:\\repo", "C:/repo/src/app.ts", "src/app.ts"],
    ["C:\\repo", "file://C:/repo/src/app.ts", "src/app.ts"],
    ["C:\\repo", "c:\\repo\\src\\app.ts", "src\\app.ts"],
  ])("normalizes %p against the workspace root %p", (root, input, expected) => {
    expect(createPathHelpers(() => root).normalize(input)).toBe(expected)
  })

  test("keeps files outside the workspace absolute", () => {
    const posix = createPathHelpers(() => "/repo")
    expect(posix.normalize("/tmp/out/report.pdf")).toBe("/tmp/out/report.pdf")
    expect(posix.absolute("/tmp/out/report.pdf")).toBe(true)
    expect(posix.absolute("src/app.ts")).toBe(false)
    expect(posix.normalize("file:///tmp/out/report.pdf")).toBe("/tmp/out/report.pdf")
    expect(posix.normalize("/repository/x.ts")).toBe("/repository/x.ts")

    const windows = createPathHelpers(() => "C:\\repo")
    expect(windows.normalize("C:\\tmp\\font.ttf")).toBe("C:\\tmp\\font.ttf")
    expect(windows.normalize("file:///C:/tmp/font.ttf")).toBe("C:/tmp/font.ttf")
    expect(windows.absolute("C:/tmp/font.ttf")).toBe(true)
    expect(windows.normalize("file:///C:/repo/src/app.ts")).toBe("src/app.ts")

    expect(posix.normalize("lnx:/repo/src/app.ts")).toBe("lnx:/repo/src/app.ts")
    expect(posix.absolute("lnx:/repo/src/app.ts")).toBe(true)
    expect(windows.absolute("win:C:/repo/a.png")).toBe(true)
  })

  // The server reports a change under the path it resolved; a tab opened from a chat link keeps the link's spelling.
  test.each([
    ["C:/Users/me/Temp/notes.md", "C:\\Users\\me\\Temp\\notes.md", true],
    ["c:/Users/me/Temp/notes.md", "C:\\Users\\me\\Temp\\notes.md", true],
    ["\\\\server\\share\\notes.md", "\\\\SERVER\\share\\notes.md", true],
    ["C:/Users/me/Temp/notes.md", "C:\\Users\\me\\Temp\\other.md", false],
    ["/tmp/elsewhere/notes.md", "/tmp/elsewhere/notes.md", true],
    ["/tmp/elsewhere/notes.md", "/tmp/elsewhere/Notes.md", false],
  ])("compares %p with %p as the same file: %p", (a, b, expected) => {
    expect(samePath(a, b)).toBe(expected)
  })

  test("expands the server's home folder", () => {
    const posix = createPathHelpers(
      () => "/Users/me/repo",
      () => "/Users/me",
    )

    expect(posix.normalize("~/Downloads/clip.mp4")).toBe("/Users/me/Downloads/clip.mp4")
    expect(posix.normalize("~")).toBe("/Users/me")
    expect(posix.normalize("~/repo/src/app.ts")).toBe("src/app.ts")
    expect(posix.normalize("~other/file")).toBe("~other/file")
    expect(createPathHelpers(() => "/repo").normalize("~/Downloads/clip.mp4")).toBe("~/Downloads/clip.mp4")

    const windows = createPathHelpers(
      () => "C:\\repo",
      () => "C:\\Users\\me\\",
    )

    expect(windows.normalize("~\\Downloads\\clip.mp4")).toBe("C:\\Users\\me\\Downloads\\clip.mp4")
  })

  test.each([
    ["/repo", "src/components///", "src/components"],
    ["C:\\repo", "frontend\\", "frontend"],
    ["C:\\repo", "frontend\\src\\", "frontend/src"],
    ["C:\\repo", "C:\\repo\\frontend\\", "frontend"],
    ["C:/repo", "frontend\\src\\", "frontend/src"],
    ["\\\\server\\share", "\\\\server\\share\\frontend\\", "frontend"],
    ["/repo", "literal\\name\\", "literal\\name\\"],
    ["/repo", "literal\\name/", "literal\\name"],
  ])("normalizes the directory %p against the workspace root %p", (root, input, expected) => {
    expect(createPathHelpers(() => root).normalizeDir(input)).toBe(expected)
  })

  test.each([
    { name: "stripQueryAndHash", transform: stripQueryAndHash, input: "a/b.ts#L12?x=1", expected: "a/b.ts" },
    { name: "stripQueryAndHash", transform: stripQueryAndHash, input: "a/b.ts?x=1#L12", expected: "a/b.ts" },
    { name: "stripQueryAndHash", transform: stripQueryAndHash, input: "a/b.ts", expected: "a/b.ts" },
    { name: "unquoteGitPath", transform: unquoteGitPath, input: '"a/\\303\\251.txt"', expected: "a/\u00e9.txt" },
    { name: "unquoteGitPath", transform: unquoteGitPath, input: '"plain\\nname"', expected: "plain\nname" },
    { name: "unquoteGitPath", transform: unquoteGitPath, input: "a/b/c.ts", expected: "a/b/c.ts" },
  ])("$name($input) is $expected", ({ transform, input, expected }) => {
    expect(transform(input)).toBe(expected)
  })
})
