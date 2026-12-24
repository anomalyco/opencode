export * as SessionErrors from "./error.js"

import { Schema } from "effect"
import { Agent } from "@opencode/schema/agent"
import { Skill } from "@opencode/schema/skill"
import { SessionMessage } from "./message.js"
import { SessionSchema } from "./schema.js"
import { SessionError } from "@opencode/schema/session-error"

export class NotFoundError extends Schema.TaggedError<NotFoundError>()("Session.NotFoundError", {
  sessionID: SessionSchema.ID,
}) {}

export class FolderNotFoundError extends Schema.TaggedError<FolderNotFoundError>()("Session.FolderNotFoundError", {
  directory: Schema.String,
}) {
  override get message() {
    return `Session folder ${this.directory} no longer exists. Move this session to an existing folder with session.move or recreate it, then retry.`
  }
}

export class InvalidListCursorError extends Schema.TaggedError<InvalidListCursorError>()(
  "Session.InvalidListCursorError",
  {},
) {
  override get message() {
    return "Invalid cursor"
  }
}

export class MessageNotFoundError extends Schema.TaggedError<MessageNotFoundError>()("Session.MessageNotFoundError", {
  sessionID: SessionSchema.ID,
  messageID: SessionMessage.ID,
}) {}

export class ForkEmptyError extends Schema.TaggedError<ForkEmptyError>()("Session.ForkEmptyError", {
  sessionID: SessionSchema.ID,
}) {
  override get message() {
    return `Cannot fork empty session: ${this.sessionID}`
  }
}

export class MessageDecodeError extends Schema.TaggedError<MessageDecodeError>()("Session.MessageDecodeError", {
  sessionID: SessionSchema.ID,
  messageID: SessionMessage.ID,
}) {
  override get message() {
    return `Failed to decode message ${this.messageID} in session ${this.sessionID}`
  }
}

export class AgentNotFoundError extends Schema.TaggedError<AgentNotFoundError>()("Session.AgentNotFoundError", {
  sessionID: SessionSchema.ID,
  agent: Agent.ID,
}) {
  override get message() {
    return `Agent not found: "${this.agent}"`
  }
}

export class StepFailedError extends Schema.TaggedError<StepFailedError>()("Session.StepFailedError", {
  error: SessionError.Error,
}) {
  override get message() {
    return this.error.message
  }
}

export class PromptConflictError extends Schema.TaggedError<PromptConflictError>()("Session.PromptConflictError", {
  sessionID: SessionSchema.ID,
  messageID: SessionMessage.ID,
}) {}

export class SyntheticConflictError extends Schema.TaggedError<SyntheticConflictError>()(
  "Session.SyntheticConflictError",
  {
    sessionID: SessionSchema.ID,
    inputID: SessionMessage.ID,
  },
) {}

export class AttachmentError extends Schema.TaggedError<AttachmentError>()("Session.AttachmentError", {
  uri: Schema.String,
  message: Schema.String,
}) {}

export class CompactionConflictError extends Schema.TaggedError<CompactionConflictError>()(
  "Session.CompactionConflictError",
  {
    sessionID: SessionSchema.ID,
    inputID: SessionMessage.ID,
  },
) {}

export class BusyError extends Schema.TaggedError<BusyError>()("Session.BusyError", {
  sessionID: SessionSchema.ID,
}) {}

export class RetryConflictError extends Schema.TaggedError<RetryConflictError>()("Session.RetryConflictError", {
  sessionID: SessionSchema.ID,
  reason: Schema.Literals(["not-failed", "reverted", "empty"]),
}) {
  override get message() {
    if (this.reason === "reverted") return `Cannot retry session with a staged revert: ${this.sessionID}`
    if (this.reason === "empty") return `Cannot retry session with no user messages: ${this.sessionID}`
    return `Session has no failed turn to retry: ${this.sessionID}`
  }
}

export class InboxConflictError extends Schema.TaggedError<InboxConflictError>()("Session.InboxConflictError", {
  sessionID: SessionSchema.ID,
  inboxID: SessionMessage.ID,
}) {}

/** A user shell command that could not start, for example because the session's workspace failed to wake. */
export class ShellStartError extends Schema.TaggedError<ShellStartError>()("Session.ShellStartError", {
  sessionID: SessionSchema.ID,
  message: Schema.String,
}) {}

export class SkillNotFoundError extends Schema.TaggedError<SkillNotFoundError>()("Session.SkillNotFoundError", {
  skill: Skill.ID,
}) {}

export class ClosedError extends Schema.TaggedError<ClosedError>()("Session.ClosedError", {
  sessionID: SessionSchema.ID,
}) {
  override get message() {
    return `Session is closed and read-only: ${this.sessionID}`
  }
}
