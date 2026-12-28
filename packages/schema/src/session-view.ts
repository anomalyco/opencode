export * as SessionView from "./session-view.js"

import { Schema, Struct } from "effect"
import { Agent } from "./agent.js"
import { Location } from "./location.js"
import { FinishReason } from "./llm.js"
import { Model } from "./model.js"
import { Money } from "./money.js"
import { AgentAttachment, FileSource, MediaRef, PromptMention } from "./prompt.js"
import { DateTimeUtcFromMillis, NonNegativeInt, optional, PositiveInt } from "./schema.js"
import { SessionError } from "./session-error.js"
import { SessionMessage } from "./session-message.js"
import { Shell } from "./shell.js"
import { Skill } from "./skill.js"
import { TokenUsage } from "./token-usage.js"

/**
 * Messages as a transcript shows them before anyone opens a row: text in full, everything else as what its row needs.
 * Bodies left out load one part at a time. A shortened field has a `...Cut` flag beside it.
 */

/** Marks a field beside it as shortened. Absent when it is whole. */
const Cut = Schema.Literal(true).pipe(optional)

const Text = Schema.String.pipe(optional)

/**
 * Changes with the stored content of the detail. Send it with the request for that detail, which 409s once it is stale.
 * What a `streaming` text or a running tool call holds so far isn't stored, so its detail grows under one revision until
 * it ends. Don't cache that detail by its revision.
 */
const Revision = Schema.String
/** Absent when the summary already holds everything the detail would. */
const OptionalRevision = Revision.pipe(optional)

/** A field that is never shortened was too long to send. Read the detail before showing, opening or running it. */
const Incomplete = Schema.Literal(true).pipe(optional)

/** The model is still writing it. A text holds what has been written so far. */
const Streaming = Schema.Literal(true).pipe(optional)

/** An image, video or other file. Without `ref` its bytes are inline in the part's detail, or it is `unavailable`. */
export interface Media extends Schema.Schema.Type<typeof Media> {}
export const Media = Schema.Struct({
  /** Position among the part's content or the message's files. */
  index: NonNegativeInt,
  mime: Schema.String,
  name: Text,
  ref: MediaRef.pipe(optional),
  bytes: NonNegativeInt.pipe(optional),
  /** Of an image. This server does not send `width`, `height` or `thumbhash` yet. */
  width: NonNegativeInt.pipe(optional),
  height: NonNegativeInt.pipe(optional),
  thumbhash: Text,
  /** Its stored bytes are gone, or it is an address the server doesn't serve. */
  unavailable: Schema.Literal(true).pipe(optional),
}).annotate({ identifier: "Session.View.Media" })

export interface File extends Schema.Schema.Type<typeof File> {}
export const File = Schema.Struct({
  path: Schema.String,
  status: Schema.Literals(["added", "deleted", "modified"]).pipe(optional),
  additions: NonNegativeInt.pipe(optional),
  deletions: NonNegativeInt.pipe(optional),
  /** The part's detail holds its patch. */
  patch: Schema.Literal(true).pipe(optional),
}).annotate({ identifier: "Session.View.File" })

export interface Question extends Schema.Schema.Type<typeof Question> {}
export const Question = Schema.Struct({
  question: Schema.String,
  header: Text,
  multiple: Schema.Boolean.pipe(optional),
  options: Schema.Array(Schema.Struct({ label: Schema.String, description: Text })),
}).annotate({ identifier: "Session.View.Question" })

/** Calls a script made in a row with the same tool, input and result state, told once. */
export interface ScriptCall extends Schema.Schema.Type<typeof ScriptCall> {}
export const ScriptCall = Schema.Struct({
  tool: Schema.String,
  status: Schema.String,
  count: PositiveInt,
  subtitle: Text,
  subtitleCut: Cut,
  path: Text,
  shellID: Text,
  sessionID: Text,
}).annotate({ identifier: "Session.View.ScriptCall" })

