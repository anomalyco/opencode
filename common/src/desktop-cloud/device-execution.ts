import { z } from 'zod/v4'
import {
  SPONSORED_WINDOWS_CONTAINMENT,
  SPONSORED_WINDOWS_EXECUTION_SURFACE,
} from '../ads/sponsored-windows'
import { CLAUDE_TRANSCRIPT_ID } from './claude-turn-marks'

/** A Codex turn id (`turn/started`), as a side chat forks its parent's thread before it. */
export const CODEX_TURN_ID = /^[a-zA-Z0-9_.:-]{1,128}$/
import { devicePanelOperation } from './device-panels'
import { deviceGitHubRequest } from './device-github'
import { deviceLocalMcpCallRequest } from './local-mcp'

/** V1 stays read-only. V2 execution requires an explicit local opt-in. */
export const DEVICE_EXECUTION_VERSION = 1
export const DEVICE_READ_BYTES = 64 * 1024
export const DEVICE_DIRECTORY_ENTRIES = 100
export const DEVICE_OPERATION_MS = 25_000
export const DEVICE_HEARTBEAT_MS = 10_000
/** The longest ago a wake's command may be told to have ended; Desktop tells an older one as this old.
 * Well inside the two days of Stops Cloud compares it with. */
export const DEVICE_WAKE_AGE_MAX_MS = 24 * 60 * 60_000
/**
 * How long a folder's enrollment outlives its last heartbeat (server only: Desktop does not read
 * it). Until then a turn reads it `reconnecting` and waits 45 s for it, not 15 s, and its stream
 * reconnects without re-registering. Desktop's bridge gives up after five failed reconnects
 * (~23 s) and then retries an approved folder every 30 s; at 60 s most of those retries came
 * back to a `gone` session.
 */
export const DEVICE_SESSION_SECONDS = 180
export const DEVICE_FRAME_BYTES = 512 * 1024
export const DEVICE_EXEC_OUTPUT_BYTES = 16 * 1024 * 1024
export const DEVICE_EXEC_FRAME_BYTES = 24 * 1024 * 1024
export const DEVICE_EXEC_MS = 5 * 60_000
/** How long Desktop's `request_elevation` card waits for the user to approve it (elevation.ts). */
export const DEVICE_ELEVATION_APPROVAL_MS = 10 * 60_000
/** How long an approved elevated command may run before Desktop gives up on it (elevation.ts). */
export const DEVICE_ELEVATION_COMMAND_MS = 5 * 60_000
/**
 * A `request_elevation` operation's deadline: the approval window, then the command, plus a
 * minute for delivery and the answer. Under DEVICE_EXEC_MS a user who took a few minutes to
 * approve, or a command that ran a while, outlived the operation and Cloud refused Desktop's
 * answer (`bridge` 504). Cloud applies a change at once and Desktop only with a release, so
 * shortening either window leaves Cloud waiting less than installed builds take.
 */
export const DEVICE_ELEVATION_MS =
  DEVICE_ELEVATION_APPROVAL_MS + DEVICE_ELEVATION_COMMAND_MS + 60_000
/**
 * A `sites_prepare_next` operation's deadline: the Next.js preparation's own limit
 * (NEXT_PREPARE_MS, sites/next-prepare.ts) plus a minute for delivery and the answer. It installs
 * the OpenNext adapter and Wrangler, builds Next.js and bundles the Worker; at DEVICE_EXEC_MS a
 * first build on Windows was cut off part way (in the week to 2026-12-01, 68 device runs ended
 * at exactly 300 s, 65 of them on Windows), and the agent's retry started the build over.
 */
export const DEVICE_NEXT_PREPARE_MS = 16 * 60_000
/** The longest deadline `deviceOperationMs` gives: what a lane's index and the ledger outlive. */
export const DEVICE_LONGEST_OPERATION_MS = Math.max(
  DEVICE_EXEC_MS,
  DEVICE_ELEVATION_MS,
  DEVICE_NEXT_PREPARE_MS,
)
export const deviceExecutionTarget = z
  .object({
    sessionId: z.string().uuid(),
    bindingId: z.string().uuid(),
  })
  .strict()
