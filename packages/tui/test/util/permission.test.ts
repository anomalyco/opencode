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
  expect(
    permissionPresentation({
      action: "artifact_publish",
      resources: ["console:opencode.ai:org_1:private"],
      metadata: {
        title: "Report",
        provider: "console",
        destination: "console:opencode.ai:org_1",
        visibility: "private",
      },
    }),
  ).toMatchObject({ title: 'Publish "Report" to console:opencode.ai:org_1 (private)', lines: [] })
})

test("shows every file of a multi-file edit", () => {
  const files = [
    { file: "src/alpha.ts", patch: "--- alpha\n+alpha", status: "modified" },
    { file: "src/beta.ts", patch: "--- beta\n+beta", status: "modified" },
    { file: "src/gamma.ts", patch: "--- gamma\n+gamma", status: "added" },
  ]
  const presentation = permissionPresentation({
    action: "edit",
    resources: files.map((item) => item.file),
    metadata: { diff: files.map((item) => item.patch + "\n").join(""), files },
  })
  expect(presentation.title).toBe("Edit 3 files")
  expect(presentation.files).toEqual(files.map((item) => ({ file: item.file, diff: item.patch })))
  expect(presentation.diff).toContain("+gamma")
})

test("keeps the single-file edit presentation", () => {
  const presentation = permissionPresentation({
    action: "edit",
    resources: ["src/alpha.ts"],
    metadata: { files: [{ file: "src/alpha.ts", patch: "--- alpha\n+alpha" }] },
  })
  expect(presentation).toMatchObject({ title: "Edit src/alpha.ts", diff: "--- alpha\n+alpha" })
  expect(presentation.files).toBeUndefined()
})
