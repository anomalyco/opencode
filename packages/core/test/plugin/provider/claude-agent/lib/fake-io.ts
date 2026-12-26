export * as FakeIO from "./fake-io"

import type { ClaudeIO } from "@opencode/core/plugin/provider/claude-agent/claude/io"
import type { FakeClaude } from "./fake-claude"

export const EXECUTABLE = "/fake/bin/claude"

export function make(input: {
  readonly claude: FakeClaude.Fake
  readonly env?: Record<string, string | undefined>
  readonly directoryExists?: boolean
  readonly stamp?: string
  readonly transport?: ClaudeIO.Interface["transport"]
}): ClaudeIO.Interface {
  return {
    spawn: input.claude.spawn,
    which: () => EXECUTABLE,
    env: () => input.env ?? {},
    directoryExists: async () => input.directoryExists ?? true,
    executableStamp: async () => input.stamp,
    sessionExists: async () => true,
    fork: input.claude.fork,
    remove: input.claude.remove,
    transport: input.transport ?? (() => Promise.reject(new Error("This test has no search claude"))),
  }
}
