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
      action: "opencode_api",
      resources: ["POST /api/session/ses_1/prompt"],
      metadata: {
        method: "POST",
        url: "opencode:///api/session/ses_1/prompt",
        directory: "/other/repo",
        body: '{"text":"hi"}',
      },
    }),
  ).toMatchObject({
    icon: "%",
    title: "OpenCode API POST opencode:///api/session/ses_1/prompt",
    lines: ["Request: POST opencode:///api/session/ses_1/prompt", "Directory: /other/repo", 'Body: {"text":"hi"}'],
  })
  expect(
    permissionPresentation({
      action: "opencode_api",
      resources: ["GET /api/info"],
      metadata: { method: "GET", url: "opencode:///api/info" },
    }),
  ).toMatchObject({
    icon: "%",
    title: "OpenCode API GET opencode:///api/info",
    lines: ["Request: GET opencode:///api/info"],
  })
})
