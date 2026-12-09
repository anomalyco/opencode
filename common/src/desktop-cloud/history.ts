/** Shared history and attachment contract for the Postgres-backed Cloud service. */
export type CloudHistoryPage<T> = { items: T[]; nextCursor: string | null }
/**
 * A page of a chat search. `items` is this page of history (newest first) narrowed to the chats
 * that match. `titleMatches`, on the first page only, is the account's chats whose title holds
 * every word of the search, from all of history: a title is found however old its chat is,
 * while what was said is read a page at a time. Absent from older servers.
 */
export type CloudHistoryChatSearchPage = CloudHistoryPage<CloudHistoryChat> & {
  titleMatches?: CloudHistoryChat[]
}
export type CloudHistoryProject = {
  /** Multiplayer: set when another account shared this project, or a chat in it, with the caller. */
  sharedBy?: CloudHistorySharer | null
  /** A durable local target; absence means a hosted project. Never inferred from presence. */
  deviceExecution?: import('./device-execution').DeviceExecutionTarget | null
  id: string
  name: string
  createdAt: string
  github?: import('./github').GitHubRepository | null
  /** The starter selected at project creation; absent from older servers. */
  template?: import('../templates/selected').SelectedTemplate | null
  /**
   * Created with files: its folder source carries an upload (a chosen folder, a template, a legacy
   * copy). False for an empty or GitHub project; absent from older servers.
   */
  seeded?: boolean
  /**
   * The user started it empty in Freebuff ("From scratch"), the only kind of project whose new chat
   * offers templates. False for a chosen folder, a GitHub repository, a template, a copy, and every
   * project created before this was recorded; absent from older servers.
   */
  startedFromScratch?: boolean
  /**
   * When the user archived it, or null. Archiving archives its chats too; an archived project is
   * left out of `listProjects` (Settings > Archived lists it) until it is restored or someone
   * prompts in it again. Absent from older servers, which send only `removedAt`.
   */
  archivedAt?: string | null
  /** @deprecated The same as `archivedAt`, under the name older clients read. */
  removedAt?: string | null
  /** Its chats, archived or not. Only `listProjects({ archived: true })` counts them. */
  chatCount?: number
  /**
   * Which workspace the project belongs to (workspace-mode.ts). Set at creation; absent or null
   * from older servers and for every project created before modes existed, both meaning Code.
   */
  mode?: import('./workspace-mode').ProjectWorkspaceMode | null
}
export type CloudHistoryRun = {
  id: string
  chatId: string
  status: string
  model: string | null
  /** Claude Code, Codex or (on the user's computer only) Antigravity ran this turn (`./agents`);
   *  absent for the Freebuff agent and older servers. */
  agent?: import('./agents').NativeCliAgent | null
  agentMode: 'plan' | 'build'
  effort: string | null
  /** Codex inference speed tier (`fast` | `ultrafast`), null for Standard; absent from older servers. */
  serviceTier?: import('./agents').CodexServiceTier | null
  promptPreview: string
  createdAt: string
  finishedAt: string | null
  error: string | null
  /** Since when this turn has been waiting for the computer it runs on to wake or reconnect;
   * null when it is not. Absent from older servers. */
  waitingForDeviceSince?: string | null
  /** A queued turn's sibling chat running in the same folder, which it usually waits for;
   * null when there is none. `title` is null for an untitled chat. Absent from older servers. */
  waitingForChat?: { id: string; title: string | null } | null
  /** Queued by the chat's Desktop when its Claude Code process answered on its own after a
   *  background task finished (web device-execution/background-wake.ts): no message opens it.
   *  Absent from older servers. */
  backgroundWake?: boolean
}
/** A chat's `title` while it has neither a title nor a first run to name it (history-store.ts). */
export const UNTITLED_CLOUD_CHAT_TITLE = 'Cloud chat'
/** The same for a chat that runs on a computer (`deviceExecution`): created before its first send. */
const UNTITLED_DEVICE_CHAT_TITLE = 'New chat'
/** A listed chat named only by one of those placeholders: no title and no run yet. */
export function isUntitledCloudChat(chat: Pick<CloudHistoryChat, 'title' | 'latestRun'>) {
  return !chat.latestRun &&
    (chat.title === UNTITLED_CLOUD_CHAT_TITLE || chat.title === UNTITLED_DEVICE_CHAT_TITLE)
}
export type CloudHistoryChat = {
  /** Multiplayer: set when another account shared this chat with the caller; null or absent for their own. */
  sharedBy?: CloudHistorySharer | null
  deviceExecution?: import('./device-execution').DeviceExecutionTarget | null
  mission?: import('./mission').CloudMission | null
  /** The chat this one was forked from (the sidebar nests it there), or null. Absent from older servers. */
  forkedFrom?: string | null
  /**
   * A side chat (`openSideChat`): the chat it was opened beside, or null for an ordinary chat.
   * Side chats are left out of `listChats`. Absent from older servers.
   */
  sideOf?: string | null
  /**
   * The account's one Buffy thread (buffy.ts): Buffy mode's only chat. Left out of `listChats`,
   * search, pins and archive lists, since Code and Chat mode never show it. Absent from older servers.
   */
  buffy?: boolean
  id: string
  projectId: string | null
  title: string
  /**
   * On a search's results only: the words around the match, on one line, for a chat found by
   * what was said in it. Absent for a chat found by its title, and from older servers.
   */
  snippet?: string
  archivedAt: string | null
  /** Continue locally (COD-878): when the chat moved to a computer, or null. Absent from older servers. */
  handedBackAt?: string | null
  /** Cloud cannot bring this archived chat's files back, but Desktop can land their export. */
  localRestoreRequired?: boolean
  /**
   * Cloud stopped this chat at a resource limit and refuses its every Cloud turn (`createRun`),
   * so a client must not buy a session for one. Absent from older servers.
   */
  resourceLimited?: boolean
  /**
   * The project's latest checkpoint failed for being over the 4 GiB limit, so Cloud can neither
   * archive it nor back up its newest changes; null once one succeeds. Every chat in the project
   * carries it. Absent from older servers.
   */
  checkpointTooLarge?: import('./checkpoint-limit').CheckpointTooLarge | null
  metadataRevision: number
  phase: string
  updatedAt: string
  lastActiveAt: string
  latestRun: CloudHistoryRun | null
  /** The sidebar "finished" dot, shared by every device. Absent from older servers. */
  attention?: CloudHistoryAttention
  /**
   * The chat's session claim, the attachment's `instanceId`: a Desktop purchase this chat
   * holds names it as `holderInstanceId`. Empty when it has none. Absent from older servers.
   */
  instanceId?: string
  /**
   * A staged undo (web chat-revert.ts): runs from `runId` on are hidden and the files they changed
   * were put back. Redo cancels it; the next prompt makes it permanent (`rollbackChat`). Absent from
   * older servers.
   */
  revert?: CloudChatRevert | null
}
export type CloudChatRevert = {
  runId: string
  /** The files the undo put back. */
  files: string[]
  /** Reverted runs whose file changes could not be put back (no snapshot). */
  unrestored: number
}
/**
 * Each settled run raises `revision`; opening the chat on any device acknowledges through it.
 * Both only increase, so a stale read or a retried acknowledgement never undoes a newer one.
 */
