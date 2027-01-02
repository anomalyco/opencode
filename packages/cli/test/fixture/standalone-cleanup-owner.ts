import { Effect } from "effect"
import { OpenCode } from "@opencode/client"
import { Service } from "@opencode/client/effect/service"
import path from "node:path"
import { Standalone } from "../../src/services/standalone"

process.chdir(path.join(import.meta.dir, "../../../.."))

await Effect.runPromise(
  Effect.scoped(
    Effect.gen(function* () {
      const endpoint = yield* Standalone.start({
        command: [process.execPath, path.join(import.meta.dir, "../../src/index.ts"), "serve"],
      })
      const client = OpenCode.make({ baseUrl: endpoint.url, headers: Service.headers(endpoint) })
      yield* Effect.promise(async () => {
        const deadline = Date.now() + 30_000
        while (Date.now() < deadline) {
          const listed = await client.plugin.list({ location: { directory: process.cwd() } })
          if (listed.data?.some((plugin) => plugin.id === "probe.cleanup")) return
          await Bun.sleep(100)
        }
        throw new Error("probe plugin never loaded")
      })
      console.log("STANDALONE_READY")
    }),
  ),
)
