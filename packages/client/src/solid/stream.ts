// Server events that build an assistant message while the model streams it: its step, then the text, reasoning and
// tool parts inside it. Each targets one assistant message and, within it, the latest part of a kind. A target that
// was never loaded or was evicted is missing, and its event is dropped.

import type {
  LocationRef,
  SessionMessageAssistant,
  SessionMessageAssistantReasoning,
  SessionMessageAssistantText,
  SessionMessageAssistantTool,
} from "../promise"
import type { EventHandlers } from "./events"
import * as transcript from "./transcript"
import { omitFileData, type Transcript, type TranscriptIndex } from "./transcript"

// The store edits that createData's message helper provides.
export interface StreamTranscript {
  update(sessionID: string, fn: (messages: Transcript, index: TranscriptIndex) => void): void
  editAssistant(sessionID: string, messageID: string, fn: (assistant: SessionMessageAssistant) => void): void
  editTool(sessionID: string, messageID: string, toolID: string, fn: (tool: SessionMessageAssistantTool) => void): void
  editText(sessionID: string, messageID: string, fn: (text: SessionMessageAssistantText) => void): void
  editReasoning(sessionID: string, messageID: string, fn: (reasoning: SessionMessageAssistantReasoning) => void): void
}

export interface StreamOptions {
  readonly message: StreamTranscript
  // Whether tool results keep the payload of their `data:` files.
  readonly omitFiles: () => boolean
  readonly refreshUsageLimits: (location: LocationRef) => void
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
export function createStream({ message, omitFiles, refreshUsageLimits }: StreamOptions) {
  // Text and reasoning parts whose start this client saw. A part already open when its message was
  // read comes back empty and missed its earlier deltas, so it waits for its ended event's full text.
  // A part that arrives with text already has its prefix, so later deltas still extend it.
  const streaming = new Set<string>()
  const streamKey = (kind: string, data: { assistantMessageID: string; ordinal: number }) =>
    `${data.assistantMessageID}:${kind}:${data.ordinal}`

  const handlers: EventHandlers<StreamEventType> = {
    "session.step.started": (event) => {
      message.update(event.data.sessionID, (draft, index) => {
        const position = index.get(event.data.assistantMessageID)
        const existing = position === undefined ? undefined : draft[position]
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
        if (currentAssistant) currentAssistant.time.completed = event.created
        // A failed stream can project retry state onto an assistant that already completed.
        const latestAssistant = transcript.latestAssistant(draft)
        if (latestAssistant) latestAssistant.retry = undefined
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
    "session.text.started": (event) => {
      message.editAssistant(event.data.sessionID, event.data.assistantMessageID, (assistant) => {
        streaming.add(streamKey("text", event.data))
        assistant.content.push({ type: "text", text: "" })
      })
    },
    "session.text.delta": (event) => {
      message.editText(event.data.sessionID, event.data.assistantMessageID, (text) => {
        if (!streaming.has(streamKey("text", event.data)) && text.text === "") return
        text.text += event.data.delta
      })
    },
    "session.text.ended": (event) => {
      streaming.delete(streamKey("text", event.data))
      message.editText(event.data.sessionID, event.data.assistantMessageID, (text) => {
        text.text = event.data.text
      })
    },
    "session.tool.input.started": (event) => {
      message.editAssistant(event.data.sessionID, event.data.assistantMessageID, (assistant) => {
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
      message.editTool(event.data.sessionID, event.data.assistantMessageID, event.data.id, (tool) => {
        if (tool.state.status === "streaming") tool.state.input += event.data.delta
      })
    },
    "session.tool.input.ended": (event) => {
      message.editTool(event.data.sessionID, event.data.assistantMessageID, event.data.id, (tool) => {
        if (tool.state.status === "streaming") tool.state.input = event.data.text
      })
    },
    "session.tool.called": (event) => {
      message.editTool(event.data.sessionID, event.data.assistantMessageID, event.data.id, (tool) => {
        tool.time.ran = event.created
        tool.executed = event.data.executed
        tool.native = event.data.native
        tool.state = { status: "running", input: event.data.input, metadata: {} }
      })
    },
    "session.tool.progress": (event) => {
      message.editTool(event.data.sessionID, event.data.assistantMessageID, event.data.id, (tool) => {
        if (tool.state.status === "running") tool.state.metadata = event.data.metadata
      })
    },
    "session.tool.success": (event) => {
      message.editTool(event.data.sessionID, event.data.assistantMessageID, event.data.id, (tool) => {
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
      })
    },
    "session.tool.failed": (event) => {
      message.editTool(event.data.sessionID, event.data.assistantMessageID, event.data.id, (tool) => {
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
      })
    },
    "session.reasoning.started": (event) => {
      message.editAssistant(event.data.sessionID, event.data.assistantMessageID, (assistant) => {
        streaming.add(streamKey("reasoning", event.data))
        assistant.content.push({
          type: "reasoning",
          text: "",
          native: event.data.native,
          time: { created: event.created },
        })
      })
    },
    "session.reasoning.delta": (event) => {
      message.editReasoning(event.data.sessionID, event.data.assistantMessageID, (reasoning) => {
        if (!streaming.has(streamKey("reasoning", event.data)) && reasoning.text === "") return
        reasoning.text += event.data.delta
      })
    },
    "session.reasoning.ended": (event) => {
      streaming.delete(streamKey("reasoning", event.data))
      message.editReasoning(event.data.sessionID, event.data.assistantMessageID, (reasoning) => {
        reasoning.text = event.data.text
        reasoning.time = { created: reasoning.time?.created ?? event.created, completed: event.created }
        if (event.data.native !== undefined) reasoning.native = event.data.native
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
    // Forgets the open parts of messages that a transcript read replaced.
    clear(messageIDs: ReadonlySet<string>) {
      for (const key of streaming) if (messageIDs.has(key.slice(0, key.indexOf(":")))) streaming.delete(key)
    },
  }
}