export type CloudHistoryAttention = {
  revision: number
  acknowledgedRevision: number
  reason: 'finished' | 'failed' | 'stopped' | null
  at: string | null
}
export type CloudHistoryAttentionAck = { throughRevision: number }
/** Attaching observes the existing session; it never admits or purchases one. */
export type CloudHistoryAttachment = {
  chat: CloudHistoryChat
  instanceId: string
  session: {
    model: string
    admittedAt: string
    expiresAt: string | null
  } | null
  /**
   * This claim bought an hour that is now over by the clock, so its next admission is refused
   * (`purchase_claim_released`: claims are single-use). The composer starts a new claim before
   * sending instead of learning it from that refusal. Absent: not ended, or an older server.
   */
  claimEnded?: true
}
export type CloudHistoryChatUpdate = {
  expectedRevision: number
  title?: string
  archived?: boolean
}
/**
 * Fork a chat: a new chat with its transcript and attachments, holding no Freebuff session
 * of its own until it is sent to. `chatId` is the new chat's
 * id, minted by the client and reused on a retry so the fork is created once.
 */
export type CloudHistoryChatFork = {
  chatId: string
  /** A finished Freebuff response to include as the last turn in a hosted fork. */
  runId?: string
  /** As a side chat's (`CloudHistorySideChat.cutAtTurn`): a running chat of one of these harnesses
   *  forks from its last finished turn now. Absent or without the chat's harness: it waits. */
  cutAtTurn?: SideChatCutHarness[]
  /**
   * The folder the fork runs in, with the files Desktop copied there.
   * - Multiplayer: the fork of a chat shared with the caller lands in the caller's own account, in
   *   this project of theirs, on this computer binding of theirs (history-store.ts `forkSharedChat`).
   *   Required for a shared chat.
   * - One's own chat in its own worktree: the fork's own worktree, without `projectId`
   *   (history-store.ts `forkChatToFolder`). The chat must not be running.
   */
  into?: { projectId?: string; deviceExecution: import('./device-execution').DeviceExecutionTarget }
}
/** Multiplayer: the owner of a chat or project another account shared with the caller. */
/**
 * Who shared a chat or project with the caller. `role` is the caller's on a shared chat: a
 * `viewer` reads and follows it, an `editor` also sends, steers and cancels. Absent from older
 * servers, which gave every teammate an editor's access.
 */
