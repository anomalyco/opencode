export * as SessionSearchTools from "./session-search.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import { Session } from "@opencode/schema/session"
import { Effect, Schema } from "effect"
import { Flag } from "../../flag.js"
import { SessionMessage } from "../../session/message.js"
import { SessionSearch } from "../../session/search.js"

export const SearchInput = Schema.Struct({
  query: Schema.optionalKey(Schema.String).annotate({
    description: "Keywords or phrases; omit to list.",
  }),
  scope: Schema.optionalKey(Schema.Literals(["all", "project"])).annotate({
    description: 'Default "all". Ignored when sessionID or directory is set.',
  }),
  sessionID: Schema.optionalKey(Session.ID).annotate({
    description: "Limit to one session.",
  }),
  directory: Schema.optionalKey(Schema.String).annotate({
    description: "This directory or below.",
  }),
  subagents: Schema.optionalKey(Schema.Boolean).annotate({
    description: "Include subagent sessions. Defaults to true when query is set, false when listing.",
  }),
  sort: Schema.optionalKey(Schema.Literals(["relevance", "recent"])).annotate({
    description: 'Search order; default "relevance" ("recent" = newest matching message first).',
  }),
  since: Schema.optionalKey(Schema.String).annotate({
    description: 'At or after UTC ISO 8601, e.g. "2026-11-01" or "2026-11-01T12:00:00Z".',
  }),
  until: Schema.optionalKey(Schema.String).annotate({
    description: "At or before UTC ISO 8601 (date includes full day).",
  }),
  limit: Schema.optionalKey(Schema.Int).annotate({
    description: "Default 5 (max 20) when searching, 20 (max 100) when listing.",
  }),
  offset: Schema.optionalKey(Schema.Int.check(Schema.isGreaterThanOrEqualTo(0))).annotate({
    description: "List offset.",
  }),
})

export const ReadInput = Schema.Struct({
  sessionID: Session.ID.annotate({ description: "Session to read." }),
  messageID: Schema.optionalKey(SessionMessage.ID).annotate({
    description: "Anchor message, from session.search or a cursor. Omit to start from the newest or oldest message.",
  }),
  direction: Schema.optionalKey(Schema.Literals(["around", "before", "after"])).annotate({
    description:
      'Which messages to read relative to the anchor (default "around"). Without messageID, "around" and "before" read the newest messages and "after" the oldest.',
  }),
  limit: Schema.optionalKey(Schema.Int).annotate({
    description: "Number of messages. Default 7, at most 50.",
  }),
  full: Schema.optionalKey(Schema.Boolean).annotate({
    description: "Show each tool call's full input, output and error, and include system messages. Default false.",
  }),
})

export const Plugin = {
  id: "opencode.tool.session-search",
  effect: Effect.fn("SessionSearchTools.Plugin")(function* (ctx: Context) {
    const search = yield* SessionSearch.Service
    const flags = yield* Flag.Service
    const enabled = () => flags.current().sqlite_fts.enabled
    const failure = (error: { readonly message: string }) => new ToolFailure({ message: error.message, error })

    yield* ctx.tool
      .transform((editor) => {
        if (!enabled()) return
        editor.add({
          name: "search",
          description:
            'Search or list past sessions (titles, user and assistant messages, compaction summaries). Matches messages containing all query words; supports "exact phrase" and prefix*. Omit query to list newest first. Read hits with opencode.session.read({ sessionID, messageID }).',
          input: SearchInput,
          output: SessionSearch.SearchOutput,
          options: { namespace: "opencode.session", codemode: { idempotent: true } },
          execute: (input) =>
            search
              .search({ ...input, projectID: input.scope === "project" ? ctx.location.project.id : undefined })
              .pipe(
                Effect.map((output) => ({ output })),
                Effect.mapError(failure),
              ),
        })
        editor.add({
          name: "read",
          description:
            'Read messages from one session, including history from before compaction. With messageID (from opencode.session.search), returns messages around it; direction "before" or "after" reads only one side. Without messageID, reads the newest messages, or the oldest with direction "after". Tool calls are one-line summaries in calls unless full is true. To keep reading, pass older as messageID with direction "before", or newer with direction "after"; pages never repeat.',
          input: ReadInput,
          output: SessionSearch.ReadOutput,
          options: { namespace: "opencode.session", codemode: { idempotent: true } },
          execute: (input) =>
            search.read(input).pipe(
              Effect.map((output) => ({ output })),
              Effect.mapError(failure),
            ),
        })
      })
      .pipe(Effect.orDie)
  }),
}
