import { describe, expect, test } from "bun:test"
import {
  comparablePathKey,
  encodeFilePath,
  getDirectory,
  getFilename,
  getFilenameTruncated,
  isMachinePath,
  machineFileURL,
  parseMachinePath,
  truncateMiddle,
} from "./path.js"

describe("client paths", () => {
  test("reads POSIX and Windows paths with the same rules", () => {
    expect(getFilename("/repo/src/index.ts")).toBe("index.ts")
    expect(getFilename("C:\\repo\\src\\index.ts\\")).toBe("index.ts")
    expect(getDirectory("/repo/src/index.ts")).toBe("/repo/src/")
    expect(getDirectory("C:\\repo\\src\\index.ts")).toBe("C:/repo/src/")
  })

  test("preserves root, UNC, mixed, and single-segment behavior", () => {
    expect(getFilename("\\\\server\\share\\file")).toBe("file")
    expect(getDirectory("\\\\server\\share\\file")).toBe("//server/share/")
    expect(getDirectory("C:\\repo/src\\file")).toBe("C:/repo/src/")
    expect(getDirectory("file")).toBe("/")
    expect(getFilename(undefined)).toBe("")
    expect(getDirectory("")).toBe("")
  })

  test.each([
    ["/repo/src/index.ts///", "index.ts"],
    ["C:\\repo\\src\\index.ts", "index.ts"],
    ["C:\\repo/src\\file", "file"],
    ["C:/repo\\src/file/\\", "file"],
    ["/", ""],
    ["\\", ""],
    ["/\\/\\", ""],
    ["C:\\", "C:"],
    ["file", "file"],
    ["", ""],
  ])("reads the filename from %j", (path, filename) => {
    expect(getFilename(path)).toBe(filename)
  })

  test("keeps filename truncation stable", () => {
    expect(getFilenameTruncated("/repo/long-component-name.tsx", 16)).toBe("long-compon….tsx")
    expect(truncateMiddle("abcdefghijklmnop", 9)).toBe("abcd…mnop")
  })

  test("truncates in the middle without overflowing small widths", () => {
    expect(truncateMiddle("abcdefghij", 0)).toBe("")
    expect(truncateMiddle("abcdefghij", 1)).toBe("…")
    expect(truncateMiddle("abcdefghij", 2)).toBe("a…")
    expect(truncateMiddle("abcdefghij", 3)).toBe("a…j")
    expect(truncateMiddle("abcdefghij", 4)).toBe("ab…j")
    expect(truncateMiddle("abcd", 4)).toBe("abcd")
    expect(truncateMiddle("abcd", 10)).toBe("abcd")
    expect(truncateMiddle("a", 1)).toBe("a")
  })
})

describe("encodeFilePath", () => {
  const rows = [
    ["/home/user/project/README.md", "/home/user/project/README.md"],
    ["/home/user/file#name with spaces.txt", "/home/user/file%23name%20with%20spaces.txt"],
    ["/path/to/file#with?special%chars&more.txt", "/path/to/file%23with%3Fspecial%25chars%26more.txt"],
    ["/path/to/file?name.txt", "/path/to/file%3Fname.txt"],
    ["/path/to/file%name.txt", "/path/to/file%25name.txt"],
    ["/home/user/文档/README.md", "/home/user/%E6%96%87%E6%A1%A3/README.md"],
    ["/", "/"],
    ["", ""],
    ["//path//to///file.txt", "//path//to///file.txt"],
    ["src/components/App.tsx", "src/components/App.tsx"],
    ["src\\components\\App.tsx", "src/components/App.tsx"],
    ["D:\\dev\\projects\\opencode\\README.bs.md", "/D:/dev/projects/opencode/README.bs.md"],
    ["D:\\dev\\projects\\opencode/README.bs.md", "/D:/dev/projects/opencode/README.bs.md"],
    ["C:\\Program Files\\MyApp\\file with spaces.txt", "/C:/Program%20Files/MyApp/file%20with%20spaces.txt"],
    ["D:\\projects\\file#name with ?marks.txt", "/D:/projects/file%23name%20with%20%3Fmarks.txt"],
    ["C:\\", "/C:/"],
    ["c:\\users\\test\\file.txt", "/c:/users/test/file.txt"],
    ["D:", "/D:"],
    ["C:\\Users\\test\\", "/C:/Users/test/"],
    ["C:\\Users\\..\\test\\.\\file.txt", "/C:/Users/../test/./file.txt"],
    ["/D:/path/file.txt", "/D:/path/file.txt"],
  ] as const

  test.each(rows)("encodes %p as %p", (input, expected) => {
    expect(encodeFilePath(input)).toBe(expected)
  })

  test("every encoded path forms a file URL that keeps its query", () => {
    rows.forEach(([input]) => {
      const url = new URL(`file://${encodeFilePath(input)}?start=10`)
      expect(url.protocol).toBe("file:")
      expect(url.searchParams.get("start")).toBe("10")
    })
  })
})

