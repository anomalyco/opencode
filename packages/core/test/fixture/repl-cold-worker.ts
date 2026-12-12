// Runs one Code Mode REPL cell over an existing database in a fresh process, as the first execute after a restart:
// nothing warmed, no interpreter cached, the session restored from SQLite.
import { CodeMode } from "@opencode/codemode"
import { Global } from "@opencode/util/global"
import { Context, Effect, Layer } from "effect"
import { CodeModeRepl } from "@opencode/core/codemode/repl"
import { Database } from "@opencode/core/database/database"
import { SessionSchema } from "@opencode/core/session/schema"

const input: { readonly db: string; readonly sessionID: string; readonly code: string } = JSON.parse(process.argv[2]!)

const result = await Effect.gen(function* () {
  const db = Context.get(yield* Layer.build(Database.layer({ path: input.db })), Database.Service).db
  const repl = yield* CodeModeRepl.make
  return yield* repl
    .program({
      db,
      sessionID: SessionSchema.ID.make(input.sessionID),
      messageID: undefined,
      runID: "cold",
      runtime: CodeMode.make({}),
      extensions: [],
      modeKey: "full:plain",
      code: input.code,
      bindings: undefined,
    })
    .run()
}).pipe(Effect.scoped, Effect.provide(Global.layerWith({})), Effect.runPromise)

console.log(JSON.stringify(result))
