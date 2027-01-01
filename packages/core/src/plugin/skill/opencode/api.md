# OpenCode HTTP API

Call any endpoint below from Code Mode with `fetch("opencode:///api/...")`. Each group's file lists its parameters, bodies and responses.

- Use the `sessionID` global for the calling session's ID in paths and request bodies.
- Requests use the session's directory unless the `location[directory]` query or `x-opencode-directory` header sets one.
- Failed requests return a non-2xx status with `{ _tag, message }`.
- `opencode:///` resolves to the current server and is already authenticated, so requests need no host, port, or `Authorization` header.
- `opencode:///` only exposes this curated subset of the API (use built-in tools for anything else), and string request bodies default to `Content-Type: application/json`.

## api/agent.md

- GET /api/agent: List agents
- GET /api/agent/{agentID}: Get agent

## api/automation.md

- GET /api/experimental/automation (experimental): List automations
- POST /api/experimental/automation (experimental): Create automation
- GET /api/experimental/automation/{automationID} (experimental): Get automation
- PATCH /api/experimental/automation/{automationID} (experimental): Update automation
- DELETE /api/experimental/automation/{automationID} (experimental): Delete automation
- POST /api/experimental/automation/{automationID}/pause (experimental): Pause automation
- POST /api/experimental/automation/{automationID}/resume (experimental): Resume automation
- POST /api/experimental/automation/{automationID}/run (experimental): Run automation now

## api/blob.md

- GET /api/experimental/blob (experimental): List blobs
- POST /api/experimental/blob (experimental): Create blob
- GET /api/experimental/blob/{blobID} (experimental): Get blob
- PATCH /api/experimental/blob/{blobID} (experimental): Update blob
- DELETE /api/experimental/blob/{blobID} (experimental): Delete blob
- GET /api/experimental/blob/{blobID}/content (experimental): Read blob content

## api/command.md

- GET /api/command: List commands

## api/form.md

- GET /api/form: List pending forms

## api/generate/decisions.md

- POST /api/experimental/generate/decisions (experimental): Generate decisions

## api/generate/image.md

- POST /api/experimental/generate/image (experimental): Generate images

## api/generate/speech.md

- POST /api/experimental/generate/speech (experimental): Generate speech

## api/generate/text.md

- POST /api/experimental/generate/text (experimental): Generate text

## api/generate/transcription.md

- POST /api/experimental/generate/transcription (experimental): Transcribe audio

## api/generate/video.md

- POST /api/experimental/generate/video (experimental): Create a video generation
- GET /api/experimental/generate/video/{id} (experimental): Read a video generation

## api/info.md

- GET /api/info: Get server info

## api/job.md

- GET /api/experimental/job (experimental): List background jobs
- POST /api/experimental/job/{id}/cancel (experimental): Cancel background job

## api/location.md

- GET /api/location: Get location
- POST /api/location/reload: Reload configuration

## api/mcp.md

- GET /api/mcp: List MCP servers
- POST /api/experimental/mcp/{server}/connect (experimental): Connect MCP server
- POST /api/experimental/mcp/{server}/disconnect (experimental): Disconnect MCP server
- GET /api/mcp/resource: List MCP resources

## api/model.md

- GET /api/model: List models
- GET /api/model/default: Get default model

## api/permission.md

- GET /api/permission/request: List pending permission requests

## api/plugin.md

- GET /api/plugin: List plugins
- POST /api/plugin/check: Check plugin updates

## api/project.md

- GET /api/project: List projects
- PATCH /api/project/{projectID}: Update project

## api/provider.md

- GET /api/provider: List providers
- GET /api/provider/{providerID}: Get provider

## api/reference.md

- GET /api/reference: List references

## api/secret.md

- GET /api/experimental/secret (experimental): List automation secrets
- PUT /api/experimental/secret (experimental): Set automation secret
- DELETE /api/experimental/secret (experimental): Remove automation secret

## api/session/index.md

- GET /api/session: List sessions
- POST /api/session: Create session
- GET /api/session/{sessionID}: Get session
- PATCH /api/session/{sessionID}: Update session
- DELETE /api/session/{sessionID}: Delete session

## api/session/active.md

- GET /api/session/active: List active sessions

## api/session/agent.md

- POST /api/session/{sessionID}/agent: Switch session agent

## api/session/command.md

- POST /api/session/{sessionID}/command: Run command

## api/session/compact.md

- POST /api/session/{sessionID}/compact: Compact session

## api/session/context.md

- GET /api/session/{sessionID}/context: Get session context

## api/session/diff.md

- GET /api/session/{sessionID}/diff: Diff session turns

## api/session/fork.md

- POST /api/session/{sessionID}/fork: Fork session

## api/session/form.md

- GET /api/session/{sessionID}/form: List session forms
- GET /api/session/{sessionID}/form/{formID}: Get session form
- POST /api/session/{sessionID}/form/{formID}/reply: Reply to form

## api/session/generate.md

- POST /api/session/{sessionID}/generate: Generate text from session context

## api/session/inbox.md

- GET /api/session/{sessionID}/inbox: List session inbox
- PATCH /api/session/{sessionID}/inbox/{inboxID}: Update inbox item
- DELETE /api/session/{sessionID}/inbox/{inboxID}: Cancel inbox input

## api/session/interrupt.md

- POST /api/session/{sessionID}/interrupt: Interrupt session execution

## api/session/message.md

- GET /api/session/{sessionID}/message/{messageID}: Get session message
- GET /api/session/{sessionID}/message: Get session messages

## api/session/model.md

- POST /api/session/{sessionID}/model: Switch session model

## api/session/permission.md

- GET /api/session/{sessionID}/permission: List session permission requests
- GET /api/session/{sessionID}/permission/{requestID}: Get permission request

## api/session/prompt.md

- POST /api/session/{sessionID}/prompt: Send message

## api/session/synthetic.md

- POST /api/session/{sessionID}/synthetic: Add synthetic message

## api/session/wait.md

- POST /api/experimental/session/{sessionID}/wait (experimental): Wait for session

## api/skill.md

- GET /api/skill: List skills

## api/usage.md

- GET /api/experimental/usage/limits (experimental): Get usage limits

## api/vcs.md

- POST /api/vcs/init: Initialize VCS repository
- GET /api/vcs: VCS info
- GET /api/vcs/base: VCS review base
- GET /api/vcs/status: VCS status
- GET /api/vcs/branch: VCS branches
- GET /api/vcs/diff: VCS diff

## api/worktree.md

- GET /api/worktree: List worktrees
- POST /api/worktree: Create worktree
- DELETE /api/worktree: Remove worktree
- POST /api/worktree/refresh: Refresh worktrees
