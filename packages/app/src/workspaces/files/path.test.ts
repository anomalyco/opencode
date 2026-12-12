import { describe, expect, test } from "bun:test"
import { createPathHelpers, machineFileMatches, splitMachineFile, stripQueryAndHash, unquoteGitPath } from "./path"

describe("file path helpers", () => {
  test.each([
    ["/repo", "file:///repo/src/app.ts?x=1#h", "src/app.ts"],
    ["/repo", "/repo/src/app.ts", "src/app.ts"],
    ["/repo", "./src/app.ts", "src/app.ts"],
    ["/repo", "file://src/app.ts", "src/app.ts"],
    ["/repo", "FILE:///repo/src/app.ts", "src/app.ts"],
    ["/repo", "File:///repo/src/app.ts?x=1#h", "src/app.ts"],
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

  test("preserves #, ?, %XX, and backslashes in machine and workspace paths", () => {
    const posix = createPathHelpers(() => "/repo")

    const cases = [
      "gpu:/work/a#b.txt",
      "gpu:/work/what?.png",
      "gpu:/work/a%20b.txt",
      "lnx:/tmp/a\\b.txt",
      "wrk_abc:/work/clip#1?v=2%20final.mp4",
      "win:C:\\Users\\Me\\a#b.png",
    ]

    cases.forEach((value) => {
      expect(posix.normalize(value)).toBe(value)
    })
  })

  test("splits machine file parents and matches POSIX and Windows entries", () => {
    expect(splitMachineFile("lnx:/tmp/a\\b.txt")).toEqual({
      directory: "lnx:/tmp/",
      name: "a\\b.txt",
      windows: false,
    })
    expect(machineFileMatches("lnx:/tmp/a\\b.txt", { name: "a\\b.txt", windows: false })).toBe(true)
    expect(machineFileMatches("lnx:/tmp/A\\B.txt", { name: "a\\b.txt", windows: false })).toBe(false)

    expect(splitMachineFile("win:C:\\Users\\Me\\CLIP.MP4")).toEqual({
      directory: "win:C:/Users/Me/",
      name: "CLIP.MP4",
      windows: true,
    })
    expect(machineFileMatches("win:C:/Users/Me/clip.mp4", { name: "CLIP.MP4", windows: true })).toBe(true)

    expect(splitMachineFile("win:~\\Docs\\Note.md")).toEqual({
      directory: "win:~/Docs/",
      name: "Note.md",
      windows: true,
    })
    expect(splitMachineFile("win:~/Docs/Note.md")).toEqual({
      directory: "win:~/Docs/",
      name: "Note.md",
      windows: false,
    })
    expect(machineFileMatches("win:C:/Users/Me/Docs/note.md", { name: "Note.md", windows: false })).toBe(true)

    expect(splitMachineFile("gpu:/")).toBeUndefined()
    expect(splitMachineFile("gpu:~")).toBeUndefined()
    expect(splitMachineFile("win:C:/")).toBeUndefined()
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
