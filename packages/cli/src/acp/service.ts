import type { OpenCodeClient } from "@opencode/client/effect"
import { Project } from "@opencode/schema/project"
import { AbsolutePath } from "@opencode/schema/schema"
import { Session } from "@opencode/schema/session"
import { FSUtil } from "@opencode/util/fs-util"
import { DateTime, Effect, Ref, Schema } from "effect"
import { withTimestampedFallback } from "@opencode/util/session-title-fallback"
import type {
  AuthenticateRequest,
  AuthenticateResponse,
  AuthMethod,
  CancelNotification,
  CloseSessionRequest,
  CloseSessionResponse,
  DeleteSessionRequest,
  DeleteSessionResponse,
  ForkSessionRequest,
  ForkSessionResponse,
  InitializeRequest,
  InitializeResponse,
  ListSessionsRequest,
  ListSessionsResponse,
  LoadSessionRequest,
  LoadSessionResponse,
  McpServer,
  NewSessionRequest,
  NewSessionResponse,
  PromptRequest,
  PromptResponse,
  ResumeSessionRequest,
  ResumeSessionResponse,
  SetSessionConfigOptionRequest,
  SetSessionConfigOptionResponse,
  SetSessionModeRequest,
  SetSessionModeResponse,
} from "@agentclientprotocol/sdk"
import { OPENCODE_VERSION } from "../version"
import { ACPCapabilities, type Capabilities } from "./capabilities"
import type { ACPCatalog } from "./catalog"
import { ACPChild } from "./child"
import { ACPClient } from "./client"
import { configOptions, modeState, resolveChange } from "./config-option"
import type { ACPConnection } from "./connection"
import { ACPDirectories } from "./directories"
import { ACPError } from "./error"
import { ACPReplay } from "./replay"
import type { ACPSessions, Attached, SupportedMcpServer } from "./sessions"
import type { ACPTurn } from "./turn"

const AuthMethodID = "opencode-login"

// The pinned ACP SDK does not yet type the standard title capability.
const titleCapability = { title: {} } as const

export interface Interface {
  readonly initialize: (input: InitializeRequest) => Effect.Effect<InitializeResponse>
  readonly authenticate: (input: AuthenticateRequest) => Effect.Effect<AuthenticateResponse, ACPError.Failure>
  readonly newSession: (input: NewSessionRequest) => Effect.Effect<NewSessionResponse, ACPError.Failure>
  readonly loadSession: (input: LoadSessionRequest) => Effect.Effect<LoadSessionResponse, ACPError.Failure>
  readonly listSessions: (input: ListSessionsRequest) => Effect.Effect<ListSessionsResponse, ACPError.Failure>
  readonly deleteSession: (input: DeleteSessionRequest) => Effect.Effect<DeleteSessionResponse, ACPError.Failure>
  readonly resumeSession: (input: ResumeSessionRequest) => Effect.Effect<ResumeSessionResponse, ACPError.Failure>
  readonly closeSession: (input: CloseSessionRequest) => Effect.Effect<CloseSessionResponse, ACPError.Failure>
  readonly forkSession: (input: ForkSessionRequest) => Effect.Effect<ForkSessionResponse, ACPError.Failure>
  readonly setSessionConfigOption: (
    input: SetSessionConfigOptionRequest,
  ) => Effect.Effect<SetSessionConfigOptionResponse, ACPError.Failure>
  readonly setSessionMode: (input: SetSessionModeRequest) => Effect.Effect<SetSessionModeResponse, ACPError.Failure>
  readonly setTitle: (input: SetTitleRequest) => Effect.Effect<SetTitleResponse, ACPError.Failure>
  readonly prompt: (input: PromptRequest, signal: AbortSignal) => Effect.Effect<PromptResponse, ACPError.Failure>
  readonly steer: (input: ACPTurn.SteeringRequest) => Effect.Effect<ACPTurn.SteeringResponse, ACPError.Failure>
  readonly cancel: (input: CancelNotification) => Effect.Effect<void>
}

// The pinned ACP SDK does not yet type session/set_title.
export interface SetTitleRequest {
  readonly sessionId: string
  readonly title: string
}

export interface SetTitleResponse {
  readonly title: string
}