export type DeviceExecutionTarget = z.infer<typeof deviceExecutionTarget>
export const deviceExecutionContext = z
  .object({
    platform: z.enum(['darwin', 'linux', 'win32']),
    displayName: z.string().trim().min(1).max(200).optional(),
    nativeTools: z.boolean().optional(),
    panelProtocolVersion: z.literal(1).optional(),
    tasksPanel: z.literal(true).optional(),
    nativeHarnesses: z.boolean().optional(),
    concurrentHarnesses: z.literal(true).optional(),
    /** Answers `move_export`: another of the account's computers can take over this folder's chats. */
    deviceMove: z.literal(true).optional(),
    /** Answers `connect_chat`: Cloud may ask this project folder to connect one of its chats' own folders. */
    connectChat: z.literal(true).optional(),
    /** Answers `agentic_offer_facts`: Cloud may ask the agentic offer route after this folder's turns. */
    agenticOffers: z.literal(true).optional(),
    /** Answers `sponsored_exec`: Cloud's sponsored agent may run its commands here, contained. */
    sponsoredExec: z.literal(true).optional(),
    /** Honours `sponsored_exec`'s `secretOutput`: that command's output never enters its receipt. */
    sponsoredSecretOutput: z.literal(true).optional(),
    /** Honours `scope.warmup`: a new Cloud chat's first turn runs here read-only while it moves (warmup.ts). */
    readOnlyOpener: z.literal(true).optional(),
    /** Honours `scope.sideParentId`: a side chat's read-only turn runs in its parent's own worktree. */
    sideParentScope: z.literal(true).optional(),
    /** Honours `harness_start`'s `cloudTools`: a native turn may call tools Cloud runs (cloud-tools.ts). */
    cloudTools: z.literal(true).optional(),
    /** Runs `harness_start` with `harness: 'antigravity'` (Google's agy CLI over ACP). */
    antigravityHarness: z.literal(true).optional(),
    /** Branches Antigravity sessions via ACP `session/fork` (chat forks, side chats, turn reviews). */
    antigravityFork: z.literal(true).optional(),
    /** Honours `harness_start`'s `serviceTier` for Codex inference speed (`fast` | `ultrafast`). */
    codexServiceTier: z.literal(true).optional(),
    githubConnect: z.literal(true).optional(),
    /** Answers `local_mcp_call` and publishes its local MCP servers (local-mcp.ts). Desktop's
     * account-wide local MCP connection registers with only this; it is no folder's binding. */
    localMcp: z.literal(true).optional(),
    /** This install's earlier ids, from its own profile after Desktop restored an id a reset had
     * replaced. A chat bound with one may move to this folder (web device-execution/rebind.ts). */
    previousDeviceIds: z.array(z.string().uuid()).min(1).max(8).optional(),
    cwd: z.string().min(1).max(4096),
    rg: z.string().max(4096),
  })
  .strict()
/**
 * A registration's context as the broker stored it. Registration stays strict, but during a roll
 * the build that stored it can be newer than the one reading it: Desktop asks for a capability
 * before web knows it, so a new build accepts the key and an old one would refuse every run on that
 * folder. A read drops keys it does not know.
 */
export const storedDeviceExecutionContext = z.object(deviceExecutionContext.shape)
export const deviceExecRequest = z
  .object({
    method: z.literal('exec'),
    command: z.string().min(1).max(200_000),
    outputLimit: z.number().int().min(1).max(DEVICE_EXEC_OUTPUT_BYTES),
  })
  .strict()
export const deviceExecResult = z
  .object({
    kind: z.literal('exec'),
    stdout: z.string().max(DEVICE_EXEC_OUTPUT_BYTES),
    stderr: z.string().max(DEVICE_EXEC_OUTPUT_BYTES),
    statusCode: z.number().int(),
  })
  .strict()
export const deviceIdSchema = z.string().uuid()
export const deviceRelativePath = z
  .string()
  .min(1)
  .max(1024)
  .refine(
    (path) =>
      !path.startsWith('/') &&
      !path.includes('\\') &&
      !path.includes(':') &&
      !path.includes('\0') &&
      !path.split('/').some((part) => part === '..' || part.startsWith('.')),
    'Use a workspace-relative path without hidden files or traversal',
  )
export const deviceReadRequest = z.discriminatedUnion('method', [
  z
    .object({ method: z.literal('read_file'), path: deviceRelativePath })
    .strict(),
  z
    .object({
      method: z.literal('list_directory'),
      path: deviceRelativePath.optional(),
    })
    .strict(),
])
export type DeviceReadRequest = z.infer<typeof deviceReadRequest>
export const deviceReadResult = z.discriminatedUnion('kind', [
  z
    .object({
      kind: z.literal('file'),
      text: z.string().max(DEVICE_READ_BYTES),
      truncated: z.boolean(),
    })
    .strict(),
  z
    .object({
      kind: z.literal('directory'),
      entries: z
        .array(
          z
            .object({
              name: z.string().max(1024),
              kind: z.enum(['file', 'directory']),
            })
            .strict(),
        )
        .max(DEVICE_DIRECTORY_ENTRIES),
      truncated: z.boolean(),
    })
    .strict(),
  z
    .object({
      kind: z.literal('error'),
      code: z.enum(['unavailable', 'refused']),
    })
    .strict(),
])
export type DeviceReadResult = z.infer<typeof deviceReadResult>
/**
 * A turn review's native run (web `startDeviceTurnReview`): its own scope beside
 * the turn it reviews, so the forked session never joins that turn's journal.
 */
