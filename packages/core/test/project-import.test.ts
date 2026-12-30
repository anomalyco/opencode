import { expect, test } from "bun:test"
import path from "path"
import { githubRemote, safeZipPath } from "../src/project-import"

test("ZIP entries reject traversal and absolute paths but keep nested relative files", () => {
  expect(safeZipPath("site/src/main.ts")).toBe(path.join("site", "src", "main.ts"))
  expect(safeZipPath("../outside.txt")).toBeUndefined()
  expect(safeZipPath("site/../../outside.txt")).toBeUndefined()
  expect(safeZipPath("/outside.txt")).toBeUndefined()
  expect(safeZipPath("C:/outside.txt")).toBeUndefined()
  expect(safeZipPath("site\\outside.txt")).toBeUndefined()
})

test("GitHub imports accept repository identifiers and GitHub URLs only", () => {
  expect(githubRemote("owner/repo")).toBe("https://github.com/owner/repo.git")
  expect(githubRemote("https://github.com/owner/repo.git")).toBe("https://github.com/owner/repo.git")
  expect(githubRemote("git@github.com:owner/repo.git")).toBe("https://github.com/owner/repo.git")
  expect(githubRemote("https://example.com/owner/repo")).toBeUndefined()
  expect(githubRemote("ext::sh -c evil")).toBeUndefined()
})