export type CloudHistorySharer = {
  email: string
  name: string | null
  role?: 'viewer' | 'editor'
  /**
   * On a chat's attachment for its editor: which of the owner's own logins a send may run on
   * (a teammate's send runs on the owner's account, as Claude Code, Codex or Antigravity). Whether each
   * is connected, never anything of the login itself.
   */
  agents?: { claudeCode: boolean; codex: boolean; antigravity?: boolean }
}
/**
 * Open a side chat beside a chat: read-only and hidden from chat lists. Copies settled turns when
 * available, or opens blank when no finished context can be copied yet. Closing it or deleting its
 * parent discards it. `chatId` is minted by the client and reused on a retry.
 */
/** A harness whose running turn's session a side chat can be cut back from (history-store.ts `sideChatCut`). */
export type SideChatCutHarness = 'claude-code' | 'codex'
/** Where a side chat's turns run: `'hosted'` for a Cloud Freebuff side chat, `'device'` for a local CLI. */
export type SideChatMode = 'device' | 'hosted'
export type CloudHistorySideChat = {
  chatId: string
  /** A finished Freebuff response to include as the last source turn in a hosted side chat. */
  runId?: string
  /** The harnesses this Desktop can cut a running turn's session for at a finished turn (Claude Code:
   *  `claudeRollback`; Codex: `codexForkBeforeTurn`), so a side chat of a chat running one copies
   *  the finished turns instead of starting blank. */
  cutAtTurn?: SideChatCutHarness[]
  /** Override whether the side chat runs hosted or on the parent's computer (e.g. `'hosted'` from
   *  a browser or another computer, or `'device'` on an empty local chat using Claude Code/Codex). */
  mode?: SideChatMode
}
/** Open a blank hosted side chat beside a new chat that has not been created on the server yet. */
export type CloudHistoryBlankSideChat = {
  chatId: string
}
/** `GET chats/:id/side`: why opening a side chat would be refused right now, or null when it opens. */
export type CloudHistorySideChatAvailability = { unavailable: string | null }
/** The ids of the turns a side chat copied from its parent start with this; its own turns' never
 *  do (they are client-minted UUIDs). Its panel shows only its own. */
export const SIDE_CHAT_COPIED_RUN_PREFIX = 'side-'
export const FORK_COPIED_RUN_PREFIX = 'fork-'
export const isSideChatCopiedRun = (runId: string) => runId.startsWith(SIDE_CHAT_COPIED_RUN_PREFIX)
/** Whether a run was copied from another chat during a fork or side-chat open (never executed on its own). */
export const isCopiedChatRun = (runId: string) =>
  isSideChatCopiedRun(runId) || runId.startsWith(FORK_COPIED_RUN_PREFIX)
/**
 * Roll a Freebuff chat back to before one of its messages: that run and every later one leave the
 * conversation, and the agent forgets them. Files those turns changed are not restored.
 */
export type CloudHistoryChatRollback = { runId: string }
export type CloudHistoryChatRolledBack = {
  chat: CloudHistoryChat
  /** `cut`: the agent's memory now ends before the message; `note`: it was told to disregard them. */
  mode: 'cut' | 'note' | 'unchanged'
}
/**
 * Last write wins: a project name has no revision to compare. `archived: true` archives the project
 * and every chat in it; `archived: false` restores it with the chats it archived, while chats
 * archived on their own stay archived. Nothing is deleted: files and chats are kept. `removed` is
 * the name older clients send for `archived`.
 */