export function deviceReviewRunId(runId: string) {
  return `${runId}:review`
}
export const deviceToolScope = z
  .object({
    workspaceId: z.string().min(1).max(200),
    runId: z.string().min(1).max(200),
    mode: z.enum(['plan', 'build']),
    referencedThreadIds: z
      .array(z.string().min(1).max(120))
      .max(100)
      .optional(),
    /**
     * A Cloud chat's warm-up (warmup.ts): only tools that change nothing run, and the rest answer
     * WARMUP_REFUSAL. Sent only to a device whose context has `readOnlyOpener`.
     */
    warmup: z.literal(true).optional(),
    /**
     * A side chat's parent (history-store.ts `openSideChat`): its read-only turns may run in the
     * parent's own checkout, a worktree that otherwise serves only the parent. Sent only to a
     * device whose context has `sideParentScope`.
     */
    sideParentId: z.string().min(1).max(200).optional(),
  })
  .strict()
export const deviceToolRequest = z
  .object({
    method: z.literal('tool'),
    scope: deviceToolScope,
    name: z.string().min(1).max(200),
    callId: z.string().min(1).max(200).optional(),
    input: z.unknown().optional(),
  })
  .strict()
export const deviceManifestRequest = z
  .object({
    method: z.literal('manifest'),
    scope: deviceToolScope,
  })
  .strict()
/** A chat's Git state for another of the account's computers (docs/desktop/device-execution.md, "Moving a chat to another computer"). */
export const deviceMoveExportRequest = z
  .object({
    method: z.literal('move_export'),
    workspaceId: z.string().min(1).max(200),
    /** Commits the receiving computer has; the bundle leaves out what they reach. */
    have: z.array(z.string().regex(/^[a-f0-9]{40}(?:[a-f0-9]{24})?$/)).max(256),
  })
  .strict()
/** `move_export`'s value: the uploaded archive (a source upload), never the bytes. */
export const deviceMoveExport = z
  .object({
    uploadId: z.string().uuid(),
    sha256: z.string().regex(/^[a-f0-9]{64}$/),
    bytes: z.number().int().positive(),
  })
  .strict()
export type DeviceMoveExport = z.infer<typeof deviceMoveExport>
export type DeviceMoveExportRequest = z.infer<typeof deviceMoveExportRequest>
/**
 * Asks a project's connected folder to connect a chat's own folder (its Desktop worktree or
 * per-chat directory) that Desktop has not connected since it started, as opening the chat would:
 * Buffy's send to an idle chat (web buffy/run.ts `reconnect`). Desktop connects only the folder the
 * chat is already bound to, under the project folder's saved approval, and answers its target
 * (`deviceExecutionTarget`).
 */
export const deviceConnectChatRequest = z
  .object({
    method: z.literal('connect_chat'),
    workspaceId: z.string().min(1).max(200),
  })
  .strict()
export type DeviceConnectChatRequest = z.infer<typeof deviceConnectChatRequest>
/**
 * The folder's agentic offer facts, as Desktop sent them with its own offer request (capability,
 * fit facts, OS); its value is read with `deviceAgenticOfferFactsSchema`. Read-only, never journaled.
 */
export const deviceAgenticOfferFactsRequest = z
  .object({ method: z.literal('agentic_offer_facts') })
  .strict()
/**
 * The funded Accept's Windows floor grant (COD-1335), relayed by Cloud: the
 * only grant that selects the floor broker on a Windows computer
 * (`sponsoredBrokerArm`). Absent on every macOS and Linux run.
 */
export const deviceSponsoredExecGrant = z
  .object({
    executionSurface: z.literal(SPONSORED_WINDOWS_EXECUTION_SURFACE),
    containment: z.literal(SPONSORED_WINDOWS_CONTAINMENT),
  })
  .strict()