/** What a row shows beyond the fields every tool has. Clients show a type they don't know as `plain`. */
export const ToolDetail = Schema.Union([
  Schema.Struct({
    type: Schema.tag("shell"),
    /** Whole until the call has finished, so nobody approves a command they can't see. Then its first line. */
    command: Schema.String,
    commandCut: Cut,
    description: Text,
    workdir: Text,
    state: Text,
    exit: Schema.Finite.pipe(optional),
    timeout: Schema.Boolean.pipe(optional),
  }),
  Schema.Struct({
    type: Schema.tag("read"),
    offset: Schema.Finite.pipe(optional),
    limit: Schema.Finite.pipe(optional),
  }),
  Schema.Struct({ type: Schema.tag("write"), lines: NonNegativeInt }),
  Schema.Struct({ type: Schema.tag("edit") }),
  Schema.Struct({
    type: Schema.tag("search"),
    pattern: Schema.String,
    patternCut: Cut,
    include: Text,
    count: NonNegativeInt.pipe(optional),
    truncated: Schema.Boolean.pipe(optional),
  }),
  Schema.Struct({ type: Schema.tag("web"), url: Text, query: Text, queryCut: Cut, provider: Text }),
  Schema.Struct({ type: Schema.tag("skill"), id: Text, name: Text }),
  Schema.Struct({
    type: Schema.tag("subagent"),
    agent: Text,
    description: Text,
    model: Text,
    state: Text,
    background: Schema.Boolean.pipe(optional),
  }),
  Schema.Struct({
    type: Schema.tag("question"),
    questions: Schema.Array(Question),
    answers: Schema.Array(Schema.Array(Schema.String)).pipe(optional),
  }),
  Schema.Struct({
    type: Schema.tag("todo"),
    todos: Schema.Array(Schema.Struct({ content: Schema.String, status: Schema.String })),
  }),
  Schema.Struct({
    type: Schema.tag("script"),
    /** Every call made, also those not in `calls`. */
    total: NonNegativeInt,
    failed: NonNegativeInt,
    calls: Schema.Array(ScriptCall),
    callsCut: Cut,
    /** Whole until the call has finished, as a command is. Then its first line. */
    code: Schema.String,
    codeCut: Cut,
    threw: Schema.Literal(true).pipe(optional),
  }),
  Schema.Struct({
    type: Schema.tag("app"),
    app: Schema.Json,
    input: Schema.Json,
  }),
  Schema.Struct({
    type: Schema.tag("plain"),
    args: Schema.Array(Schema.Struct({ name: Schema.String, value: Schema.String, valueCut: Cut })),
    argsCut: Cut,
  }),
]).pipe(Schema.toTaggedUnion("type"), Schema.annotate({ identifier: "Session.View.ToolDetail" }))
export type ToolDetail = typeof ToolDetail.Type

export interface Tool extends Schema.Schema.Type<typeof Tool> {}
export const Tool = Schema.Struct({
  type: Schema.tag("tool"),
  id: Schema.String,
  name: Schema.String,
  status: Schema.Literals(["streaming", "running", "completed", "error"]),
  time: SessionMessage.AssistantTool.fields.time,
  /** Why it did not complete: it failed, was interrupted, or the user denied it or dismissed its question. */
  failure: Schema.Literals(["failed", "aborted", "denied", "dismissed"]).pipe(optional),
  error: Text,
  errorCut: Cut,
  /** Never shortened. */
  path: Text,
  subtitle: Text,
  subtitleCut: Cut,
  files: Schema.Array(File).pipe(optional),
  media: Schema.Array(Media).pipe(optional),
  shellID: Text,
  sessionID: Text,
  jobID: Text,
  /** Lines of text output in the detail. */
  outputLines: NonNegativeInt.pipe(optional),
  detail: ToolDetail,
  detailRevision: Revision,
  incomplete: Incomplete,
}).annotate({ identifier: "Session.View.Tool" })

export interface AssistantText extends Schema.Schema.Type<typeof AssistantText> {}
export const AssistantText = Schema.Struct({
  type: Schema.tag("text"),
  text: Schema.String,
  /** Too long for one message. The detail has the rest. */
  textCut: Cut,
  detailRevision: OptionalRevision,
  streaming: Streaming,
  /** The provider's label for the text, such as commentary before a final answer. */
  phase: Text,
}).annotate({ identifier: "Session.View.Text" })