export type CloudHistoryProjectUpdate = {
  name?: string
  archived?: boolean
  /** @deprecated Older clients' name for `archived`. */
  removed?: boolean
}
/** Archived listings: Settings > Archived. */
export type CloudHistoryArchivedFilter = { archived?: boolean }
/**
 * A project deleted for good from Settings > Archived. It is never listed, restored or reused
 * again, and counts as archived forever: a folder Desktop still lists for it stays out of the
 * sidebar, as an archived project's folder does.
 */
export type CloudDeletedProject = { id: string; deletedAt: string }
/**
 * A server-internal run event marking that the run's SDK traces are stored in
 * R2 rather than as `trace` events. Never returned by the history API or the
 * live poll.
 */
export const TRACES_IN_R2_KIND = 'traces_r2'
export type CloudHistoryEvent = {
  /** Decimal string: Postgres bigint IDs can exceed JavaScript's safe integer. */
  id: string
  runId: string
  kind: string
  payload: unknown
  createdAt: string
}
export type CloudHistoryEvents = CloudHistoryPage<CloudHistoryEvent> & {
  /** Resume after the last returned event, even when nextCursor is null. */
  endCursor: string | null
}
export type CloudHistoryOptions = {
  cursor?: string | null
  limit?: number
  signal?: AbortSignal
}

export class CloudHistoryError extends Error {
  constructor(
    readonly status: number,
    message: string,
  ) {
    super(message)
    this.name = 'CloudHistoryError'
  }
}

/**
 * Sent by every bearer client that can open a chat running on a computer
 * (`deviceExecution`). Desktop 0.0.192 and older sent no such header and can
 * only open hosted chats, so the chat list omits device chats for a direct
 * bearer request without it (`web/src/server/desktop-cloud/history-api.ts`).
 */
export const CLOUD_HISTORY_DEVICE_CHATS_HEADER = 'x-freebuff-device-chats'

const bearer = (token: string) => ({
  Authorization: `Bearer ${token}`,
  [CLOUD_HISTORY_DEVICE_CHATS_HEADER]: '1',
})