export type DeviceSponsoredExecGrant = z.infer<typeof deviceSponsoredExecGrant>
/**
 * One command of an accepted sponsored run, run CONTAINED in the folder: the
 * sponsored sandbox (sandbox-exec on macOS, bwrap on Linux), a private runtime
 * directory for `runId` and read-only Git, never the plain `exec` shell. It has
 * side effects, so it is journaled; its result is `deviceExecResult`'s shape.
 *
 * On Windows (COD-1335) there is no sandbox: the run's commands get the floor
 * (PowerShell 5.1, a scrubbed environment, the private runtime directory)
 * only with `grant`, and `timeoutSeconds` bounds the command's whole process
 * tree on the computer (exit 124), since PowerShell has no `timeout`. Both
 * ride only a floor run's request: an older Desktop parses this strictly.
 */
/**
 * A Windows floor command's time limit when Cloud names none (COD-1335), and
 * the one `cloud_sandbox_exec` names: under the device's own operation cap
 * ({@link DEVICE_EXEC_MS}), so the computer ends the command's whole job and
 * answers 124 before the operation itself times out. Without it, a command
 * that backgrounds a process (a dev server, a watcher, `Start-Process`)
 * would hold the Job Object owner, which waits for the whole job, until the cap.
 */
export const DEVICE_SPONSORED_FLOOR_TIMEOUT_SECONDS = 290
export const deviceSponsoredExecRequest = z
  .object({
    method: z.literal('sponsored_exec'),
    scope: deviceToolScope,
    runId: z.string().uuid(),
    command: z.string().min(1).max(200_000),
    outputLimit: z.number().int().min(1).max(DEVICE_EXEC_OUTPUT_BYTES),
    grant: deviceSponsoredExecGrant.optional(),
    /**
     * The command prints a secret Cloud wrote it to fetch (Instant setup's minted key): the
     * computer answers its output once and journals its receipt without it. Sent only to a
     * computer that registered `sponsoredSecretOutput`; an older Desktop parses this strictly.
     */
    secretOutput: z.literal(true).optional(),
    timeoutSeconds: z
      .number()
      .int()
      .min(1)
      .max(DEVICE_EXEC_MS / 1000)
      .optional(),
  })
  .strict()
export type DeviceSponsoredExecRequest = z.infer<typeof deviceSponsoredExecRequest>
export const deviceToolFailure = z
  .object({ kind: z.literal('tool_error'), message: z.string().max(4000) })
  .strict()
export const deviceProgress = z
  .object({
    id: deviceIdSchema,
    sequence: z.number().int().positive(),
    value: z.unknown().optional(),
  })
  .strict()
export const deviceReceiptRequest = z
  .object({
    method: z.literal('receipt'),
    scope: deviceToolScope,
    operationId: deviceIdSchema,
    digest: z.string().regex(/^[a-f0-9]{64}$/),
  })
  .strict()
export const deviceSteeringMessage = z
  .object({ id: deviceIdSchema, prompt: z.string().min(1).max(200_000) })
  .strict()
/** Journal event kind of a native turn's call to a tool Cloud runs (`harness_start`'s `cloudTools`). */
export const DEVICE_CLOUD_TOOL_EVENT = 'cloud_tool'
export const DEVICE_CLOUD_TOOLS_MAX = 40
/** The largest input (as JSON) Desktop journals for one call: well inside one `harness_read` (2 MB). */
export const DEVICE_CLOUD_TOOL_INPUT_CHARS = 1_000_000
/** One tool Cloud runs for a native turn: what the CLI is shown. Cloud parses the input again itself. */
export const deviceCloudTool = z
  .object({
    name: z.string().regex(/^[a-z][a-z0-9_]{0,63}$/),
    description: z.string().max(20_000),
    /** The input's JSON Schema (an object schema). */
    inputSchema: z.record(z.string(), z.unknown()),
  })
  .strict()
