import { httpApi } from "./api-internal.js"
import { toolsUpdate } from "./tool-updates.js"
// An async call gets a `running` result where an ordinary call's result would be, and its final result in a later
// tool message. A route whose protocol and model both take that sends it as is. Every other route gets the history an
// ordinary call would have left, so switching models mid-session keeps the history valid.
import {
  AssistantMessage,
  SystemMessage,
  ToolDefinition,
  ToolMessage,
  type TextRequest,
  type Message,
  type ToolEntry,
  type ToolResultPart,
} from "./schema/messages.js"

/** Whether the request's route sends async tools: its protocol lowers them and its model takes them. */
export const asyncToolsEnabled = (request: TextRequest) =>
  httpApi(request.model)?.protocol.asyncTools === true && request.model.capabilities?.tools?.async === true

/** The request as its route sends it: unchanged where async tools are enabled, folded into ordinary calls elsewhere. */
export const applyAsyncTools = (request: TextRequest): TextRequest => {
  if (asyncToolsEnabled(request)) return request
  const messages = foldResults(request.messages)
  const declared = [...request.tools, ...request.messages.flatMap((message) => toolsUpdate(message)?.add ?? [])]
  if (messages === request.messages && !hasAsync(declared)) return request
  return {
    ...request,
    tools: ordinary(request.tools),
    messages: messages.map((message) =>
      message.role === "system" && message.tools !== undefined
        ? new SystemMessage({ ...message, tools: { ...message.tools, add: ordinary(message.tools.add) } })
        : message,
    ),
  }
}

// A running call's final result takes its first running result's place, and later results for it are dropped. A call
// still running keeps its running result as an ordinary one.
const foldResults = (messages: ReadonlyArray<Message>): ReadonlyArray<Message> => {
  const running = new Set<string>()
  const finals = new Map<string, ToolResultPart>()
  for (const message of messages) {
    if (message.role !== "tool") continue
    for (const part of message.content) {
      if (part.running) running.add(part.id)
      else if (running.has(part.id) && !finals.has(part.id)) finals.set(part.id, part)
    }
  }
  if (running.size === 0) return messages
  const placed = new Set<string>()
  // A tool message left empty may have separated two assistant messages, which join so roles still alternate.
  let dropped = false
  return messages.reduce<Message[]>((folded, message) => {
    const previous = folded.at(-1)
    if (message.role === "assistant" && dropped && previous?.role === "assistant")
      folded[folded.length - 1] = new AssistantMessage({
        ...previous,
        content: [...previous.content, ...message.content],
      })
    else if (message.role !== "tool") folded.push(message)
    dropped = false
    if (message.role !== "tool") return folded
    const content = message.content.flatMap((part) => {
      if (!running.has(part.id)) return [part]
      if (placed.has(part.id)) return []
      placed.add(part.id)
      const { running: _, ...result } = finals.get(part.id) ?? part
      return [result]
    })
    if (content.length === 0) dropped = true
    else folded.push(new ToolMessage({ ...message, content }))
    return folded
  }, [])
}

const hasAsync = (tools: ReadonlyArray<ToolEntry>): boolean =>
  tools.some((tool) => (tool.type === "namespace" ? hasAsync(tool.tools) : tool.async !== undefined))

const ordinary = (tools: ReadonlyArray<ToolEntry>): ReadonlyArray<ToolEntry> =>
  tools.map((tool) => {
    if (tool.type === "namespace") return { ...tool, tools: ordinary(tool.tools) }
    if (tool.async === undefined) return tool
    const { async: _, ...definition } = tool
    return new ToolDefinition(definition)
  })