describe("comparablePathKey", () => {
  test("lowercases Windows drive and UNC paths while preserving POSIX case", () => {
    expect(comparablePathKey("C:\\Repo\\Sub\\")).toBe("c:/repo/sub")
    expect(comparablePathKey("c:/REPO/sub")).toBe("c:/repo/sub")
    expect(comparablePathKey("\\\\Server\\Share\\Repo\\")).toBe("//server/share/repo")
    expect(comparablePathKey("/Users/Example/Repo/")).toBe("/Users/Example/Repo")
    expect(comparablePathKey("/")).toBe("/")
  })
})

describe("machine paths", () => {
  test.each([
    ["lnx:/home/kmdr/a.mp4", { machine: "lnx", path: "/home/kmdr/a.mp4" }],
    ["gpu:~", { machine: "gpu", path: "~" }],
    ["gpu:~/a.png", { machine: "gpu", path: "~/a.png" }],
    ["win:C:\\Users\\rootk\\a.txt", { machine: "win", path: "C:\\Users\\rootk\\a.txt" }],
    ["win:C:/Users/rootk/with space/a.txt", { machine: "win", path: "C:/Users/rootk/with space/a.txt" }],
    ["win:~\\a.txt", { machine: "win", path: "~\\a.txt" }],
  ])("parses %s", (text, expected) => {
    expect(parseMachinePath(text)).toEqual(expected)
    expect(isMachinePath(text)).toBe(true)
  })

  test.each([
    "C:\\Users\\a.txt",
    "C:/Users/a.txt",
    "/home/a.txt",
    "https://example.com/a.png",
    "skill://x/a.md",
    "local:/a.txt",
    "GPU:/work/a",
    "win:relative\\a.txt",
    "gpu:a.png",
    "g:/a",
    "gpu:",
    "win:\\\\server\\share\\a.txt",
    "win:\\/server/share/a.txt",
    "win:/\\server\\share\\a.txt",
    "win://server/share/a.txt",
    "win:\\\\?\\C:\\a.txt",
    "win:\\\\.\\C:\\a.txt",
  ])("rejects %s", (text) => {
    expect(parseMachinePath(text)).toBeUndefined()
    expect(isMachinePath(text)).toBe(false)
  })

  test("builds read and list URLs with forward slashes for Windows paths", () => {
    expect(machineFileURL("http://127.0.0.1:4096/", "win:C:\\Users\\rootk\\with space\\a.txt")).toBe(
      "http://127.0.0.1:4096/api/experimental/machine/file/read?path=win%3AC%3A%2FUsers%2Frootk%2Fwith+space%2Fa.txt",
    )
    expect(machineFileURL("http://h/base", "win:~\\files", "list")).toBe(
      "http://h/base/api/experimental/machine/file/list?path=win%3A%7E%2Ffiles",
    )
    expect(machineFileURL("http://h", "lnx:/tmp/a\\b#c.txt")).toBe(
      "http://h/api/experimental/machine/file/read?path=lnx%3A%2Ftmp%2Fa%5Cb%23c.txt",
    )
    expect(machineFileURL("http://h", "/tmp/a.txt")).toBeUndefined()
  })
})
