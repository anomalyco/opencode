export * as SessionMute from "./session-mute.js"

import { Schema } from "effect"
import { NonNegativeInt } from "./schema.js"

/** Silences a Session's notifications on every client. It ends by itself: nothing clears a mute whose `until` passed. */
export interface Mute extends Schema.Schema.Type<typeof Mute> {}
export const Mute = Schema.Struct({
  until: NonNegativeInt.pipe(Schema.optionalKey).annotate({
    description: "When the mute ends, in milliseconds since the Unix epoch. Absent when it lasts until it is cleared.",
  }),
}).annotate({ identifier: "Session.Mute" })
