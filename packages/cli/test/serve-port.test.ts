import { NodeServices } from "@effect/platform-node"
import { expect, test } from "bun:test"
import { Effect, Exit, Option } from "effect"
import { Command } from "effect/cli"
import { Commands } from "../src/commands/commands"

test.each([
  { args: [], port: undefined },
  { args: ["--port", "0"], port: 0 },
  { args: ["--port", "4096"], port: 4096 },
  { args: ["--port", "65535"], port: 65535 },
])("serve accepts port flag: $args", async ({ args, port }) => {
  const received: (number | undefined)[] = []
  const command = Commands.commands.serve.spec.pipe(
    Command.withHandler((input) => Effect.sync(() => void received.push(Option.getOrUndefined(input.port)))),
  )
  await Effect.runPromise(Command.runWith(command, { version: "test" })(args).pipe(Effect.provide(NodeServices.layer)))
  expect(received).toEqual([port])
})

test.each([{ args: ["--port", "65536"] }, { args: ["--port", "99999"] }, { args: ["--port=-1"] }])(
  "serve rejects an out-of-range port flag: $args",
  async ({ args }) => {
    const received: unknown[] = []
    const command = Commands.commands.serve.spec.pipe(
      Command.withHandler((input) => Effect.sync(() => void received.push(input.port))),
    )
    const result = await Effect.runPromise(
      Command.runWith(command, { version: "test", renderErrors: false })(args).pipe(
        Effect.exit,
        Effect.provide(NodeServices.layer),
      ),
    )
    expect(Exit.isFailure(result)).toBe(true)
    expect(received).toEqual([])
  },
)
