import type { SessionInfo } from "@opencode/client/promise"
import { ConsoleWatches, ConsoleWatchList } from "@opencode/schema/session-metadata"
import { Option, Schema } from "effect"

const decode = Schema.decodeUnknownOption(ConsoleWatchList)

/** The next accepted Console watch this session owns to expire, or none when its recorded watches have ended. */
export function activeConsoleWatch(session: SessionInfo | undefined, now: number) {
  if (!session?.metadata?.[ConsoleWatches]) return

  return Option.getOrUndefined(decode(session.metadata[ConsoleWatches]))
    ?.filter((watch) => watch.sessionID === session.id && watch.expiresAt > now)
    .toSorted((a, b) => a.expiresAt - b.expiresAt)[0]
}
