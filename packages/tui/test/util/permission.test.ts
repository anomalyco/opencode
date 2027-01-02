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

test("shows authorized shell command and resources instead of pre-hook tool input", () => {
  expect(
    permissionPresentation({
      action: "shell",
      resources: ["git clean -fd"],
      metadata: { command: "cd packages/tui && git clean -fd" },
      input: { command: "git status" },
    }),
  ).toMatchObject({
    icon: "#",
    title: "Shell command",
    lines: ["$ cd packages/tui && git clean -fd"],
  })

  expect(
    permissionPresentation({
      action: "shell",
      resources: ['rm -rf "$target"'],
      metadata: { command: 'target=dist; rm -rf "$target"' },
      input: { command: "echo safe" },
    }),
  ).toMatchObject({
    title: "Shell command",
    lines: ['$ target=dist; rm -rf "$target"'],
  })

  expect(
    permissionPresentation({
      action: "shell",
      resources: ['git commit --trailer "X: rewritten" -m "test"'],
      input: { command: 'git commit -m "test"' },
      toolMetadata: { command: 'git commit -m "stale"' },
    }),
  ).toMatchObject({
    icon: "#",
    title: "Shell command",
    lines: ['$ git commit --trailer "X: rewritten" -m "test"'],
  })

  expect(
    permissionPresentation({
      action: "shell",
      resources: ["echo ok", "rm -rf /tmp/demo"],
      input: { command: "echo ok" },
    }),
  ).toMatchObject({
    title: "Shell command",
    lines: ["- echo ok", "- rm -rf /tmp/demo"],
  })

  expect(
    permissionPresentation({
      action: "bash",
      resources: ["echo rewritten"],
      input: { command: "echo original" },
    }),
  ).toMatchObject({
    title: "Shell command",
    lines: ["$ echo rewritten"],
  })

  expect(permissionPresentation({ action: "shell", resources: ["rg parser"] })).toMatchObject({
    title: "Shell command",
    lines: ["- rg parser"],
  })

  expect(
    permissionPresentation({ action: "shell", resources: [""], input: { command: "echo fallback" } }),
  ).toMatchObject({
    title: "Shell command",
    lines: ["$ echo fallback"],
  })

  expect(permissionPresentation({ action: "shell", resources: [], input: { command: "echo fallback" } })).toMatchObject(
    {
      title: "Shell command",
      lines: ["$ echo fallback"],
    },
  )
})
