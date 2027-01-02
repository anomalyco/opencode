// Server events that build an assistant message while the model streams it: its step, then the text, reasoning and
// tool parts inside it. Each targets one assistant message and, within it, a part by ordinal or tool call ID. A
// target that was never loaded or was evicted is missing, and its event is dropped; a concurrent transcript read
// revalidates durable events that could not be applied.

import type { LocationRef, OpenCodeEvent, SessionMessageAssistant, SessionMessageAssistantTool } from "../promise"
import type { EventHandlers, EventOf } from "./events"
import * as transcript from "./transcript"
import { omitFileData, type Transcript, type TranscriptIndex } from "./transcript"

// How a live event changed a part while a transcript read was in flight, so the read can merge around it.
export type PartChange = "updated" | "ended" | "progress"

// The store edits that createData's message helper provides.
export interface StreamTranscript {
  update(sessionID: string, fn: (messages: Transcript, index: TranscriptIndex) => void): void
  editAssistant(sessionID: string, messageID: string, fn: (assistant: SessionMessageAssistant) => void): void
  editTool(
    event: Extract<OpenCodeEvent, { type: `session.tool.${string}` }>,
    fn: (tool: SessionMessageAssistantTool) => PartChange | void,
  ): void
  // Records that a row changed while a transcript read was in flight.
  changed(sessionID: string, id: string): void
  clearRetry(sessionID: string, messages: Transcript): void
  // Re-reads the transcript once when a durable event cannot be applied.
  missed(sessionID: string): void
}

export interface StreamOptions {
  readonly message: StreamTranscript
  // Whether tool results keep the payload of their `data:` files.
  readonly omitFiles: () => boolean
  readonly refreshUsageLimits: (location: LocationRef) => void
  // Records a part change against the transcript read in flight for the session, if any.
  readonly trackPart: (sessionID: string, key: string, change: PartChange) => void
  // Whether a transcript read is in flight for the session.
  readonly reading: (sessionID: string) => boolean
  // The loaded message IDs of a session, by position.
  readonly messageIDs: (sessionID: string) => ReadonlyMap<string, number> | undefined
}

export type StreamEventType =
  | "session.step.started"
  | "session.step.streamed"
  | "session.step.first-token"
  | "session.step.ended"
  | "session.step.failed"
  | "session.text.started"
  | "session.text.delta"
  | "session.text.ended"
  | "session.tool.input.started"
  | "session.tool.input.delta"
  | "session.tool.input.ended"
  | "session.tool.called"
  | "session.tool.progress"
  | "session.tool.success"
  | "session.tool.failed"
  | "session.reasoning.started"
  | "session.reasoning.delta"
  | "session.reasoning.ended"
  | "session.retry.scheduled"

type PartEventType =
  | "session.text.started"
  | "session.text.delta"
  | "session.text.ended"
  | "session.reasoning.started"
  | "session.reasoning.delta"
  | "session.reasoning.ended"