export type DeviceCloudTool = z.infer<typeof deviceCloudTool>
export const deviceHarnessRequest = z.discriminatedUnion('method', [
  z
    .object({
      method: z.literal('harness_steer'),
      scope: deviceToolScope,
      message: deviceSteeringMessage,
    })
    .strict(),
  z
    .object({
      method: z.literal('harness_start'),
      scope: deviceToolScope,
      harness: z.enum(['codex', 'claude-code', 'antigravity']),
      prompt: z.string().min(1).max(200_000),
      model: z.string().max(200),
      effort: z
        .enum(['minimal', 'low', 'medium', 'high', 'xhigh', 'max', 'ultra'])
        .optional(),
      serviceTier: z.enum(['fast', 'ultrafast']).optional(),
      images: z
        .array(
          z.object({
            data: z.string().max(16_000_000),
            mediaType: z.string().max(100),
          }),
        )
        .max(10)
        .optional(),
      previousState: z.unknown().optional(),
      /** A completed runtime transfer must not resume a session from another machine. */
      resetSession: z.boolean().optional(),
      /**
       * A forked chat's first turn: `previousState` is its source's session, which this turn
       * branches into a new one instead of resuming. A Desktop without it refuses the request
       * (the schema is strict), never resuming the source's session in two chats.
       */
      forkSession: z.literal(true).optional(),
      /**
       * With `forkSession`, after a Claude Code chat was rolled back (claude-turn-marks.ts): the
       * branch keeps the session only up to this transcript entry. A Desktop without it refuses the
       * request (the schema is strict), never resuming the turns the user rolled back.
       */
      resumeSessionAt: z.string().regex(CLAUDE_TRANSCRIPT_ID).optional(),
      /**
       * With `forkSession`, a Codex side chat opened while its parent's turn ran: the branch keeps
       * the thread up to before this turn (`thread/fork` `beforeTurnId`), so it holds no half-done
       * turn. A Desktop without it refuses the request (the schema is strict), never forking the
       * running turn in.
       */
      forkBeforeTurnId: z.string().regex(CODEX_TURN_ID).optional(),
      /**
       * A side chat's turn (history-store.ts `openSideChat`): read-only, with no Freebuff tools,
       * because its parent's agent is working in the same folder. A Desktop without it refuses
       * the request (the schema is strict), never running a side chat with write access.
       */
      readOnly: z.literal(true).optional(),
      /**
       * A Claude Code chat's wake (the kept process answered on its own after a background task
       * finished): the turn sends nothing and shows that answer (Desktop's claude-live-session.ts).
       * Cloud queues one only for a Desktop that reported the wake, so no older build sees it.
       */
      backgroundWake: z.literal(true).optional(),
      importedHistory: z.string().max(20 * 1024 * 1024).optional(),
      /** Quoted history used only when neither Cloud nor Desktop has a CLI session. */
      initialPrompt: z.string().max(2 * 1024 * 1024).optional(),
      documents: z
        .array(
          z
            .object({
              name: z.string().max(1024),
              text: z.string().max(1_000_000),
            })
            .strict(),
        )
        .max(12)
        .optional(),
      injectAgentsMd: z.boolean().optional(),
      /**
       * Tools Cloud runs for this turn (web cloud-tools.ts: the artifact tools). Desktop offers
       * each to the CLI beside its own; a call is journaled as a `cloud_tool` event
       * `{ callId, name, input }` and answered with `harness_answer` (`questionId` is the call's
       * id). Sent only to a device whose context has `cloudTools`: the schema is strict.
       */
      cloudTools: z.array(deviceCloudTool).max(DEVICE_CLOUD_TOOLS_MAX).optional(),
      /** How to use `cloudTools`, appended to the CLI's instructions. */
      cloudToolsPrompt: z.string().max(20_000).optional(),
    })
    .strict(),
  z
    .object({
      method: z.literal('harness_answer'),
      scope: deviceToolScope,
      questionId: deviceIdSchema,
      answer: z.unknown().optional(),
    })
    .strict(),
  z
    .object({ method: z.literal('harness_status'), scope: deviceToolScope })
    .strict(),
  z
    .object({
      method: z.literal('harness_read'),
      scope: deviceToolScope,
      cursor: z.number().int().nonnegative(),
    })
    .strict(),
  z
    .object({ method: z.literal('harness_stop'), scope: deviceToolScope })
    .strict(),
])
export const deviceHarnessPage = z
  .object({
    events: z.array(
      z.object({
        kind: z.string(),
        payload: z.unknown(),
        cursor: z.number().int().positive(),
      }),
    ),
    cursor: z.number().int().nonnegative(),
    done: z.boolean(),
  })
  .strict()

/**
 * The error a Freebuff turn on a computer fails with at its cap (web turn-limit.ts).
 * A native Claude Code or Codex turn has no cap since 2026-11-08.
 */
export const DEVICE_HARNESS_TIME_LIMIT_MESSAGE =
  'This turn reached the 120-minute limit for a turn running on your computer. Completed steps are saved; send a message to continue.'
/** Journal `error` text Desktop builds from before 2026-11-08 write when a native turn reaches their 60-minute cap. */
const LEGACY_DEVICE_HARNESS_TIME_LIMIT_MESSAGE =
  'This turn reached the 60-minute limit for a turn running on your computer. Completed steps are saved; send a message to continue.'
