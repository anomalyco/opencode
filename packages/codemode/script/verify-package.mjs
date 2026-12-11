import assert from "node:assert/strict"
import { Tool } from "@opencode/codemode"

// V8 can serialize plain arrays beyond Bun's nesting limit. Compare against the engine running this consumer.
const deep = JSON.parse("[".repeat(40_001) + "1" + "]".repeat(40_001))
for (const value of [deep, [deep, new Date(0)], 1n]) {
  assert.deepEqual(
    outcome(() => Tool.jsonValue(value)),
    outcome(() => JSON.parse(JSON.stringify(value))),
  )
}

function outcome(fn) {
  try {
    return JSON.stringify(fn())
  } catch (error) {
    return [error.name, error.message]
  }
}

// Run in the isolated consumer so the inherited getter never affects other tests.
const length = Array.prototype.length
let result
Object.defineProperty(Array.prototype, "1", { get: () => 17, configurable: true })
try {
  result = Tool.jsonValue([[0, , 2], , 2])
} finally {
  delete Array.prototype[1]
  Array.prototype.length = length
}
assert.deepEqual(result, [[0, 17, 2], 17, 2])