export interface Reasoning extends Schema.Schema.Type<typeof Reasoning> {}
export const Reasoning = Schema.Struct({
  type: Schema.tag("reasoning"),
  title: Text,
  titleCut: Cut,
  /** UTF-8 length of the text in the detail. 0 when the provider hid it, or while it runs. */
  bytes: NonNegativeInt,
  time: SessionMessage.AssistantReasoning.fields.time,
  streaming: Streaming,
  detailRevision: Revision,
}).annotate({ identifier: "Session.View.Reasoning" })

export const Part = Schema.Union([AssistantText, Reasoning, Tool]).pipe(Schema.toTaggedUnion("type"))
export type Part = AssistantText | Reasoning | Tool

/** A message that isn't an assistant's has one detail, at ordinal 0: the whole message. */
const Base = {
  id: SessionMessage.ID,
  /** Its place in the session. Never changes. */
  seq: NonNegativeInt,
  time: Schema.Struct({ created: DateTimeUtcFromMillis }),
  /** Too large even with its texts cut. What is missing is only in the details. */
  incomplete: Incomplete,
}

export interface Attachment extends Schema.Schema.Type<typeof Attachment> {}
export const Attachment = Schema.Struct({
  ...Media.fields,
  source: FileSource,
  description: Text,
  mention: PromptMention.pipe(optional),
}).annotate({ identifier: "Session.View.Attachment" })

export interface User extends Schema.Schema.Type<typeof User> {}
export const User = Schema.Struct({
  ...Base,
  detailRevision: OptionalRevision,
  type: Schema.tag("user"),
  text: Schema.String,
  textCut: Cut,
  files: Schema.Array(Attachment).pipe(optional),
  agents: Schema.Array(AgentAttachment).pipe(optional),
  skills: Schema.Array(Schema.Struct({ id: Skill.ID, name: Skill.Name, mention: PromptMention.pipe(optional) })).pipe(
    optional,
  ),
  metadata: SessionMessage.User.fields.metadata,
}).annotate({ identifier: "Session.View.User" })

/** A message for the model that a transcript shows as one line. `bytes` is the length of the text in its detail. */
const Notice = {
  ...Base,
  detailRevision: Revision,
  description: Text,
  bytes: NonNegativeInt,
  /** Its short values only. */
  metadata: Schema.Record(Schema.String, Schema.Json).pipe(optional),
  metadataCut: Cut,
}
export interface Synthetic extends Schema.Schema.Type<typeof Synthetic> {}
export const Synthetic = Schema.Struct({ ...Notice, type: Schema.tag("synthetic") }).annotate({
  identifier: "Session.View.Synthetic",
})
export interface System extends Schema.Schema.Type<typeof System> {}
export const System = Schema.Struct({ ...Notice, type: Schema.tag("system") }).annotate({
  identifier: "Session.View.System",
})

export interface SkillMessage extends Schema.Schema.Type<typeof SkillMessage> {}
export const SkillMessage = Schema.Struct({
  ...Base,
  detailRevision: Revision,
  type: Schema.tag("skill"),
  skill: Skill.ID,
  name: Skill.Name,
  bytes: NonNegativeInt,
}).annotate({ identifier: "Session.View.Skill" })

export interface ShellMessage extends Schema.Schema.Type<typeof ShellMessage> {}
export const ShellMessage = Schema.Struct({
  ...Base,
  detailRevision: Revision,
  type: Schema.tag("shell"),
  shellID: Shell.ID,
  command: Schema.String,
  commandCut: Cut,
  status: Shell.Status,
  exit: Schema.Number.pipe(optional),
  outputLines: NonNegativeInt.pipe(optional),
  time: SessionMessage.Shell.fields.time,
}).annotate({ identifier: "Session.View.Shell" })

export interface Assistant extends Schema.Schema.Type<typeof Assistant> {}
export const Assistant = Schema.Struct({
  ...Base,
  type: Schema.tag("assistant"),
  agent: Agent.ID,
  model: Model.Ref,
  /** A part's position here is its `ordinal`. */
  content: Schema.Array(Part),
  finish: FinishReason.pipe(optional),
  cost: Money.USD.pipe(optional),
  tokens: TokenUsage.Info.pipe(optional),
  error: SessionError.Error.pipe(optional),
  retry: SessionMessage.AssistantRetry.pipe(optional),
  time: SessionMessage.Assistant.fields.time,
}).annotate({ identifier: "Session.View.Assistant" })

