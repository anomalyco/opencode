import { describe, expect, test } from "bun:test"
import { measureEditText } from "@opentui/core"
import path from "path"
import type { KeymapCommand } from "@opencode/plugin/tui/context"
import {
  directoryAutocomplete,
  directoryAutocompleteCompleteValue,
  directoryAutocompleteExactValue,
  directoryAutocompleteMatches,
  directoryAutocompleteResultValue,
  directoryAutocompleteSearch,
  directoryRecentValue,
  resolveDirectory,
  slashArgumentAutocomplete,
} from "../../src/prompt/directory-completion"

describe("directoryAutocomplete", () => {
  test("lists parents and siblings without changing location", async () => {
    const location = { directory: "/project/current" }
    const calls: unknown[] = []
    const file = {
      list: async (input: unknown) => {
        calls.push(input)
        return {
          location: {
            directory: location.directory,
            project: { id: "proj_test", directory: "/project", canonical: "/project" },
          },
          data: [
            { path: "./", type: "directory" },
            { path: "../sibling/", type: "directory" },
            { path: "../.hidden/", type: "directory" },
            { path: "../README.md", type: "file" },
          ],
        }
      },
    } as Parameters<typeof directoryAutocomplete>[0]
    expect(await directoryAutocomplete(file, location, "..", "/home/user")).toEqual([
      { value: "..", absolute: path.resolve("/project") },
      { value: "../current/", absolute: path.resolve("/project/current") },
      { value: "../sibling/", absolute: path.resolve("/project/sibling") },
    ])
    expect(await directoryAutocomplete(file, location, "../sib", "/home/user")).toEqual([
      { value: "../sibling/", absolute: path.resolve("/project/sibling") },
    ])
    expect(calls).toEqual([
      { location, path: path.resolve("/project") },
      { location, path: path.resolve("/project") },
    ])
  })

  test("resolves home and nested sibling completions against the current location", async () => {
    const location = { directory: "/project/current" }
    const calls: unknown[] = []
    const file = {
      list: async (input: unknown) => {
        calls.push(input)
        return {
          location: {
            directory: location.directory,
            project: { id: "proj_test", directory: "/project", canonical: "/project" },
          },
          data: [{ path: "../sibling/src/", type: "directory" }],
        }
      },
    } as Parameters<typeof directoryAutocomplete>[0]
    expect(await directoryAutocomplete(file, location, "../sibling/s", "/project/sibling")).toEqual([
      { value: "../sibling/src/", absolute: path.resolve("/project/sibling/src") },
    ])
    expect(await directoryAutocomplete(file, location, "~", "/project/sibling")).toEqual([
      { value: "~", absolute: "/project/sibling" },
      { value: "~/src/", absolute: path.resolve("/project/sibling/src") },
    ])
    expect(calls).toEqual([
      { location, path: path.resolve("/project/sibling") },
      { location, path: "/project/sibling" },
    ])
  })

  test.skipIf(process.platform !== "win32")("lists directories for backslash paths", async () => {
    const location = { directory: "C:\\project" }
    const calls: unknown[] = []
    const file = {
      list: async (input: unknown) => {
        calls.push(input)
        return {
          location: {
            directory: "C:\\",
            project: { id: "proj_test", directory: "C:\\project", canonical: "C:\\project" },
          },
          data: [
            { path: "code\\", type: "directory" },
            { path: "code\\README.md", type: "file" },
          ],
        }
      },
    } as Parameters<typeof directoryAutocomplete>[0]
    expect(await directoryAutocomplete(file, location, "C:\\co", "C:\\Users\\user")).toEqual([
      { value: "C:\\code/", absolute: "C:\\code" },
    ])
    expect(calls).toEqual([{ location, path: "C:\\" }])
  })
})

const commands = [
  {
    id: "session.cd",
    slash: { name: "cd", aliases: ["chdir"], arguments: true },
    run: () => undefined,
  },
] satisfies KeymapCommand[]

const argumentAutocomplete = (command: KeymapCommand) =>
  command.id === "session.cd" ? ("directory" as const) : undefined

describe("slashArgumentAutocomplete", () => {
  test.each([
    ["/cd ", "/cd "],
    ["/cd src", "/cd "],
    ["/chdir src", "/chdir "],
    ["/cd\t中文", "/cd\t"],
  ])("starts %j after the command separator", (beforeCursor, head) => {
    expect(slashArgumentAutocomplete(beforeCursor, "unicode", commands, argumentAutocomplete)).toEqual({
      type: "directory",
      index: measureEditText(head, { widthMethod: "unicode" }),
    })
  })

  test("does not complete the command token", () => {
    expect(slashArgumentAutocomplete("/cd", "unicode", commands, argumentAutocomplete)).toBeUndefined()
    expect(slashArgumentAutocomplete("/other ", "unicode", commands, argumentAutocomplete)).toBeUndefined()
  })
})

