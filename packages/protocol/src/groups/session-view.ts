import { Session } from "@opencode/schema/session"
import { SessionMessage } from "@opencode/schema/session-message"
import { SessionView } from "@opencode/schema/session-view"
import { Schema } from "effect"
import { HttpApiEndpoint, OpenApi } from "effect/http-api"
import {
  ConflictError,
  InvalidRequestError,
  MessageNotFoundError,
  ServiceUnavailableError,
  SessionNotFoundError,
} from "../errors.js"

// Reject empty, padded and non-decimal strings that Number() would accept as 0 or an integer.
const Integer = Schema.String.check(Schema.isPattern(/^(?:0|[1-9]\d*)$/)).pipe(
  Schema.decodeTo(Schema.NumberFromString.check(Schema.isInt(), Schema.isGreaterThanOrEqualTo(0))),
)

/** Lives in the `server.experimental` group (see `groups/experimental.ts`). */
export const SessionViewEndpoints = [
  HttpApiEndpoint.get("sessionView.message", "/api/experimental/session/:sessionID/view/message", {
    params: { sessionID: Session.ID },
    query: {
      before: Schema.optional(Integer).annotateKey({ description: "Only messages with a lower seq." }),
      maxBytes: Schema.optional(Integer).annotateKey({
        description:
          "How much JSON the messages may take, before compression: 40960 unless given, and clamped to between 4096 and 1048576. The newest message is always sent.",
      }),
    },
    success: SessionView.Page,
    error: [InvalidRequestError, SessionNotFoundError, ServiceUnavailableError],
  }).annotateMerge(
    OpenApi.annotations({
      identifier: "experimental.sessionView.message",
      summary: "List compact session messages",
      description:
        "Get a page of a session's newest messages, or those before `before`, with tool calls, reasoning and synthetic messages reduced to what a transcript shows. The ETag covers the body, so If-None-Match answers 304 while nothing changed. Behind the session_view flag. Experimental: may change without compatibility guarantees.",
      transform: (operation) => ({ ...operation, tags: ["experimental"] }),
    }),
  ),
  HttpApiEndpoint.get(
    "sessionView.part",
    "/api/experimental/session/:sessionID/view/message/:messageID/part/:ordinal",
    {
      params: { sessionID: Session.ID, messageID: SessionMessage.ID, ordinal: Integer },
      query: {
        detailRevision: Schema.optional(Schema.String).annotateKey({
          description: "The one in the summary this is for. Answers 409 once the content has changed since.",
        }),
      },
      success: SessionView.PartDetail,
      error: [InvalidRequestError, SessionNotFoundError, MessageNotFoundError, ConflictError, ServiceUnavailableError],
    },
  ).annotateMerge(
    OpenApi.annotations({
      identifier: "experimental.sessionView.part",
      summary: "Get compact message detail",
      description:
        "Get everything behind a compact message: one part of an assistant message by its position in `content`, or a whole message of another kind at position 0. The ETag covers the body. The detail of a text with streaming: true or of a running tool call keeps growing under one detailRevision until it ends, so don't cache it by that. Behind the session_view flag. Experimental: may change without compatibility guarantees.",
      transform: (operation) => ({ ...operation, tags: ["experimental"] }),
    }),
  ),
] as const