export function make(input: {
  readonly client: OpenCodeClient
  readonly connection: ACPConnection.Interface
  readonly catalog: ACPCatalog.Interface
  readonly sessions: ACPSessions.Interface
  readonly capabilities: Ref.Ref<Capabilities>
  readonly turn: ACPTurn.Interface
}): Interface {
  const currentOptions = Effect.fnUntraced(function* (attached: Attached) {
    return configOptions(yield* input.catalog.get(attached.cwd), yield* Ref.get(attached.selection))
  })

  const currentState = Effect.fnUntraced(function* (attached: Attached) {
    const catalog = yield* input.catalog.get(attached.cwd)
    const selection = yield* Ref.get(attached.selection)
    return { configOptions: configOptions(catalog, selection), modes: modeState(catalog, selection) }
  })

  const withReload = <A>(attached: Attached, attempt: Effect.Effect<A, ACPError.Failure>) => {
    const retry = () => input.catalog.reload(attached.cwd).pipe(Effect.andThen(attempt))
    return attempt.pipe(
      Effect.catchTags({ ACPInvalidModelError: retry, ACPInvalidModeError: retry, ACPInvalidEffortError: retry }),
    )
  }

  const select = Effect.fnUntraced(function* (attached: Attached, configId: string, value: string) {
    const change = yield* resolveChange(
      yield* input.catalog.get(attached.cwd),
      yield* Ref.get(attached.selection),
      configId,
      value,
    )
    yield* input.sessions.select(attached, change)
  })

  const getSession = Effect.fnUntraced(function* (sessionId: string, cwd: string) {
    const sessionID = yield* ACPClient.decodeSessionID(sessionId)
    const session = yield* input.client.session.get({ sessionID }).pipe(Effect.catch(ACPClient.classify))
    if (FSUtil.resolve(cwd) === FSUtil.resolve(session.location.directory)) return session
    // A session moved into a worktree keeps the client's original cwd, which names the same project.
    const location = yield* input.client.location
      .get({ location: { directory: AbsolutePath.make(cwd) } })
      .pipe(Effect.catch(ACPClient.classify))
    if (location.project.id !== Project.ID.global && location.project.id === session.projectID) return session
    return yield* new ACPError.SessionDirectoryMismatchError({
      sessionId,
      cwd,
      directory: session.location.directory,
    })
  })

  // Clients often open a session and close it without prompting; closing removes those instead of keeping an empty session.
  const unprompted = new Set<string>()
  const discardUnprompted = Effect.fnUntraced(
    function* (sessionId: string) {
      if (!unprompted.delete(sessionId)) return
      const sessionID = yield* ACPClient.decodeSessionID(sessionId)
      // Another client of the same server may have used it.
      const messages = yield* input.client.message.list({ sessionID, limit: 1 })
      if (messages.data.length === 0) yield* input.client.session.remove({ sessionID })
    },
    Effect.catch((error) => Effect.logWarning("ACP could not remove an unused session", error)),
  )

  return {
    initialize: Effect.fnUntraced(function* (params) {
      yield* Ref.set(input.capabilities, ACPCapabilities.parse(params.clientCapabilities))
      const authMethod: AuthMethod = {
        description: "Run `opencode auth login` in the terminal",
        name: "Login with opencode",
        id: AuthMethodID,
        ...(params.clientCapabilities?.auth?.terminal ? { type: "terminal" as const, args: ["--login"] } : {}),
      }
      if (params.clientCapabilities?._meta?.["terminal-auth"] === true) {
        authMethod._meta = {
          "terminal-auth": { command: "opencode", args: ["auth", "login"], label: "OpenCode Login" },
        }
      }
      return {
        protocolVersion: 1,
        agentCapabilities: {
          loadSession: true,
          mcpCapabilities: { http: true, sse: false },
          promptCapabilities: { embeddedContext: true, image: true },
          sessionCapabilities: {
            additionalDirectories: {},
            close: {},
            delete: {},
            fork: {},
            list: {},
            resume: {},
            ...titleCapability,
          },
          _meta: { [ACPCapabilities.ChildSessionUpdates]: true },
        },
        authMethods: [authMethod],
        _meta: { steering: { supported: true } },
        agentInfo: { name: "OpenCode", version: OPENCODE_VERSION },
      }
    }),
    authenticate: Effect.fnUntraced(function* (params) {
      if (params.methodId !== AuthMethodID)
        return yield* new ACPError.UnknownAuthMethodError({ methodId: params.methodId })
      return {}
    }),
    newSession: Effect.fnUntraced(function* (params) {
      const directories = yield* ACPDirectories.parse(params.cwd, params.additionalDirectories)
      const mcpServers = yield* supportedMcpServers(params.mcpServers)
      // Load first so a catalog failure leaves no session.
      yield* input.catalog.get(params.cwd)
      const created = yield* input.client.session
        .create({ location: { directory: AbsolutePath.make(params.cwd) }, ...ACPDirectories.grant(directories) })
        .pipe(Effect.catch(ACPClient.classify))
      const attachment = yield* input.sessions.attach(created, params.cwd, mcpServers)
      unprompted.add(attachment.attached.id)
      return {
        sessionId: attachment.attached.id,
        configOptions: attachment.configOptions,
        modes: attachment.modes,
      }
    }),
    loadSession: Effect.fnUntraced(function* (params) {
      const directories = yield* ACPDirectories.parse(params.cwd, params.additionalDirectories)
      const mcpServers = yield* supportedMcpServers(params.mcpServers)
      const session = yield* getSession(params.sessionId, params.cwd)
      yield* ACPDirectories.activate(input.client, session, directories)
      const attachment = yield* input.sessions.attach(session, session.location.directory, mcpServers)
      return yield* ACPReplay.history(
        input.client,
        input.connection,
        attachment.attached,
        yield* Ref.get(input.capabilities),
      ).pipe(
        Effect.andThen(currentState(attachment.attached)),
        Effect.onError(() => input.sessions.release(attachment.attached)),
      )
    }),
    listSessions: Effect.fnUntraced(function* (params) {
      const page = yield* input.client.session
        .list({
          ...(params.cwd !== undefined && params.cwd !== null
            ? { directory: yield* ACPDirectories.parseCwd(params.cwd) }
            : {}),
          order: "desc",
          limit: 100,
          ...(params.cursor ? { cursor: Schema.decodeSync(Session.ListCursor)(params.cursor) } : {}),
        })
        .pipe(Effect.catch(ACPClient.classify))
      return {
        sessions: page.data.map((session) => {
          const additionalDirectories = ACPDirectories.list(session)
          return {
            sessionId: session.id,
            cwd: session.location.directory,
            ...(additionalDirectories.length > 0 ? { additionalDirectories } : {}),
            title: withTimestampedFallback({
              ...session,
              time: { created: DateTime.toEpochMillis(session.time.created) },
            }),
            updatedAt: DateTime.formatIso(session.time.updated),
            ...(session.parentID
              ? {
                  _meta: {
                    [ACPChild.MetaKey]: {
                      id: session.id,
                      parentID: session.parentID,
                      ...(session.title ? { title: session.title } : {}),
                    },
                  },
                }
              : {}),
          }
        }),
        ...(page.cursor.next ? { nextCursor: page.cursor.next } : {}),
      }
    }),
    deleteSession: Effect.fnUntraced(function* (params) {
      unprompted.delete(params.sessionId)
      yield* input.turn.cancel({ sessionId: params.sessionId })
      yield* ACPClient.decodeSessionID(params.sessionId).pipe(
        Effect.flatMap((sessionID) => input.client.session.remove({ sessionID })),
        Effect.catchTag(["ACPInvalidRequestError", "SessionNotFoundError"], () => Effect.void),
        Effect.catch(ACPClient.classify),
      )
      yield* input.sessions.detach(params.sessionId)
      return {}
    }),
    resumeSession: Effect.fnUntraced(function* (params) {
      const directories = yield* ACPDirectories.parse(params.cwd, params.additionalDirectories)
      const mcpServers = yield* supportedMcpServers(params.mcpServers)
      const session = yield* getSession(params.sessionId, params.cwd)
      yield* ACPDirectories.activate(input.client, session, directories)
      const attachment = yield* input.sessions.attach(session, session.location.directory, mcpServers)
      return { configOptions: attachment.configOptions, modes: attachment.modes }
    }),
    closeSession: Effect.fnUntraced(function* (params) {
      yield* input.turn.close(params.sessionId)
      yield* input.sessions.detach(params.sessionId)
      yield* discardUnprompted(params.sessionId)
      return {}
    }),
    forkSession: Effect.fnUntraced(function* (params) {
      const directories = yield* ACPDirectories.parse(params.cwd, params.additionalDirectories)
      const mcpServers = yield* supportedMcpServers(params.mcpServers)
      const session = yield* getSession(params.sessionId, params.cwd)
      const forked = yield* input.client.session.fork({ sessionID: session.id }).pipe(Effect.catch(ACPClient.classify))
      // Forks inherit the source's grants; replace them with this request's.
      yield* ACPDirectories.activate(input.client, forked, directories)
      const attachment = yield* input.sessions.attach(forked, forked.location.directory, mcpServers)
      return {
        sessionId: attachment.attached.id,
        configOptions: attachment.configOptions,
        modes: attachment.modes,
      }
    }),
    setSessionConfigOption: Effect.fnUntraced(function* (params) {
      const attached = yield* input.sessions.require(params.sessionId)
      const value = params.value
      if (typeof value !== "string") return yield* new ACPError.InvalidConfigOptionError({ configId: params.configId })
      yield* withReload(attached, select(attached, params.configId, value))
      return { configOptions: yield* currentOptions(attached) }
    }),
    setSessionMode: Effect.fnUntraced(function* (params) {
      const attached = yield* input.sessions.require(params.sessionId)
      yield* withReload(attached, select(attached, "mode", params.modeId))
      return {}
    }),
    setTitle: Effect.fnUntraced(function* (params) {
      const sessionID = yield* ACPClient.decodeSessionID(params.sessionId)
      const title = params.title.trim()
      if (title === "")
        return yield* new ACPError.InvalidRequestError({ message: "Title must not be empty", field: "title" })
      yield* input.client.session.update({ sessionID, title }).pipe(Effect.catch(ACPClient.classify))
      return { title }
    }),
    prompt: (params, signal) =>
      Effect.suspend(() => {
        unprompted.delete(params.sessionId)
        return input.turn.prompt(params, signal)
      }),
    steer: input.turn.steer,
    cancel: input.turn.cancel,
  }
}

const supportedMcpServers = Effect.fnUntraced(function* (servers: readonly McpServer[] = []) {
  const supported = servers.filter(
    (server): server is SupportedMcpServer => !("type" in server) || server.type === "http",
  )
  if (supported.length < servers.length)
    return yield* new ACPError.InvalidRequestError({
      message: "Only stdio and HTTP MCP servers are supported",
      field: "mcpServers",
    })
  return supported
})

export * as ACPService from "./service"
