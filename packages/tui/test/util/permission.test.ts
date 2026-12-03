import { expect, test } from "bun:test"
import { permissionPresentation } from "../../src/util/permission"

test("preserves permission roots and self-contained metadata", () => {
  expect(permissionPresentation({ action: "external_directory", resources: ["/*"] }).title).toBe(
    "Access external directory /",
  )
  expect(permissionPresentation({ action: "external_directory", resources: ["C:/*"] }).title).toBe(
    "Access external directory C:/",
  )
  expect(
    permissionPresentation({ action: "webfetch", resources: [], metadata: { url: "https://example.com" } }),
  ).toMatchObject({
    title: "WebFetch https://example.com",
    lines: ["URL: https://example.com"],
  })
  expect(permissionPresentation({ action: "websearch", resources: [], metadata: { query: "releases" } })).toMatchObject(
    {
      title: 'Web Search "releases"',
      lines: ["Query: releases"],
    },
  )
})

const info = (file: string, patch: string) => ({ file, patch, additions: 1, deletions: 1, status: "modified" })

test("edit permission exposes every file of a multi-file patch", () => {
  const result = permissionPresentation({
    action: "edit",
    resources: ["src/old.ts", "src/new.ts", "src/other.ts"],
    metadata: { diff: "combined", files: [info("src/new.ts", "new-diff"), info("src/other.ts", "other-diff")] },
  })
  expect(result.title).toBe("Edit 2 files")
  expect(result.files).toEqual([
    { file: "src/new.ts", diff: "new-diff" },
    { file: "src/other.ts", diff: "other-diff" },
  ])
})

test("edit permission keeps the single-file title and diff", () => {
  const result = permissionPresentation({
    action: "edit",
    resources: ["src/a.ts"],
    metadata: { files: [info("src/a.ts", "a-diff")] },
  })
  expect(result).toMatchObject({ title: "Edit src/a.ts", diff: "a-diff", files: undefined })
})