/** Journal `error` text when the native turn was stopped (`harness_stop`) before it finished. */
export const DEVICE_HARNESS_STOPPED_MESSAGE =
  'The turn running on your computer was stopped before it finished. Completed steps are saved; send a message to continue.'

/** Desktop's refusal of a turn that found another still reading the chat's Claude Code process
 *  (harness/claude-live-session.ts): before 2026-12-02 every message sent during a wake turn. */
export const CLAUDE_LIVE_ATTACHED_MESSAGE = 'This Claude Code session already has a turn attached.'

export type DeviceHarness = 'codex' | 'claude-code' | 'antigravity'
const HARNESS_LABEL: Record<DeviceHarness, string> = {
  codex: 'Codex',
  'claude-code': 'Claude Code',
  antigravity: 'Antigravity',
}
const HARNESS_ACCOUNT: Record<DeviceHarness, string> = {
  codex: 'ChatGPT',
  'claude-code': 'Claude',
  antigravity: 'Google',
}
const HARNESS_COMMAND: Record<DeviceHarness, string> = {
  codex: 'codex',
  'claude-code': 'claude',
  antigravity: 'agy',
}
const PICK_FREEBUFF = 'choose a Freebuff model from the model picker to keep going'

/** Desktop's own copy for a turn it could not run, already worded for the
 *  user (harness/claude-code.ts, codex-errors.ts, codex.ts). */
/** Desktop's refusal of a chat whose checkout (a worktree, or a chat moved there) is another chat's. */
export const CHECKOUT_OTHER_CHAT_REFUSAL = 'This checkout belongs to another chat'
/** Desktop's refusal of a chat another of its local projects holds (device-context.ts `assertConnected`). */
export const CHAT_IN_OTHER_PROJECT_REFUSAL = 'Cloud chat belongs to another local project'

const DESKTOP_WORDED = [
  /^This agent runs your local (Claude Code|Codex CLI|Antigravity CLI), which is signed out\./,
  /^Your Google account has no Antigravity plan\./,
  /^Antigravity CLI is not installed on this computer\./,
  /^Antigravity couldn’t reach Google to verify your sign-in\./,
  /^Your organization’s Claude Code policy disables autonomous permission mode\b/,
  /^Freebuff stopped this turn after its Claude Code elevation guard failed\./,
  /\. Update it to keep using this agent, or switch to another from the selector\.$/,
]

/** When the CLI says its plan's limit resets, as it printed it (the computer's own clock). */
function limitReset(message: string): string | null {
  const at =
    /\btry again at ([^()\n]{1,60}?)\.?\s*$/i.exec(message) ??
    /\bresets (?:at )?([^()\n·∙|]{1,40}?(?: \([^)\n]{1,40}\))?)\.?\s*(?:$|[·∙|])/i.exec(message)
  return at?.[1]?.trim() || null
}

/**
 * What to do when Desktop refuses a chat because its folder's identity no longer matches the chat's
 * binding and no known input says why (Desktop's `bindingChangeAdvice` 'unknown'). The notice that
 * shows it has Reconnect folder. Builds before this pointed at Settings > General > Diagnose, which
 * the page no longer shows (#10015); the hosted page rewrites that sentence from them.
 */
export const CHECKOUT_RECONNECT_FIX =
  'Choose Reconnect folder to connect it again, or start a new chat in this folder. This chat’s history is kept.'

/** Added to a failed turn that started without its computer (web `cloudRunErrorMessage`): otherwise
 * the user saw only the generic failure and could not tell the turn never had their files or
 * terminal. The hosted Desktop page finds it in a failed turn's error to offer Reconnect and retry. */
export const DEVICE_UNREACHABLE_RUN_NOTE =
  'Your computer did not respond when this message started, so Freebuff had no access to its files or terminal. Check that Freebuff Desktop is open, then send the message again.'

/**
 * The user-facing message for a native turn's journal `error`, or null when it
 * is not one we can name. Desktop builds before these messages existed wrote the
 * SDK's own text for every abort ("Claude Code process aborted by user").
 *
 * The CLI runs on the user's computer with their own sign-in, so most failures
 * are theirs to fix there: signed out, plan limit used up, a model their plan
 * cannot use. Only fixed classes are named; the CLI's raw text never is (it can
 * quote the request).
 */
