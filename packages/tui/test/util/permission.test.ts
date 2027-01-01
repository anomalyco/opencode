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

test("renders observable doom_loop metadata from local tool input without relying on metadata summaries", () => {
  expect(
    permissionPresentation({
      action: "doom_loop",
      resources: ["shell:0123456789abcdef"],
      input: { command: "git status --short" },
      metadata: {
        source: "opencode.doom.loop",
        signal: "a",
        tool: "shell",
        count: 6,
      },
    }),
  ).toEqual({
    icon: "⟳",
    title: "Continue after identical tool outputs",
    lines: [
      "Signal A: shell returned identical output 6 times in a row.",
      "$ git status --short",
      "Allow continues this call; reject with feedback to steer the model; plain reject blocks this call.",
    ],
  })

  expect(
    permissionPresentation(
      {
        action: "doom_loop",
        resources: ["read:0123456789abcdef:b"],
        input: { filePath: "/repo/src/index.ts" },
        metadata: {
          source: "opencode.doom.loop",
          signal: "b",
          tool: "read",
          count: 8,
          aStreak: 3,
        },
      },
      (value) => value.replace("/repo/", ""),
    ),
  ).toMatchObject({
    title: "Continue after repeated no-progress calls",
    lines: [
      "Signal B: 8 calls in a row produced no new information (read repeated 3 times).",
      "Path: src/index.ts",
      "Allow continues this call; reject with feedback to steer the model; plain reject blocks this call.",
    ],
  })

  expect(
    permissionPresentation(
      {
        action: "doom_loop",
        resources: ["write:0123456789abcdef:c"],
        input: { path: "/repo/src/out.ts", content: "export {}" },
        metadata: {
          source: "opencode.doom.loop",
          signal: "c",
          tool: "write",
          count: 6,
        },
      },
      (value) => value.replace("/repo/", ""),
    ),
  ).toMatchObject({
    title: "Continue after repeated identical failures",
    lines: [
      "Signal C: write failed 6 times in a row with the same error.",
      "Path: src/out.ts",
      "Allow continues this call; reject with feedback to steer the model; plain reject blocks this call.",
    ],
  })

  expect(
    permissionPresentation(
      {
        action: "doom_loop",
        resources: ["cd:0123456789abcdef"],
        input: { path: "/repo/packages/core" },
        metadata: {
          source: "opencode.doom.loop",
          signal: "a",
          tool: "cd",
          count: 6,
        },
      },
      (value) => value.replace("/repo/", ""),
    ),
  ).toMatchObject({
    title: "Continue after identical tool outputs",
    lines: [
      "Signal A: cd returned identical output 6 times in a row.",
      "Path: packages/core",
      "Allow continues this call; reject with feedback to steer the model; plain reject blocks this call.",
    ],
  })

  // Without local tool input, falls back cleanly to signal/tool/count and ignores any metadata.summary.
  expect(
    permissionPresentation({
      action: "doom_loop",
      resources: ["shell:0123456789abcdef:circuit"],
      metadata: {
        source: "opencode.doom.loop",
        signal: "circuit",
        tool: "shell",
        count: 12,
        summary: "$ should-not-be-read",
      },
    }),
  ).toMatchObject({
    title: "Pause suspected tool-call loop (circuit breaker)",
    lines: [
      "Circuit breaker: 12 consecutive calls produced no new information.",
      "Allow resets the loop counter; reject with feedback to steer; plain reject pauses until your next message (or switch models).",
    ],
  })

  expect(
    permissionPresentation({
      action: "doom_loop",
      resources: ["shell:0123456789abcdef:guard"],
      metadata: {
        source: "opencode.doom.loop",
        signal: "guard",
        tool: "shell",
        count: 3,
      },
      toolMetadata: {
        aStreak: 99,
        signal: "circuit",
      },
      input: { command: "git status" },
    }),
  ).toEqual({
    icon: "⟳",
    title: "Continue after repeated calls in one message",
    lines: [
      "Same-message guard: shell was emitted 3 times in one assistant message.",
      "$ git status",
      "Allow continues this call; reject with feedback to steer the model; plain reject blocks this call.",
    ],
  })

  expect(permissionPresentation({ action: "doom_loop", resources: [] })).toEqual({
    icon: "⟳",
    title: "Continue after repeated tool calls",
    lines: ["This keeps the session running despite a suspected tool-call loop."],
  })
})