export interface Compaction extends Schema.Schema.Type<typeof Compaction> {}
export const Compaction = Schema.Struct({
  ...Base,
  detailRevision: Revision,
  type: Schema.tag("compaction"),
  status: Schema.Literals(["running", "completed", "failed"]),
  reason: Schema.Literals(["auto", "manual"]),
  /** Length of the summary in its detail. */
  bytes: NonNegativeInt,
  /** The provider compacted and kept the result in its own format. */
  provider: Schema.Literal(true).pipe(optional),
  model: Model.Ref.pipe(optional),
  cost: Money.USD.pipe(optional),
  tokens: TokenUsage.Info.pipe(optional),
  error: SessionError.Error.pipe(optional),
}).annotate({ identifier: "Session.View.Compaction" })

export interface Idle extends Schema.Schema.Type<typeof Idle> {}
export const Idle = Schema.Struct({
  ...Base,
  type: Schema.tag("idle"),
  outcome: SessionMessage.Idle.fields.outcome,
  error: SessionError.Error.pipe(optional),
}).annotate({ identifier: "Session.View.Idle" })

export interface AgentSelected extends Schema.Schema.Type<typeof AgentSelected> {}
export const AgentSelected = Schema.Struct({
  ...Base,
  type: Schema.tag("agent-switched"),
  agent: Agent.ID,
  previous: Agent.ID.pipe(optional),
}).annotate({ identifier: "Session.View.AgentSelected" })

export interface ModelSelected extends Schema.Schema.Type<typeof ModelSelected> {}
export const ModelSelected = Schema.Struct({
  ...Base,
  type: Schema.tag("model-switched"),
  model: Model.Ref,
  previous: Model.Ref.pipe(optional),
}).annotate({ identifier: "Session.View.ModelSelected" })

export interface LocationSwitched extends Schema.Schema.Type<typeof LocationSwitched> {}
export const LocationSwitched = Schema.Struct({
  ...Base,
  type: Schema.tag("location-switched"),
  location: Location.PublicRef,
  previous: Location.PublicRef.pipe(optional),
}).annotate({ identifier: "Session.View.LocationSwitched" })

export const Message = Schema.Union([
  User,
  Assistant,
  Synthetic,
  System,
  SkillMessage,
  ShellMessage,
  Compaction,
  Idle,
  AgentSelected,
  ModelSelected,
  LocationSwitched,
]).annotate({ identifier: "Session.View.Message" })
export type Encoded = typeof Message.Encoded
export type Message =
  | User
  | Assistant
  | Synthetic
  | System
  | SkillMessage
  | ShellMessage
  | Compaction
  | Idle
  | AgentSelected
  | ModelSelected
  | LocationSwitched

/** Everything behind a summary: one part of an assistant message, or a whole message of another kind. Without native provider data. */
export const Detail = Schema.Union([
  Schema.Struct(Struct.omit(SessionMessage.AssistantText.fields, ["native"])),
  Schema.Struct(Struct.omit(SessionMessage.AssistantReasoning.fields, ["native"])),
  Schema.Struct(Struct.omit(SessionMessage.AssistantTool.fields, ["native"])),
  SessionMessage.MediaUser,
  SessionMessage.Synthetic,
  SessionMessage.System,
  SessionMessage.Skill,
  SessionMessage.Shell,
  SessionMessage.CompactionRunning,
  Schema.Struct(Struct.omit(SessionMessage.CompactionCompleted.fields, ["native", "credentialID"])),
  SessionMessage.CompactionFailed,
])
export type Detail = typeof Detail.Type

export interface PartDetail extends Schema.Schema.Type<typeof PartDetail> {}
export const PartDetail = Schema.Struct({
  detailRevision: Schema.String.annotateKey({ description: "The one its summary has, when it has one." }),
  detail: Detail,
}).annotate({ identifier: "Session.View.PartDetail" })

export interface Page extends Schema.Schema.Type<typeof Page> {}
export const Page = Schema.Struct({
  messages: Schema.Array(Message).annotateKey({ description: "By seq, oldest first." }),
  before: NonNegativeInt.pipe(optional).annotateKey({
    description: "The seq to ask for the messages before. Absent when there are none.",
  }),
}).annotate({ identifier: "Session.View.Page" })