export function createStream({ message, omitFiles, refreshUsageLimits, trackPart, reading, messageIDs }: StreamOptions) {
  // Text and reasoning parts whose start this client saw. A part already open when its message was
  // read comes back empty and missed its earlier deltas, so it waits for its ended event's full text.
  // A part that arrives with text already has its prefix, so later deltas still extend it. A reload
  // can replace a stream this client was following with the server's empty read; such a part is
  // "reloaded" rather than "live" until its ended event lands.
  const streaming = new Map<string, "live" | "reloaded">()
  const streamKey = (kind: string, data: { assistantMessageID: string; ordinal: number }) =>
    `${data.assistantMessageID}:${kind}:${data.ordinal}`

  const part = (event: EventOf<PartEventType>) => {
    message.editAssistant(event.data.sessionID, event.data.assistantMessageID, (assistant) => {
      const kind = event.type.startsWith("session.text.") ? "text" : "reasoning"
      const parts =
        kind === "text"
          ? assistant.content.filter((part) => part.type === "text")
          : assistant.content.filter((part) => part.type === "reasoning")
      const key = streamKey(kind, event.data)
      if (event.type === "session.text.started" || event.type === "session.reasoning.started") {
        if (event.data.ordinal < parts.length) return
        if (event.data.ordinal > parts.length) return message.missed(event.data.sessionID)
        streaming.set(key, "live")
        trackPart(event.data.sessionID, key, "updated")
        assistant.content.push(
          event.type === "session.text.started"
            ? { type: "text", text: "" }
            : { type: "reasoning", text: "", native: event.data.native, time: { created: event.created } },
        )
        return
      }
      const current = parts[event.data.ordinal]
      if (current?.type === "reasoning" && current.time?.completed !== undefined) return
      if (event.type === "session.text.delta" || event.type === "session.reasoning.delta") {
        if (!current || assistant.time.completed !== undefined || event.data.ordinal !== parts.length - 1) return
        if (streaming.get(key) !== "live" && current.text === "") return
        current.text += event.data.delta
        trackPart(event.data.sessionID, key, "updated")
        return
      }
      const reloaded = streaming.get(key) === "reloaded"
      streaming.delete(key)
      if (!current) {
        // A reload can replace a stream we saw start with just its empty placeholder.
        const last = parts.at(-1)
        if (reloaded && !reading(event.data.sessionID) && last?.type === "text" && last.text === "")
          last.text = event.data.text
        return message.missed(event.data.sessionID)
      }
      current.text = event.data.text
      trackPart(event.data.sessionID, key, "ended")
      if (current.type === "text") return
      current.time = { created: current.time?.created ?? event.created, completed: event.created }
      if (event.data.native !== undefined) current.native = event.data.native
    })
  }

  const handlers: EventHandlers<StreamEventType> = {
    "session.step.started": (event) => {
      message.update(event.data.sessionID, (draft, index) => {
        const position = index.get(event.data.assistantMessageID)
        const existing = position === undefined ? undefined : draft[position]
        if (
          existing?.type === "assistant" &&
          (existing.time.completed !== undefined || event.data.started <= existing.time.created)
        )
          return
        message.changed(event.data.sessionID, event.data.assistantMessageID)
        if (existing?.type === "assistant") {
          existing.agent = event.data.agent
          existing.model = event.data.model
          existing.credentialID = event.data.credentialID
          existing.retry = undefined
          existing.error = undefined
          existing.finish = undefined
          existing.rawFinish = undefined
          existing.native = undefined
          existing.time.created = event.data.started
          existing.time.firstToken = undefined
          existing.time.streamed = undefined
          existing.time.completed = undefined
          if (event.data.snapshot) existing.snapshot = { ...existing.snapshot, start: event.data.snapshot }
          return
        }
        const currentAssistant = transcript.activeAssistant(draft)
        if (currentAssistant) {
          message.changed(event.data.sessionID, currentAssistant.id)
          currentAssistant.time.completed = event.created
        }
        // A failed stream can project retry state onto an assistant that already completed.
        message.clearRetry(event.data.sessionID, draft)
        transcript.append(draft, index, {
          id: event.data.assistantMessageID,
          type: "assistant",
          agent: event.data.agent,
          model: event.data.model,
          credentialID: event.data.credentialID,
          metadata: event.metadata,
          content: [],
          snapshot: event.data.snapshot ? { start: event.data.snapshot } : undefined,
          time: { created: event.data.started },
        })
      })
    },
    "session.step.streamed": (event) => {
      message.editAssistant(event.data.sessionID, event.data.assistantMessageID, (assistant) => {
        assistant.time.streamed = event.created
      })
    },
    "session.step.first-token": (event) => {
      message.editAssistant(event.data.sessionID, event.data.assistantMessageID, (assistant) => {
        assistant.time.firstToken = event.created
      })
    },
    "session.step.ended": (event) => {
      message.editAssistant(event.data.sessionID, event.data.assistantMessageID, (assistant) => {
        assistant.time.completed = event.created
        assistant.finish = event.data.finish
        assistant.rawFinish = event.data.rawFinish
        assistant.native = event.data.native
        assistant.cost = event.data.cost
        assistant.tokens = event.data.tokens
        if (event.data.snapshot) assistant.snapshot = { ...assistant.snapshot, end: event.data.snapshot }
      })
    },
    "session.step.failed": (event) => {
      // A budget refusal means the cached usage limits are out of date, which is what the refusal sends people to.
      if (
        event.location &&
        (event.data.error.type === "provider.budget-limit" || event.data.error.type === "provider.model-budget-limit")
      )
        refreshUsageLimits(event.location)
      message.editAssistant(event.data.sessionID, event.data.assistantMessageID, (assistant) => {
        assistant.time.completed = event.created
        assistant.finish = event.data.finish ?? "error"
        assistant.rawFinish = event.data.rawFinish
        assistant.native = event.data.native
        assistant.error = event.data.error
        assistant.retry = undefined
        if (event.data.cost !== undefined && event.data.tokens !== undefined) {
          assistant.cost = event.data.cost
          assistant.tokens = event.data.tokens
        }
      })
    },
    "session.text.started": part,
    "session.text.delta": part,
    "session.text.ended": part,
    "session.reasoning.started": part,
    "session.reasoning.delta": part,
    "session.reasoning.ended": part,
    "session.tool.input.started": (event) => {
      message.editAssistant(event.data.sessionID, event.data.assistantMessageID, (assistant) => {
        if (assistant.content.some((part) => part.type === "tool" && part.id === event.data.id)) return
        trackPart(event.data.sessionID, `${assistant.id}:tool:${event.data.id}`, "updated")
        assistant.content.push({
          type: "tool",
          id: event.data.id,
          name: event.data.name,
          time: { created: event.created },
          state: { status: "streaming", input: "" },
        })
      })
    },
    "session.tool.input.delta": (event) => {
      message.editTool(event, (tool) => {
        if (tool.state.status !== "streaming") return
        tool.state.input += event.data.delta
        return "updated"
      })
    },
    "session.tool.input.ended": (event) => {
      message.editTool(event, (tool) => {
        if (tool.state.status !== "streaming") return
        tool.state.input = event.data.text
        return "ended"
      })
    },
    "session.tool.called": (event) => {
      message.editTool(event, (tool) => {
        if (tool.state.status !== "streaming") return
        tool.time.ran = event.created
        tool.executed = event.data.executed
        tool.native = event.data.native
        tool.state = { status: "running", input: event.data.input, metadata: {} }
        return "updated"
      })
    },
    "session.tool.progress": (event) => {
      message.editTool(event, (tool) => {
        if (tool.state.status !== "running") return
        tool.state.metadata = event.data.metadata
        return "progress"
      })
    },
    "session.tool.success": (event) => {
      message.editTool(event, (tool) => {
        if (tool.state.status === "streaming") return message.missed(event.data.sessionID)
        if (tool.state.status !== "running") return
        tool.state = {
          status: "completed",
          input: tool.state.input,
          metadata: event.data.metadata,
          content: omitFiles() ? omitFileData(event.data.content) : [...event.data.content],
        }
        tool.executed = event.data.executed || tool.executed === true
        if (event.data.native) tool.native = { ...tool.native, ...event.data.native }
        tool.time.completed = event.created
        return "ended"
      })
    },
    "session.tool.failed": (event) => {
      message.editTool(event, (tool) => {
        if (tool.state.status !== "streaming" && tool.state.status !== "running") return
        tool.state = {
          status: "error",
          error: event.data.error,
          input: typeof tool.state.input === "string" ? {} : tool.state.input,
          metadata: event.data.metadata,
          content: omitFiles() && event.data.content ? omitFileData(event.data.content) : event.data.content,
        }
        tool.executed = event.data.executed || tool.executed === true
        if (event.data.native) tool.native = { ...tool.native, ...event.data.native }
        tool.time.completed = event.created
        return "ended"
      })
    },
    "session.retry.scheduled": (event) => {
      message.editAssistant(event.data.sessionID, event.data.assistantMessageID, (assistant) => {
        assistant.retry = { attempt: event.data.attempt, at: event.data.at, error: event.data.error }
      })
    },
  }

  return {
    handlers,
    // Forgets the open parts of a session's loaded messages, or marks the ones a transcript read
    // replaced as reloaded when `keep` says the read did not carry their live updates.
    clear(sessionID: string, keep?: (id: string, key: string) => boolean | undefined) {
      const ids = messageIDs(sessionID)
      if (!ids) return
      for (const key of streaming.keys()) {
        const id = key.slice(0, key.indexOf(":"))
        if (!ids.has(id)) continue
        const state = keep?.(id, key)
        if (state === undefined) streaming.delete(key)
        if (state === false) streaming.set(key, "reloaded")
      }
    },
  }
}
