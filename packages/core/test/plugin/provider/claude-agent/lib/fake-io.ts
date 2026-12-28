export * as FakeIO from "./fake-io"

import type { ClaudeIO } from "@opencode/core/plugin/provider/claude-agent/claude/io"
import type { FakeClaude } from "./fake-claude"

export const EXECUTABLE = "/fake/bin/claude"
export const STAMP = `${EXECUTABLE}:1`

export function make(input: {
  readonly claude: FakeClaude.Fake
  readonly env?: Record<string, string | undefined>
  readonly transport?: ClaudeIO.Interface["transport"]
}): ClaudeIO.Interface {
  return {
    spawn: input.claude.spawn,
    which: () => EXECUTABLE,
    stamp: async () => STAMP,
    env: () => input.env ?? {},
    directoryExists: async () => true,
    sessionExists: async () => true,
    fork: input.claude.fork,
    remove: input.claude.remove,
    transport: input.transport ?? (() => Promise.reject(new Error("This test has no search claude"))),
  }
}
