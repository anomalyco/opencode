# Decision Inbox

Status: **Draft.** Phase 1 is implemented in the desktop/web experimental Inbox sidebar. Later phases are proposals.

A person who runs many agents needs one queue of the decisions only they can make, sorted by importance rather than recency, answered with one key. The decision inbox turns the session list into that queue. Each item is an ordinary session that an agent (usually an overseer) creates and marks with metadata. The person answers inside the session, so the agent that asked gets the answer as a normal message and continues.

It is modelled on a prioritized decision queue and on Superhuman's triage keys: one item at a time, a recommendation and numbered options, answered items leave, the next opens, and an inbox-zero state.

"Inbox" here is a sidebar section. It is unrelated to core's `session_inbox` prompt queue (see [Session](./session.md)).

## Data model

No new core concept. The convention lives in session metadata, which is opaque to core, durable, settable at `POST /api/session` and replaced whole by `PATCH /api/session/:sessionID`, and pushed to clients by `session.metadata.updated`. Schema: `packages/schema/src/session-decision.ts` (`SessionDecision`).

`metadata.decisionInbox` is one of:

| `kind`     | Meaning                                                                   | Fields                                                                                                                                                                                                                                                      |
| ---------- | ------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `decision` | A decision the person makes.                                              | `priority` (number, higher first), `status` (`open` default, `answered`, `snoozed`), `summary` (what needs doing), `recommendation`, `options[]` (`label`, optional `reply`), `links[]` (`label`, `url`), `snoozedUntil` (ms), `answer` (index of the pick) |
| `digest`   | The "Done for you" item: what agents finished without needing the person. | `summary`, `links[]`                                                                                                                                                                                                                                        |
| `agent`    | A lead or overseer agent's own long-running session.                      | none                                                                                                                                                                                                                                                        |

Clients ignore metadata that does not decode, so a malformed item shows as a plain session instead of breaking the list. Because `PATCH` replaces metadata, writers read the session, change `decisionInbox`, and send the whole record back. Children inherit metadata, so an agent that creates child sessions from an inbox item passes its own metadata (for example `{}`) to keep them out of the Inbox.

### Creating an item

```sh
opencode api POST /api/session '{
  "title": "Acme renewal terms",
  "metadata": { "decisionInbox": {
    "kind": "decision", "priority": 90,
    "summary": "Acme wants a 3-year term at 12% off and asks for an answer today.",
    "recommendation": "Counter at 8% off with an annual price review.",
    "options": [{ "label": "Counter at 8%" }, { "label": "Accept 12%" }, { "label": "Book a call first" }],
    "links": [{ "label": "Thread", "url": "https://…" }]
  } }
}'
```

The agent then sends the full context as a message into that session, so opening the item shows the whole case. No server change was needed.

## Sidebar

The inbox lives in the existing left-hand session sidebar, not on a separate screen.

1. **Inbox** at the top: pending decisions sorted by `priority` (ties: most recently updated first), with a count badge on the header. The newest `digest` session is pinned as the section's last row. With no pending decisions the section shows "Inbox zero" above the digest. The section appears only once some session uses the convention, so people who don't use it see no change.
2. **Working on**: the person's own sessions, as today (recency, attention states, pins, archive).

Sessions with `kind: "agent"` are hidden from the sidebar entirely. The person reaches them through the overseer or by search; one that is open still shows at the top while it is open, as any open session does.

A decision is pending while `status` is `open`, or `snoozed` with `snoozedUntil` in the past. Answered and still-snoozed decisions fall back into Working on like any other session.

Each decision row shows the session title, the summary, the recommendation, numbered options and links. The digest row shows "Done for you" and its summary.

## Keys

With focus in the sidebar list:

| Key                | Action                                                                                                                   | Phase |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------ | ----- |
| `1`–`9`            | Answer with that option: mark `answered`, send the option's `reply` (or label) into the session, open the next decision. | 1     |
| `j` / `k`          | Next / previous row (also `↓` / `↑`).                                                                                    | 1     |
| `Enter`            | Open the item.                                                                                                           | 1     |
| `e`                | Edit: open the item with the composer focused, prefilled with the recommended option.                                    | 2     |
| `s`                | Snooze: `status: snoozed`, `snoozedUntil` from a small picker (later today, tomorrow, next week).                        | 2     |
| `v` / hold         | Voice note answer, through the existing voice input.                                                                     | 2     |
| `e` on digest, `#` | Archive the digest after reading.                                                                                        | 2     |

Answering sends a plain user message, which starts the agent. The item leaves the section at once because the client remembers the updated metadata before the request returns.

## Mobile

The iOS app (`anomalyco/opencode-ios`) has its own Inbox sidebar (`OpenCode/Drawer/InboxSidebarFeature*.swift`, `InboxSidebarList.swift`) that mirrors the desktop one. It needs the same three things, reading the same metadata:

- Decode `metadata.decisionInbox` on `Session.Info`; split sessions into Inbox (priority order, digest last, count badge, "Inbox zero") and the existing sections; drop `kind: "agent"`.
- A decision row with summary, recommendation and option buttons; tapping an option does the same `PATCH` then prompt as desktop, then opens the next item.
- Later: push. A new push `type: "decision"` with `attention: true` and the options as notification actions answers from the lock screen (see [Push](./push.md)).

Android (`anomalyco/opencode-android`) follows the same contract.

## Phases

1. **Done here.** `SessionDecision` schema; desktop/web Inbox section in the experimental Inbox sidebar with priority order, count badge, pinned digest, inbox zero, hidden agent sessions, number-key and click answering that opens the next item, `j`/`k`.
2. Snooze, edit and voice keys; a global shortcut to jump to the next decision from anywhere; archive the digest.
3. iOS and Android sections; decision push notifications with actions.
4. If the convention holds, promote it: a typed, experimental `PATCH /api/experimental/session/:id/decision` that merges fields instead of replacing metadata, an `opencode.decision.create` tool for agents, and TUI support.
