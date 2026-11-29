import { expect } from "bun:test"
import { Effect, Schema } from "effect"
import { Machine } from "@opencode/core/machine/index"
import messages from "./fixture/machine-v2.json"
import { it } from "./lib/effect"

// This fixture was shipped at 3b38a77c09^; it is evidence of message shapes, not of a complete worker contract.
it.effect("preserves the recorded v2 messages without admitting a v2 worker", () =>
  Effect.sync(() => {
    for (const message of messages.to_worker) {
      const decoded = Schema.decodeUnknownSync(Machine.ToWorker)(message)
      expect(Schema.encodeSync(Schema.fromJsonString(Machine.ToWorker))(decoded)).toBe(JSON.stringify(message))
    }
    for (const message of messages.from_worker) {
      const decoded = Schema.decodeUnknownSync(Machine.FromWorker)(message)
      expect(Schema.encodeSync(Schema.fromJsonString(Machine.FromWorker))(decoded)).toBe(JSON.stringify(message))
    }
    expect(() =>
      Schema.decodeUnknownSync(Machine.Hello)({
        type: "hello",
        protocol: 2,
        os: "linux",
        arch: "x64",
        home: "/home/worker",
        instance: "worker",
        processes: [],
      }),
    ).toThrow()
  }),
)