export function deviceHarnessFailureMessage(
  message: string,
  harness?: DeviceHarness,
): string | null {
  if (
    message === DEVICE_HARNESS_TIME_LIMIT_MESSAGE ||
    message === LEGACY_DEVICE_HARNESS_TIME_LIMIT_MESSAGE ||
    message === DEVICE_HARNESS_STOPPED_MESSAGE
  )
    return message
  if (/process aborted by user/i.test(message))
    return DEVICE_HARNESS_STOPPED_MESSAGE
  // Desktops before `sideParentScope` refused every side chat of a chat in its own worktree.
  if (message === CHECKOUT_OTHER_CHAT_REFUSAL)
    return 'Freebuff on your computer refused this chat because its folder is another chat’s worktree. Update Freebuff Desktop on that computer, then send your message again.'
  if (message === CLAUDE_LIVE_ATTACHED_MESSAGE)
    return 'Claude Code on your computer was still finishing an earlier reply in this chat, so your message didn’t start. Completed steps are saved; send your message again.'
  if (message.length <= 1000 && DESKTOP_WORDED.some((pattern) => pattern.test(message)))
    return message
  if (!harness) return null
  const label = HARNESS_LABEL[harness]
  const account = HARNESS_ACCOUNT[harness]
  if (
    /\b(hit your (usage )?limit|usage limit reached|(5-hour|weekly|session) limit reached|quota exhausted|resource_exhausted|rate limit exceeded|too many requests)\b/i.test(
      message,
    )
  ) {
    const reset = limitReset(message)
    return `Your ${account} plan’s ${label} usage limit is used up${reset ? ` until ${reset}` : ''}. Wait for it to reset, or ${PICK_FREEBUFF}.`
  }
  const unsupported =
    /The '([\w.:/-]{1,80})' model is not supported when using Codex with a ChatGPT account/.exec(
      message,
    )
  if (unsupported)
    return `Your ChatGPT plan can’t use ${unsupported[1]} in Codex. Choose another model from the model picker.`
  if (
    harness === 'antigravity' &&
    /\b(model\b.*\b(not supported|unavailable|not available|not found)|unsupported option)\b/i.test(
      message,
    )
  )
    return `Your Google account can’t use that model in Antigravity. Choose another model from the model picker.`
  if (/spend cap set by the owner of your workspace/i.test(message))
    return `Your ${account} workspace’s spend cap for ${label} is used up. Ask a workspace owner to raise it, or ${PICK_FREEBUFF}.`
  if (/\bworkspace is out of credits\b/i.test(message))
    return `Your ${account} workspace is out of ${label} credits. Add credits there, or ${PICK_FREEBUFF}.`
  if (/^Quota exceeded\. Check your plan and billing details|credit balance is too low/i.test(message))
    return `The account ${label} signs in with on your computer is out of quota or credit. Check its plan and billing, or ${PICK_FREEBUFF}.`
  if (new RegExp(`^Could not install ${label}\\b`).test(message))
    return `Freebuff couldn’t install ${label} on your computer. Check that computer’s internet connection, then send your message again.`
  return null
}

/** A native turn's failure that no class names: which CLI failed and where, never its raw text. */
export function deviceHarnessUnnamedFailure(harness: DeviceHarness): string {
  const label = HARNESS_LABEL[harness]
  return `${label} stopped on your computer with an error. Completed steps are saved; send a message to try again. If it keeps happening, run \`${HARNESS_COMMAND[harness]}\` in a terminal on that computer to see why, or ${PICK_FREEBUFF}.`
}
export const deviceValueResult = z
  .object({
    kind: z.literal('value'),
    value: z.unknown().optional(),
    changes: z.array(z.unknown()).max(2000).optional(),
  })
  .strict()
export const deviceRequest = z.union([
  deviceReadRequest,
  deviceExecRequest,
  deviceToolRequest,
  deviceManifestRequest,
  deviceHarnessRequest,
  deviceReceiptRequest,
  deviceMoveExportRequest,
  deviceConnectChatRequest,
  deviceAgenticOfferFactsRequest,
  deviceSponsoredExecRequest,
  deviceGitHubRequest,
  deviceLocalMcpCallRequest,
])
export const deviceResult = z.union([
  deviceReadResult,
  deviceExecResult,
  deviceValueResult,
  deviceToolFailure,
])
export type DeviceToolScope = z.infer<typeof deviceToolScope>
export type DeviceRequest = z.infer<typeof deviceRequest>
export type DeviceResult = z.infer<typeof deviceResult>
/**
 * How long a device operation may take: the server's deadline for a mutating one, from when it
 * is posted, and Desktop's cap on its own work, from when it arrives. A read's server deadline
 * is shorter (DEVICE_OPERATION_MS or the caller's `answerMs`).
 */
