import { NodeServices } from "@effect/platform-node"
import { Global } from "@opencode/util/global"
import { Effect } from "effect"
import { Command } from "effect/cli"
import path from "node:path"
import { Commands } from "../../src/commands/commands"
import uninstall from "../../src/commands/handlers/uninstall"
import { Updater } from "../../src/services/updater"

process.execPath = path.join(Global.Path.home, ".opencode", "bin", "opencode")

await Effect.runPromise(
  Command.runWith(Commands.commands.uninstall.spec.pipe(Command.withHandler(uninstall)), { version: "test" })(
    process.argv.slice(2),
  ).pipe(
    Effect.provideService(Updater.Service, {
      run: () => Effect.die("Uninstall must not check for updates"),
      check: () => Effect.die("Uninstall must not check for updates"),
      apply: () => Effect.die("Uninstall must not apply updates"),
      removal: () => undefined,
      managed: () => Effect.succeed(undefined),
      method: () => Effect.succeed("curl" as const),
      latest: () => Effect.die("Uninstall must not look up versions"),
      upgrade: () => Effect.die("Uninstall must not upgrade"),
    }),
    Effect.provide(Global.layerWith({})),
    Effect.provide(NodeServices.layer),
    Effect.scoped,
  ),
)