/** Cookie auth on the same origin, or the existing Desktop session bearer. */
export function createCloudHistoryClient(
  options: {
    baseUrl?: string
    getToken?: () => string | null | Promise<string | null>
    fetch?: (url: string, init?: RequestInit) => Promise<Response>
  } = {},
) {
  const base = (options.baseUrl ?? '/api/v1/cloud/history').replace(/\/$/, '')
  async function get<T>(
    path: string,
    page: CloudHistoryOptions = {},
    projectId?: string,
    update?:
      | CloudHistoryChatUpdate
      | CloudHistoryProjectUpdate
      | CloudHistoryChatFork
      | CloudHistorySideChat
      | CloudHistoryBlankSideChat
      | CloudHistoryChatRollback
      | CloudHistoryAttentionAck,
    search?: string,
    method: 'GET' | 'PATCH' | 'POST' = update ? 'PATCH' : 'GET',
    archived?: boolean,
  ): Promise<T> {
    const query = new URLSearchParams()
    if (search) query.set('search', search)
    if (archived) query.set('archived', 'true')
    if (page.cursor != null) query.set('cursor', page.cursor)
    if (page.limit !== undefined) query.set('limit', String(page.limit))
    if (projectId !== undefined) query.set('projectId', projectId)
    // Not `query.size` (Chrome 113, Safari 17): older browsers read it as undefined and sent
    // no cursor, so a turn past its first page of events never finished loading.
    const queryString = query.toString()
    const token = await options.getToken?.()
    const res = await (options.fetch ?? fetch)(
      `${base}/${path}${queryString ? `?${queryString}` : ''}`,
      {
        credentials: 'same-origin',
        cache: 'no-store',
        signal: page.signal,
        method,
        body: update ? JSON.stringify(update) : undefined,
        headers: update
          ? {
              'Content-Type': 'application/json',
              ...(token ? bearer(token) : {}),
            }
          : token
            ? bearer(token)
            : undefined,
      },
    )
    if (!res.ok) {
      const body = await res.json().catch(() => null)
      throw new CloudHistoryError(
        res.status,
        body?.error ?? 'Cloud history unavailable',
      )
    }
    return res.json() as Promise<T>
  }
  const id = encodeURIComponent
  return {
    listProjects: (page: CloudHistoryOptions & CloudHistoryArchivedFilter = {}) =>
      get<CloudHistoryPage<CloudHistoryProject>>('projects', page, undefined, undefined, undefined, 'GET', page.archived),
    getProject: (projectId: string, signal?: AbortSignal) =>
      get<CloudHistoryProject>(`projects/${id(projectId)}`, { signal }),
    /** The account's most recently deleted projects (at most 1000); older servers answer 404. */
    listDeletedProjects: (signal?: AbortSignal) =>
      get<{ projects: CloudDeletedProject[] }>('deleted-projects', { signal }),
    updateProject: (
      projectId: string,
      update: CloudHistoryProjectUpdate,
      signal?: AbortSignal,
    ) =>
      get<CloudHistoryProject>(
        `projects/${id(projectId)}`,
        { signal },
        undefined,
        update,
      ),
    /** `archived`: the chats Settings > Archived lists, archived alone or with their project. */
    listChats: (page: CloudHistoryOptions & CloudHistoryArchivedFilter & { projectId?: string; search?: string } = {}) =>
      get<CloudHistoryChatSearchPage>('chats', page, page.projectId, undefined, page.search, 'GET', page.archived),
    getChat: (chatId: string, signal?: AbortSignal) =>
      get<CloudHistoryChat>(`chats/${id(chatId)}`, { signal }),
    forkChat: (chatId: string, fork: CloudHistoryChatFork, signal?: AbortSignal) =>
      get<CloudHistoryChat>(`chats/${id(chatId)}/fork`, { signal }, undefined, fork, undefined, 'POST'),
    openSideChat: (chatId: string, side: CloudHistorySideChat, signal?: AbortSignal) =>
      get<CloudHistoryChat>(`chats/${id(chatId)}/side`, { signal }, undefined, side, undefined, 'POST'),
    openBlankSideChat: (side: CloudHistoryBlankSideChat, signal?: AbortSignal) =>
      get<CloudHistoryChat>('side-chats', { signal }, undefined, side, undefined, 'POST'),
    /** Why opening a side chat of this chat would be refused right now, or null when it would open. */
    sideChatAvailability: (chatId: string, cutAtTurn: readonly SideChatCutHarness[] | null, signal?: AbortSignal) =>
      get<CloudHistorySideChatAvailability>(
        `chats/${id(chatId)}/side${cutAtTurn?.length ? `?cutAtTurn=${cutAtTurn.join(',')}` : ''}`,
        { signal },
      ),
    /** Why forking this chat would be refused right now, or null when it would fork. */
    forkAvailability: (chatId: string, cutAtTurn: readonly SideChatCutHarness[] | null, signal?: AbortSignal) =>
      get<CloudHistorySideChatAvailability>(
        `chats/${id(chatId)}/fork${cutAtTurn?.length ? `?cutAtTurn=${cutAtTurn.join(',')}` : ''}`,
        { signal },
      ),
    rollbackChat: (chatId: string, rollback: CloudHistoryChatRollback, signal?: AbortSignal) =>
      get<CloudHistoryChatRolledBack>(`chats/${id(chatId)}/rollback`, { signal }, undefined, rollback, undefined, 'POST'),
    getAttachment: (chatId: string, signal?: AbortSignal) =>
      get<CloudHistoryAttachment>(`chats/${id(chatId)}/attachment`, { signal }),
    updateChat: (
      chatId: string,
      update: CloudHistoryChatUpdate,
      signal?: AbortSignal,
    ) =>
      get<CloudHistoryChat>(
        `chats/${id(chatId)}`,
        { signal },
        undefined,
        update,
      ),
    acknowledgeAttention: (
      chatId: string,
      throughRevision: number,
      signal?: AbortSignal,
    ) =>
      get<CloudHistoryChat>(
        `chats/${id(chatId)}/attention`,
        { signal },
        undefined,
        { throughRevision },
      ),
    listRuns: (chatId: string, page?: CloudHistoryOptions) =>
      get<CloudHistoryPage<CloudHistoryRun>>(`chats/${id(chatId)}/runs`, page),
    getRun: (runId: string, signal?: AbortSignal) =>
      get<CloudHistoryRun>(`runs/${id(runId)}`, { signal }),
    listEvents: (runId: string, page?: CloudHistoryOptions) =>
      get<CloudHistoryEvents>(`runs/${id(runId)}/events`, page),
    listTraces: (runId: string, page?: CloudHistoryOptions) =>
      get<CloudHistoryEvents>(`runs/${id(runId)}/traces`, page),
    /** Whether this account may use Freebuff Projects (admins and an allowlist). */
    getProjectsAccess: (signal?: AbortSignal) =>
      get<{ allowed: boolean }>('projects-access', { signal }),
  }
}