describe("directoryAutocompleteSearch", () => {
  test("searches from home after a home prefix", () => {
    expect(resolveDirectory("~/projects/", "/project", "/home/user")).toBe(path.resolve("/home/user/projects"))
    expect(directoryAutocompleteSearch("~", "/project", "/home/user")).toEqual({
      directory: "/home/user",
      prefix: "~/",
      query: "",
    })
    expect(directoryAutocompleteSearch("~/pro", "/project", "/home/user")).toEqual({
      directory: "/home/user",
      prefix: "~/",
      query: "pro",
    })
    expect(directoryAutocompleteSearch("~/projects/open", "/project", "/home/user")).toEqual({
      // The implementation resolves subdirectories with the platform path
      // module, so expectations resolve too (drive-prefixed on Windows).
      directory: path.resolve("/home/user/projects"),
      prefix: "~/projects/",
      query: "open",
    })
  })

  test("searches from parent prefixes", () => {
    expect(directoryAutocompleteSearch("..", "/project/src", "/home/user")).toEqual({
      directory: path.resolve("/project"),
      prefix: "../",
      query: "",
    })
    expect(directoryAutocompleteSearch("../../pac", "/project/src/lib", "/home/user")).toEqual({
      directory: path.resolve("/project"),
      prefix: "../../",
      query: "pac",
    })
    expect(directoryAutocompleteSearch("../../..", "/project/src/lib", "/home/user")).toEqual({
      directory: path.resolve("/"),
      prefix: "../../../",
      query: "",
    })
  })

  test("keeps ordinary searches rooted at the current directory", () => {
    expect(directoryAutocompleteSearch("src", "/project", "/home/user")).toEqual({
      directory: "/project",
      prefix: "",
      query: "src",
    })
    expect(directoryAutocompleteSearch("packages/core", "/project", "/home/user")).toEqual({
      directory: path.resolve("/project/packages"),
      prefix: "packages/",
      query: "core",
    })
    expect(directoryAutocompleteSearch("/root/pro", "/project", "/home/user")).toEqual({
      directory: path.resolve("/root"),
      prefix: "/root/",
      query: "pro",
    })
  })

  test.skipIf(process.platform === "win32")("keeps backslashes as literal characters on POSIX", () => {
    for (const query of ["C:\\code", "src\\lib", "~\\Desktop", "..\\.."]) {
      expect(directoryAutocompleteSearch(query, "/project", "/home/user")).toEqual({
        directory: "/project",
        prefix: "",
        query,
      })
      expect(resolveDirectory(query, "/project", "/home/user")).toBe(`/project/${query}`)
    }
  })

  test.skipIf(process.platform !== "win32")("offers repeated parents as exact Windows destinations", () => {
    const search = directoryAutocompleteSearch("..\\..", "C:\\work\\app\\src", "C:\\Users\\user")
    expect(search).toEqual({ directory: "C:\\work", prefix: "..\\../", query: "" })
    expect(directoryAutocompleteExactValue("..\\..", search)).toBe("..\\..")
  })

  test.skipIf(process.platform !== "win32")("searches and submits Windows home paths on the home drive", () => {
    const directory = "C:\\work\\app"
    const home = "D:\\Users\\user"
    const search = directoryAutocompleteSearch("~\\Desktop", directory, home)
    expect(search).toEqual({ directory: home, prefix: "~\\", query: "Desktop" })
    const value = directoryAutocompleteResultValue("Desktop/", search)
    expect(resolveDirectory(value, directory, home)).toBe("D:\\Users\\user\\Desktop")
    const exact = "~\\Desktop\\"
    const nested = directoryAutocompleteSearch(exact, directory, home)
    expect(directoryAutocompleteExactValue(exact, nested)).toBe(exact)
    expect(resolveDirectory(exact, directory, home)).toBe(nested.directory)
    expect(nested.directory).toBe("D:\\Users\\user\\Desktop")
  })

  test.skipIf(process.platform !== "win32")("splits Windows paths on either separator", () => {
    expect(directoryAutocompleteSearch("\\code", "D:\\project", "C:\\Users\\user")).toEqual({
      directory: "D:\\",
      prefix: "\\",
      query: "code",
    })
    expect(directoryAutocompleteSearch("C:\\code", "D:\\project", "C:\\Users\\user")).toEqual({
      directory: "C:\\",
      prefix: "C:\\",
      query: "code",
    })
    expect(directoryAutocompleteSearch("C:/code", "D:\\project", "C:\\Users\\user")).toEqual({
      directory: "C:\\",
      prefix: "C:/",
      query: "code",
    })
    expect(directoryAutocompleteSearch("src\\lib", "C:\\project", "C:\\Users\\user")).toEqual({
      directory: "C:\\project\\src",
      prefix: "src\\",
      query: "lib",
    })
    expect(directoryAutocompleteSearch("C:\\project\\src\\", "D:\\project", "C:\\Users\\user")).toEqual({
      directory: "C:\\project\\src",
      prefix: "C:\\project\\src\\",
      query: "",
    })
  })
})

