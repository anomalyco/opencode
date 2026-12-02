export * as HiveBuiltin from "./builtin.js"

import { Hive } from "@opencode/schema/hive"
import { Result } from "effect"
import { validateSwarm } from "./compile.js"
import { hivemind } from "./builtin/hivemind.js"

/** Built-in swarms. They are validated like user files so a bad edit to one fails tests, not users. */
export const swarms: ReadonlyArray<Hive.Swarm> = [builtin("builtin/hivemind", hivemind)]

function builtin(path: string, input: unknown): Hive.Swarm {
  const result = validateSwarm(input, path)
  if (Result.isFailure(result)) throw new Error(result.failure.message)
  return { ...result.success, builtin: true }
}
