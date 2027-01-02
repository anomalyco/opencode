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
  expect(
    permissionPresentation({
      action: "handoff",
      resources: ["*"],
      metadata: { message: "Add a 5-minute TTL.\nKeep the LRU cap." },
    }),
  ).toMatchObject({
    icon: "→",
    title: "Send to main agent",
    lines: ["Add a 5-minute TTL.", "Keep the LRU cap."],
  })
  expect(
    permissionPresentation({
      action: "handoff",
      resources: ["*"],
      input: { message: "Fallback from tool input" },
    }),
  ).toMatchObject({
    title: "Send to main agent",
    lines: ["Fallback from tool input"],
  })
})

test("presents every file of a multi-file edit", () => {
  const presentation = permissionPresentation(
    {
      action: "edit",
      resources: ["/work/alpha.ts", "/work/beta.ts", "/work/gamma.ts"],
      metadata: {
        files: [
          { file: "/work/alpha.ts", patch: "@@ -1 +1 @@\n-old\n+alpha\n" },
          { file: "/work/beta.ts", patch: "@@ -1 +1 @@\n-old\n+beta\n" },
          { file: "/work/gamma.ts" },
        ],
      },
    },
    (value) => value.replace("/work/", ""),
  )
  expect(presentation.title).toBe("Edit 3 files")
  expect(presentation.files).toEqual([
    { file: "alpha.ts", diff: "@@ -1 +1 @@\n-old\n+alpha\n" },
    { file: "beta.ts", diff: "@@ -1 +1 @@\n-old\n+beta\n" },
    { file: "gamma.ts", diff: "" },
  ])
})

test("keeps the path in the title when one file is edited twice", () => {
  const presentation = permissionPresentation({
    action: "edit",
    resources: ["alpha.ts"],
    metadata: {
      files: [
        { file: "alpha.ts", patch: "@@ -1 +1 @@\n-old\n+first\n" },
        { file: "alpha.ts", patch: "@@ -9 +9 @@\n-old\n+second\n" },
      ],
    },
  })
  expect(presentation.title).toBe("Edit alpha.ts")
  expect(presentation.files?.map((item) => item.diff).join("")).toContain("+second")
})
