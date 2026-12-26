// Server events that add a transcript row other than an assistant message: a synthetic note, a shell command run
// by the user, and a compaction of the conversation so far.

import { SessionMessage } from "@opencode/schema/session-message"
import type { SessionMessageInfo } from "../promise"
import type { EventHandlers } from "./events"
import * as transcript from "./transcript"
import type { Transcript, TranscriptIndex } from "./transcript"

// The store edits that createData's message helper provides.
export interface RowTranscript {
  insert(sessionID: string, item: SessionMessageInfo): void
  update(sessionID: string, fn: (messages: Transcript, index: TranscriptIndex) => void): void
  // Records that a row changed while a transcript read was in flight.
  changed(sessionID: string, id: string): void
}

export interface RowOptions {
  readonly message: RowTranscript
  // Whether the session's transcript has been read or built here. Ended and delta events have nothing to change
  // before then.
  readonly loaded: (sessionID: string) => boolean
  // Drops a queued input that the server turned into this row.
  readonly removePending: (sessionID: string, inputID: string) => void
  // Tells a compaction request in flight that the server has seen its input.
  readonly observeCompaction: (sessionID: string, inputID: string) => void
  // Records a compaction that settled without its start row, so a transcript read in flight can
  // keep the start's identity and position when it lands.
  readonly fallbackCompaction: (sessionID: string, id: string) => void
}

export type RowEventType =
  | "session.synthetic"
  | "session.shell.started"
  | "session.shell.ended"
  | "session.compaction.started"
  | "session.compaction.delta"
  | "session.compaction.ended"
  | "session.compaction.failed"

export function createRows({ message, loaded, removePending, observeCompaction, fallbackCompaction }: RowOptions) {
  const handlers: EventHandlers<RowEventType> = {
    "session.synthetic": (event) => {
      message.insert(event.data.sessionID, {
        id: SessionMessage.ID.fromEvent(event.id),
        type: "synthetic",
        text: event.data.text,
        description: event.data.description,
        metadata: event.data.metadata,
        time: { created: event.created },
      })
    },
    "session.shell.started": (event) => {
      message.insert(event.data.sessionID, {
        id: SessionMessage.ID.fromEvent(event.id),
        type: "shell",
        shellID: event.data.shell.id,
        command: event.data.shell.command,
        status: event.data.shell.status,
        exit: event.data.shell.exit,
        metadata:
          event.data.shell.metadata.background === true ? { ...event.metadata, background: true } : event.metadata,
        time: { created: event.created },
      })
    },
    "session.shell.ended": (event) => {
      if (!loaded(event.data.sessionID)) return
      message.update(event.data.sessionID, (draft) => {
        const match = transcript.shell(draft, event.data.shell.id)
        if (!match) return
        match.status = event.data.shell.status
        match.exit = event.data.shell.exit
        match.output = event.data.output
        match.time.completed = event.created
      })
    },
    "session.compaction.started": (event) => {
      if (event.data.inputID) removePending(event.data.sessionID, event.data.inputID)
      const id = event.data.inputID ?? SessionMessage.ID.fromEvent(event.id)
      message.insert(event.data.sessionID, {
        id,
        type: "compaction",
        status: "running",
        reason: event.data.reason,
        summary: "",
        time: { created: event.created },
      })
      if (event.data.inputID) observeCompaction(event.data.sessionID, event.data.inputID)
    },
    "session.compaction.delta": (event) => {
      if (!loaded(event.data.sessionID)) return
      message.update(event.data.sessionID, (draft) => {
        const current = transcript.compaction(draft)
        if (current?.status === "running") current.summary += event.data.text
      })
    },
    "session.compaction.ended": (event) => {
      message.update(event.data.sessionID, (draft, index) => {
        const position = draft.findLastIndex((item) => item.type === "compaction" && item.status === "running")
        const current = draft[position]
        const id = current?.id ?? SessionMessage.ID.fromEvent(event.id)
        message.changed(event.data.sessionID, id)
        if (current?.type === "compaction") {
          Object.assign(current, {
            status: "completed",
            reason: event.data.reason,
            model: event.data.model,
            credentialID: event.data.credentialID,
            native: event.data.native,
            summary: event.data.text,
            cost: event.data.cost,
            tokens: event.data.tokens,
          })
          return
        }
        fallbackCompaction(event.data.sessionID, id)
        transcript.append(draft, index, {
          id,
          type: "compaction",
          status: "completed",
          reason: event.data.reason,
          model: event.data.model,
          credentialID: event.data.credentialID,
          native: event.data.native,
          summary: event.data.text,
          cost: event.data.cost,
          tokens: event.data.tokens,
          time: { created: event.created },
        })
      })
    },
    "session.compaction.failed": (event) => {
      if (event.data.inputID) removePending(event.data.sessionID, event.data.inputID)
      message.update(event.data.sessionID, (draft, index) => {
        const position = draft.findLastIndex((item) => item.type === "compaction" && item.status === "running")
        const current = draft[position]
        const failed: Extract<SessionMessageInfo, { type: "compaction"; status: "failed" }> = {
          id: current?.id ?? event.data.inputID ?? SessionMessage.ID.fromEvent(event.id),
          type: "compaction",
          status: "failed",
          reason: event.data.reason,
          error: event.data.error,
          metadata: current?.type === "compaction" ? current.metadata : event.metadata,
          cost: event.data.cost,
          tokens: event.data.tokens,
          time: current?.type === "compaction" ? current.time : { created: event.created },
        }
        message.changed(event.data.sessionID, failed.id)
        if (current?.type === "compaction") {
          draft[position] = failed
          return
        }
        if (!event.data.inputID) fallbackCompaction(event.data.sessionID, failed.id)
        transcript.append(draft, index, failed)
      })
      if (event.data.inputID) observeCompaction(event.data.sessionID, event.data.inputID)
    },
  }
  return handlers
}
