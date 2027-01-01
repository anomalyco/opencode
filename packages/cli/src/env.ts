import { Config } from "effect"
import { stripLauncherEnv } from "@opencode/util/launcher-env"

// Every environment variable the CLI reads, in one place. Consumers yield
// these instead of touching process.env so the full surface stays visible,
// typed, and redacted where secret.

// The opencode server password: sent by clients connecting to an explicit
// --server, and adopted by a manually run or standalone server. The legacy
// name is still honored.
export const password = Config.Redacted("OPENCODE_PASSWORD").pipe(
  Config.orElse(() => Config.Redacted("OPENCODE_SERVER_PASSWORD")),
  Config.withDefault(undefined),
)

// Asset paths the standalone Node launcher set for this process are not the user's environment.
export function session() {
  return Object.fromEntries(
    Object.entries(stripLauncherEnv(process.env)).filter(
      ([name]) => name !== "OPENCODE_PASSWORD" && name !== "OPENCODE_SERVER_PASSWORD",
    ),
  )
}

export * as Env from "./env"