describe("directoryAutocompleteResultValue", () => {
  test("preserves explicit roots", () => {
    expect(
      directoryAutocompleteResultValue("projects/", directoryAutocompleteSearch("~/", "/project", "/home/user")),
    ).toBe("~/projects/")
    expect(
      directoryAutocompleteResultValue("src/", directoryAutocompleteSearch("../", "/project/pkg", "/home/user")),
    ).toBe("../src/")
  })
})

describe("directoryAutocompleteCompleteValue", () => {
  test("keeps a single trailing slash on completed directories", () => {
    expect(directoryAutocompleteCompleteValue("Desktop")).toBe("Desktop/")
    expect(directoryAutocompleteCompleteValue("Desktop/")).toBe("Desktop/")
    expect(directoryAutocompleteCompleteValue("C:/code/")).toBe("C:/code/")
  })

  test.skipIf(process.platform === "win32")("keeps POSIX literal backslashes when completing", () => {
    expect(directoryAutocompleteCompleteValue("src\\")).toBe("src\\/")
  })

  test.skipIf(process.platform !== "win32")("treats either trailing separator as complete on Windows", () => {
    expect(directoryAutocompleteCompleteValue("C:\\code")).toBe("C:\\code/")
    expect(directoryAutocompleteCompleteValue("C:\\code\\")).toBe("C:\\code\\")
    expect(directoryAutocompleteCompleteValue("C:\\code/")).toBe("C:\\code/")
    const search = directoryAutocompleteSearch("C:\\code", "D:\\project", "C:\\Users\\user")
    const value = directoryAutocompleteResultValue("code/", search)
    expect(value).toBe("C:\\code/")
    expect(directoryAutocompleteCompleteValue(value)).toBe("C:\\code/")
  })
})

describe("directoryAutocompleteExactValue", () => {
  test("includes complete explicit roots", () => {
    expect(
      directoryAutocompleteExactValue("../..", directoryAutocompleteSearch("../..", "/project/pkg", "/home/user")),
    ).toBe("../..")
    expect(directoryAutocompleteExactValue("~", directoryAutocompleteSearch("~", "/project", "/home/user"))).toBe("~")
  })

  test("omits incomplete and implicit roots", () => {
    expect(
      directoryAutocompleteExactValue("../../src", directoryAutocompleteSearch("../../src", "/project", "/home/user")),
    ).toBeUndefined()
    expect(
      directoryAutocompleteExactValue("", directoryAutocompleteSearch("", "/project", "/home/user")),
    ).toBeUndefined()
  })
})

describe("directoryAutocompleteMatches", () => {
  test("hides dot directories for an empty component", () => {
    expect(directoryAutocompleteMatches("src/", "")).toBe(true)
    expect(directoryAutocompleteMatches(".git/", "")).toBe(false)
  })

  test("shows dot directories when explicitly filtered", () => {
    expect(directoryAutocompleteMatches(".git/", ".")).toBe(true)
    expect(directoryAutocompleteMatches(".github/", ".gi")).toBe(true)
    expect(directoryAutocompleteMatches(".zed/", ".gi")).toBe(false)
  })
})

describe("directoryRecentValue", () => {
  test("abbreviates home paths", () => {
    expect(directoryRecentValue("/home/user", "/home/user")).toBe("~")
    expect(directoryRecentValue("/home/user/projects/opencode", "/home/user")).toBe("~/projects/opencode")
  })

  test("keeps paths outside home absolute", () => {
    expect(directoryRecentValue("/project/recent", "/home/user")).toBe("/project/recent")
  })
})