export function deviceOperationMs(request: DeviceRequest): number {
  if (request.method !== 'tool') return DEVICE_EXEC_MS
  if (request.name === 'request_elevation' || request.name === 'propose_hook') return DEVICE_ELEVATION_MS
  if (request.name === 'sites_prepare_next') return DEVICE_NEXT_PREPARE_MS
  return DEVICE_EXEC_MS
}
export const deviceRegistration = z
  .object({
    protocolVersion: z.literal(DEVICE_EXECUTION_VERSION),
    deviceId: deviceIdSchema,
    bindingId: deviceIdSchema,
  })
  .strict()
export const deviceExecutionRegistration = z
  .object({
    protocolVersion: z.literal(2),
    deviceId: deviceIdSchema,
    bindingId: deviceIdSchema,
    context: deviceExecutionContext,
  })
  .strict()
export const deviceNativeRegistration = deviceExecutionRegistration.extend({
  protocolVersion: z.literal(3),
  context: deviceExecutionContext.extend({ nativeTools: z.literal(true) }),
})
export const deviceSession = z
  .object({
    sessionId: deviceIdSchema,
    token: z.string().min(32).max(128),
  })
  .strict()
export type DeviceSession = z.infer<typeof deviceSession>
export const deviceOperation = z
  .object({
    id: deviceIdSchema,
    sessionId: deviceIdSchema,
    bindingId: deviceIdSchema,
    expiresAt: z.number().int(),
    request: deviceRequest,
  })
  .strict()
export type DeviceOperation = z.infer<typeof deviceOperation>
export const deviceReply = z
  .object({ id: deviceIdSchema, result: deviceResult })
  .strict()
export const deviceFrame = z.discriminatedUnion('type', [
  z.object({ type: z.literal('panel'), operation: devicePanelOperation }).strict(),
  z.object({ type: z.literal('cancel'), id: deviceIdSchema }).strict(),
  z.object({ type: z.literal('ready') }).strict(),
  z.object({ type: z.literal('heartbeat') }).strict(),
  z
    .object({ type: z.literal('operation'), operation: deviceOperation })
    .strict(),
])
export const deviceCapabilities = z
  .object({
    deviceNames: z.literal(true).optional(),
    enabled: z.boolean(),
    protocolVersion: z.literal(DEVICE_EXECUTION_VERSION),
    methods: z.array(z.enum(['read_file', 'list_directory'])),
    executionProtocolVersion: z.literal(2).optional(),
    nativeProtocolVersion: z.literal(3).optional(),
    panelProtocolVersion: z.literal(1).optional(),
    tasksPanel: z.literal(true).optional(),
    concurrentHarnesses: z.literal(true).optional(),
    deviceMove: z.literal(true).optional(),
    connectChat: z.literal(true).optional(),
    agenticOffers: z.literal(true).optional(),
    sponsoredExec: z.literal(true).optional(),
    /** Accepts `sponsoredSecretOutput` in a registration's context. */
    sponsoredSecretOutput: z.literal(true).optional(),
    readOnlyOpener: z.literal(true).optional(),
    sideParentScope: z.literal(true).optional(),
    cloudTools: z.literal(true).optional(),
    codexServiceTier: z.literal(true).optional(),
    antigravityHarness: z.literal(true).optional(),
    githubConnect: z.literal(true).optional(),
    localMcp: z.literal(true).optional(),
    previousDevices: z.literal(true).optional(),
    /** Accepts a wake with a payload (`{workspaceId, source, dedupeKey, body}`). */
    wakePayloads: z.literal(true).optional(),
    /** Accepts such a wake's `ageMs`. */
    wakeAge: z.literal(true).optional(),
    /** Its prompt classifier reads a CI wake's body. Desktop offers `watch_pr_checks` only to such a server. */
    ciWakes: z.literal(true).optional(),
    /** Accepts `origin: 'scratch'` on a project Desktop creates or binds. */
    projectOrigin: z.literal(true).optional(),
    /** Has `POST connect`: register, bind the folder's project and open the event stream in one request. */
    connect: z.literal(true).optional(),
  })
  .strict()

/** On `POST connect`'s answer: the session it registered, and the project it bound when asked to. */
export const DEVICE_SESSION_HEADER = 'x-freebuff-device-session'
export const DEVICE_TOKEN_HEADER = 'x-freebuff-device-token'
export const DEVICE_PROJECT_HEADER = 'x-freebuff-device-project'

/** Deterministic UUID-shaped identity from a SHA-256 digest; never a credential. */
export function deviceIdentity(hex: string): string {
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-4${hex.slice(13, 16)}-a${hex.slice(17, 20)}-${hex.slice(20, 32)}`
}
