import { NodeServices } from "@effect/platform-node"
import { Service, type StopOptions } from "@opencode/client/effect/service"
import { Global } from "@opencode/util/global"
import { expect, spyOn, test } from "bun:test"
import { Console, Effect, Stdio } from "effect"
import fs from "node:fs/promises"
import os from "node:os"
import path from "node:path"
import { Commands } from "../src/commands/commands"
import restart from "../src/commands/handlers/service/restart"
import { Runtime } from "../src/framework/runtime"
import { OPENCODE_VERSION } from "../src/version"

test("service restart hands off persistent terminals unless --no-handoff is passed", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-service-restart-handoff-"))
  const stops: Array<StopOptions> = []
  const stop = spyOn(Service, "stop").mockImplementation((options) => {
    stops.push(options ?? {})
    return Effect.void
  })
  const ensure = spyOn(Service, "ensure").mockImplementation(() =>
    Effect.succeed({ url: "http://127.0.0.1:4096", auth: undefined }),
  )
  const output: Array<string> = []
  const write = spyOn(process.stdout, "write").mockImplementation((chunk) => {
    output.push(String(chunk))
    return true
  })
  const restartCommand = Commands.commands.service.commands.restart
  const run = (args: ReadonlyArray<string>) =>
    Effect.runPromise(
      Runtime.run(
        Commands,
        [
          {
            spec: restartCommand.spec,
            load: async () => ({ default: (input) => restart(input as { readonly handoff: boolean }) }),
          },
        ],
        { version: OPENCODE_VERSION },
      ).pipe(
        Effect.provideService(
          Console.Console,
          Object.assign(Object.create(console), { log: () => {}, error: () => {} }),
        ),
        Effect.provide(Stdio.layerTest({ args: Effect.succeed(args) })),
        Effect.provide(Global.layerWith({ config: path.join(root, "config"), state: path.join(root, "state") })),
        Effect.provide(NodeServices.layer),
      ),
    )
  try {
    await run(["service", "restart"])
    await run(["service", "restart", "--no-handoff"])
    expect(stops.map((options) => options.pty)).toEqual(["handoff", "clear"])
    expect(output).toEqual(["http://127.0.0.1:4096" + os.EOL, "http://127.0.0.1:4096" + os.EOL])
  } finally {
    stop.mockRestore()
    ensure.mockRestore()
    write.mockRestore()
    await fs.rm(root, { recursive: true, force: true })
  }
})
