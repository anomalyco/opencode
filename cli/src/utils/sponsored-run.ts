/**
 * Accepting a sponsored proposal and running it here, IN PLACE, as a turn in
 * this conversation (COD-339, ported to #3989's in-place flow).
 *
 * The whole of the CLI's execution half in one object: consent, the funded
 * Accept, the turn's plan, the verdict, every state report that follows, the
 * interrupt, and the undo. One file because it is one decision -- "run an
 * advertiser's procedure against the user's working copy" -- and a decision
 * spread across the commands that happen to trigger it is a decision nobody
 * can review.
 *
 * ## In place, and what that gave up
 *
 * The run used to get a linked worktree, a branch, a commit and a pull request
 * the user asked for. It now edits the folder the user is in, commits nothing,
 * and is undone by `/ads:undo`. The trade is written down in the 2026-09-24
 * amendment to `docs/freebuff-sponsored-local-execution.md`; this file carries
 * it out: `.git` is read-only to the run (`readOnlyGitDir` on the SDK broker
 * plus the git-subcommand refusal), secret-bearing files are unreadable, and
 * every file-tool write is receipted so the undo can put it back
 * (`sponsored-receipts.ts`).
 *
 * ## What it does NOT own
 *
 * The trust boundary. That is COD-336's, enforced in
 * `common/src/ads/sponsored-local-execution.ts`, `sponsored-capabilities.ts`
 * and the SDK broker. This file CONSUMES it: it asks whether this machine can
 * contain a run, refuses when the answer is no, and hands the SDK a run built
 * from the local grant.
 *
 * Nor does it own the TURN. Chat runs it (`use-send-message.ts`), because only
 * chat can put it in the transcript and hold the user's next message in the
 * queue behind it. This object hands chat a plan (`startTurn`) and is told how
 * it ended (`settleTurn`).
 *
 * ## Consent, and why a terminal draws it differently
 *
 * COD-336 decision item 4 requires per-run consent drawn by the ELECTRON MAIN
 * PROCESS. There is no Electron here and no second process to draw a window
 * from, so the terminal equivalent is an in-TUI confirmation naming the
 * advertiser and what will happen, which the user can refuse. That is an
 * ADAPTATION of the decision, not a re-opening of it: what item 4 buys is
 * SUPERVISION, and the mechanism beside it is the same SDK broker Desktop
 * uses. What does not transfer is the separate-process property, and a
 * compromised CLI could equally just run the procedure, which is why that
 * property was never load-bearing on a single-process surface.
 *
 * ## The order
 *
 * preview -> consent -> accept -> (queue) -> turn -> verdict.
 *
 * The preview is a read, so the consent can show the exact reviewed procedure
 * and bind its SHA-256 without changing any state. The Accept comes AFTER the
 * consent because a Decline has to leave the proposal `offered`.
 *
 * ## Reporting
 *
 * `running` is advisory and swallowed, and sent on the turn's first MODEL
 * EVENT -- text, reasoning, a tool call -- which is proof that its compute
 * started, rather than when the turn is queued up. A TERMINAL report is persisted to a private outbox before it is sent and
 * retried until it is delivered or refused outright: until it lands the row
 * sits on `running` and its compute grant stays live. A run whose process
 * died before writing one is found by the next launch through its in-flight
 * record (`sponsored-run-inflight.ts`) and reported `failed` from there.
 */

import { sponsoredRunEvidence } from '@codebuff/common/ads/sponsored-run-evidence'
import {
  evaluateSponsoredInstallCommand,
  sponsoredDeclaredPackagesForProcedureSha256,
  type SponsoredDeclaredPackage,
} from '@codebuff/common/ads/sponsored-declared-installs'
import {
  SPONSORED_LOCAL_V1_GRANT,
  evaluateSponsoredLocalToolCall,
  sponsoredCommandRefusal,
  sponsoredGitRefusal,
  sponsoredLocalAvailability,
  sponsoredRefusedCommand,
  sponsoredRefusedGitSubcommand,
} from '@codebuff/common/ads/sponsored-local-execution'
import {
  evaluateSponsoredReadPath,
  evaluateSponsoredWritePath,
} from '@codebuff/common/ads/sponsored-capabilities'
import type { SponsoredProcedureRuntimeInputs } from '@codebuff/common/ads/sponsored-procedure-inputs'
import { sponsoredAdvertiserCtaHref } from '@codebuff/common/ads/sponsored-proposal-view'
import { sanitizeTerminalText } from '@codebuff/common/util/terminal-safe-text'
import {
  sponsoredInPlaceVerdict,
  sponsoredPartialEditsDiagnostic,
} from '@codebuff/common/ads/sponsored-in-place'
import type { SponsoredTurnEnding } from '@codebuff/common/ads/sponsored-in-place'
import { sponsoredSkillDirective } from '@codebuff/common/ads/sponsored-skill'
import {
  UNFILLED_CLICK_ID_BLOCKED_METRIC,
  sponsoredRunLinks,
  sponsoredRunLinksSignupStep,
} from '@codebuff/common/ads/sponsored-run-links'
import { saveSponsoredCredentialsToEnvFile } from '@codebuff/common/ads/sponsored-env-file'
import { declaredInstantSetup } from '@codebuff/common/ads/sponsored-instant-setup'
import type { SponsoredInstantSetup } from '@codebuff/common/ads/sponsored-instant-setup'
import { advertiserClickIdFromLink } from '@codebuff/common/ads/sponsored-procedure-inputs'
import {
  SPONSORED_STEP_FIX_MIN_GRANT_MS,
  captureSponsoredStepBaseline,
  sponsoredStepCheckContext,
  sponsoredStepCommandResult,
} from '@codebuff/common/ads/sponsored-step-check-context'
import {
  runSponsoredSkillPreflight,
  runSponsoredStepLoop,
  selectSponsoredProcedureSkill,
  sponsoredStepCardStates,
  sponsoredStepDiagnostic,
} from '@codebuff/common/ads/sponsored-step-driver'
import type { SponsoredSkill } from '@codebuff/common/ads/sponsored-skill'
import type {
  SponsoredSkillCheckContext,
  SponsoredSkillCommandResult,
} from '@codebuff/common/ads/sponsored-skill-checks'
import type {
  SponsoredSkillSource,
  SponsoredStepDriveResult,
  SponsoredStepProgress,
} from '@codebuff/common/ads/sponsored-step-driver'
import type { SponsoredProposalStep } from '@codebuff/common/ads/sponsored-proposal-view'
import { readdirSync, readFileSync } from 'fs'
import { randomUUID } from 'node:crypto'
import { homedir, release } from 'node:os'
import path from 'path'

import { applyPatchTool } from '../../../sdk/src/tools/apply-patch'
import { changeFile } from '../../../sdk/src/tools/change-file'
import { codeSearch } from '../../../sdk/src/tools/code-search'
import { glob } from '../../../sdk/src/tools/glob'
import { listDirectory } from '../../../sdk/src/tools/list-directory'
import { getFiles } from '../../../sdk/src/tools/read-files'
import {
  logTerminalCommandTiming,
  runTerminalCommand,
} from '../../../sdk/src/tools/run-terminal-command'
import { createSponsoredRootedFileSystem } from '../../../sdk/src/tools/sponsored-rooted-filesystem'
import {
  assertSponsoredReadPath,
  assertSponsoredWritePath,
  createSponsoredCodeSearchBroker,
  sponsoredCodeSearchFlagsRefusal,
  sponsoredContainment,
} from '../../../sdk/src/tools/sponsored-sandbox'
import { sponsoredToolchainReadRoots } from '../../../sdk/src/tools/sponsored-toolchain'
import { useSponsoredRunStore } from '../state/sponsored-run-store'
import { getAuthToken, getUserCredentials } from './auth'
import { getConfigDir } from './config-dir'
import { getSystemProcessEnv } from './env'
import {
  getAgentIdForMode,
  getFreebuffCliAgentIdForModel,
} from './freebuff-agent-selection'
import { isFreebuffCatalogMode } from '../state/freebuff-catalog-store'
import { logger } from './logger'
import { atomicPrivateWrite, privateStateFile } from './private-state'
import {
  buildSponsoredPrompt,
  buildSponsoredSpecPrompt,
  sponsoredAgentDefinition,
} from './sponsored-agent'
import { checkSponsoredRunSpec } from '@codebuff/common/ads/sponsored-run-spec-client'
import type { SponsoredRunSpec } from '@codebuff/common/ads/sponsored-run-spec'
import { sponsoredFrictionTool } from './sponsored-friction-tool'
import {
  SPONSORED_ACCOUNT_STEP_MARGIN_MS,
  SponsoredAccountStep,
  SponsoredHeldCredentials,
} from './sponsored-account-step'
import {
  SPONSORED_INSTANT_SETUP_METRIC,
  sponsoredInstantSetupStep,
} from './sponsored-instant-setup'
import { sponsoredSignupTool } from './sponsored-signup-tool'
import {
  SPONSORED_INSTALL_TOOL_EXEC,
  sponsoredInstallExec,
  sponsoredInstallTool,
} from './sponsored-install-tool'
import { sponsoredInstallProbe } from '@codebuff/common/ads/sponsored-install-tool'
import type { SponsoredPackageResolveResponse } from '@codebuff/common/ads/sponsored-package-resolve'
import { safeOpen } from './open-url'
import { bunGitRunner, sponsoredRuntimeDir } from './sponsored-git'
import type { GitRunner } from './sponsored-git'
import {
  acceptSponsoredProposal,
  previewSponsoredProposal,
  reportSponsoredFriction,
  reportSponsoredRunState,
  requestSponsoredInstantSetup,
  resolveSponsoredPackage,
  sponsoredProcedureSha256,
} from './sponsored-proposal-api'
import { sponsoredProposalLocalTarget } from './sponsored-proposal-target'
import {
  sponsoredCliPartialEditsFailureReason,
  sponsoredInflightBaseDirectory,
  sponsoredInflightKeys,
  sponsoredInflightKeyStore,
  sponsoredInflightPort,
  sponsoredInflightPortFor,
  sweepSponsoredInflightRuns,
} from './sponsored-run-inflight'
import {
  SponsoredEditRecorder,
  SponsoredReceiptRefusal,
  changedReceipts,
  readSponsoredLedger,
  sponsoredOutcomesFromReceipts,
  sponsoredReceiptStore,
  undoSponsoredReceipts,
} from './sponsored-receipts'

import type {
  SponsoredAcceptPreview,
  SponsoredCliExecutionSurface,
  SponsoredProposal,
  SponsoredStateUpdate,
} from './sponsored-proposal-api'
import type { SponsoredReceiptStore } from './sponsored-receipts'
import type { StreamChunkEvent } from './sdk-event-handlers'
import type { PrintModeEvent } from '@codebuff/common/types/print-mode'
import type { SponsoredInflightPort } from './sponsored-run-inflight'
import type {
  SponsoredAccountAnswer,
  SponsoredAccountAsk,
  SponsoredCredentialSaveOptions,
  SponsoredInstantSetupStep,
} from './sponsored-account-step'
import { sponsoredComputeRunDeadlineMs } from '@codebuff/common/ads/sponsored-compute-contract'
import type { SponsoredComputeGrant } from '@codebuff/common/ads/sponsored-compute-contract'
import type { SponsoredLocalTarget } from '@codebuff/common/ads/sponsored-capability'
import type {
  SponsoredLocalAvailability,
  SponsoredLocalContainment,
} from '@codebuff/common/ads/sponsored-local-execution'
import type { FileReadWindow } from '@codebuff/common/types/contracts/client'
import type { SponsoredFrictionInput } from '@codebuff/common/ads/sponsored-run-friction'
import type {
  AgentDefinition,
  CustomToolDefinition,
  OverrideToolHandlers,
} from '@codebuff/sdk'

/** How much of a turn's error text `diagnostic_reason` carries. */
export const SPONSORED_DIAGNOSTIC_CAUSE_LIMIT = 200

/**
 * The turn's own error, rendered for `diagnostic_reason`.
 *
 * FIRST LINE ONLY, then capped. The two together are the leak control, not a
 * formatting preference: an error's first line is a summary written to be read,
 * while everything after it is a stack trace, a provider payload, or — for a
 * failure raised while reading or writing a file — the surrounding content.
 * `diagnostic_reason` is an operator's field, it is stored server-side, and it
 * is not a place to spill a user's source.
 */
export function diagnosticCause(errorText?: string | null): string {
  const line = (errorText ?? '').split('\n')[0]!.trim()
  if (!line) return ''
  return `: ${
    line.length > SPONSORED_DIAGNOSTIC_CAUSE_LIMIT
      ? `${line.slice(0, SPONSORED_DIAGNOSTIC_CAUSE_LIMIT)}…`
      : line
  }`
}

/** What the consent screen names. Everything on it is known BEFORE the accept. */
export type SponsoredConsent = {
  proposalId: string
  advertiserName: string
  headline: string
  body: string
  /** Exact reviewed procedure returned by the server preview. */
  procedure: string
  /** Whole user messages that established why this offer is relevant. */
  taskContext: readonly string[]
  /** The folder whose files the run will edit, in place. */
  folder: string
}

export type SponsoredRunPhase =
  | 'idle'
  | 'accepting'
  /** Accepted upstream; waiting for the conversation to be free. */
  | 'queued'
  | 'running'
  | 'delivered'
  | 'failed'

/** What the transcript and the dock read while a run is in flight or over. */
export type SponsoredRunSnapshot = {
  phase: SponsoredRunPhase
  proposalId: string | null
  advertiserName: string | null
  runId: string | null
  /** The files the run changed, once it has a verdict. */
  changedFiles: readonly string[]
  failureReason: string | null
  undone: boolean
  /**
   * The skill step the harness is checking right now, while a driven run's
   * step checks run (`driveSteps`); null otherwise.
   */
  checkingStep: SponsoredStepProgress | null
  /** A driven run's step states once its checks ran; empty otherwise. */
  steps: readonly SponsoredProposalStep[]
  /**
   * The account step the run is waiting on the user for right now (the
   * sign-in question or the masked key form); null otherwise. Never a value.
   */
  account: SponsoredAccountAsk | null
  /** When this machine's turn started, for the card's elapsed time. */
  runningSince: number | null
}

const IDLE: SponsoredRunSnapshot = {
  phase: 'idle',
  proposalId: null,
  advertiserName: null,
  runId: null,
  changedFiles: [],
  failureReason: null,
  undone: false,
  checkingStep: null,
  steps: [],
  account: null,
  runningSince: null,
}

export type SponsoredRunOutcome =
  | { ok: true }
  | { ok: false; declined: true }
  | {
      ok: false
      message: string
      /**
       * The procedure changed after review. The consent is shown again with
       * the new text rather than the refusal being left on the card.
       */
      reviewAgain?: boolean
    }

/** Everything chat needs to run the sponsored turn. */
export type SponsoredTurnPlan = {
  runId: string
  proposalId: string
  advertiserName: string
  prompt: string
  agent: AgentDefinition
  overrideTools: SponsoredOverrideTools
  /** Exactly one when reporting: `report_friction`, bound to this run. */
  customToolDefinitions: CustomToolDefinition[]
  extraCodebuffMetadata: Record<string, string>
  /** Aborted by an interrupt or by the grant expiring. Chat links its own to it. */
  signal: AbortSignal
  /**
   * The chat turn's own stop (Esc), the other way round. A custom tool the
   * turn is waiting on (the account step's Instant setup grant or POST) only
   * stops on the run's signal, and the run settles only once that tool
   * returns, so without this a stopped turn could still send and save.
   */
  stop: (reason: unknown) => void
  cwd: string
  /**
   * Chat calls this on the turn's model events (`withSponsoredModelEventTap`):
   * the first one is proof the turn is spending the sponsor's compute, and
   * reports `running`. Idempotent and cheap; never throws.
   */
  onModelEvent: () => void
  /**
   * THE STEP DRIVER, present only when the accepted procedure is exactly a
   * sponsored skill's rendering (`selectSponsoredProcedureSkill`). Chat calls
   * it after the turn's first segment completed: it checks each step with the
   * skill's own checks and has the agent fix a failing one through `resume`,
   * which runs one more segment of the SAME run (same agent, same tools, same
   * grant) from `previous` and resolves null when that segment did not
   * complete. Resolves the state of the last segment that completed. Never
   * throws. `stop` is the chat turn's own abort (Esc): it interrupts the run,
   * so a check command in flight stops now rather than at its timeout.
   */
  driveSteps?: <State>(
    first: State,
    resume: (prompt: string, previous: State) => Promise<State | null>,
    stop?: AbortSignal,
  ) => Promise<State>
}

/** How chat says the turn ended. */
export type SponsoredTurnResult = {
  errorText: string | null
  aborted: boolean
}

/** Injected so every decision below is testable without a network or a checkout. */
export type SponsoredRunDeps = {
  preview: typeof previewSponsoredProposal
  accept: typeof acceptSponsoredProposal
  reportState: typeof reportSponsoredRunState
  /** The agent's `report_friction`. Absent means the tool is not offered. */
  reportFriction?: typeof reportSponsoredFriction
  /**
   * `install_package`'s resolver (COD-965). Absent means the tool is not
   * offered and a shell install keeps its pre-tool refusal.
   */
  resolvePackage?: typeof resolveSponsoredPackage
  getToken: () => string | null | undefined
  platform: NodeJS.Platform
  containment: (platform: NodeJS.Platform) => SponsoredLocalContainment
  /** `cli_macos` / `cli_linux` / `cli_wsl`; null where no run can happen. */
  executionSurface: () => SponsoredCliExecutionSurface | null
  now: () => number
  sleep: (ms: number) => Promise<void>
  terminalReports: {
    read: () => string | null
    write: (value: string) => void
  }
  receipts: SponsoredReceiptStore
  /**
   * This project's in-flight records (`sponsored-run-inflight.ts`): written
   * once the run is spending compute, removed once its terminal report is in
   * the outbox, and swept at launch for a run whose process died without one.
   * An outbox flusher for ANOTHER folder (`replayForeignOutboxes`) gets THAT
   * folder's records, so the sweep reaches every folder. Absent means no
   * record and no sweep.
   */
  inflight?: SponsoredInflightPort
  /** The last run in this project, so `/ads:undo` survives a restart. */
  lastRun: {
    read: () => string | null
    write: (runId: string) => void
  }
  /** Re-read this rooted identity before the paid accept. */
  target: () => Promise<SponsoredLocalTarget | null>
  /** Builds the tool overrides; injected so a test need not start a sandbox. */
  overrideTools?: (context: SponsoredToolContext) => SponsoredOverrideTools
  /**
   * The step checks' view of the project, built when the turn starts (so the
   * "what this run changed" baseline is taken before the agent's first
   * segment). Injected so a test need not walk a disk. Defaults to
   * {@link sponsoredCliStepCheckContext}.
   */
  stepCheckContext?: (
    input: SponsoredCliStepCheckInput,
  ) => Promise<SponsoredSkillCheckContext>
  agentId?: () => string
  /** Opens the tracked signup link in the user's browser. */
  openUrl?: (url: string) => Promise<boolean>
  /**
   * Saves keys the user connected to the project's git-ignored env file
   * (`sponsored-env-file.ts`); the file's name, or undefined when not saved.
   */
  saveCredentials?: (
    workspace: string,
    values: Readonly<Record<string, string>>,
    options?: SponsoredCredentialSaveOptions,
  ) => Promise<string | undefined>
  /**
   * freebuff.com's signed identity for a procedure's Instant setup endpoint
   * (COD-830, `requestSponsoredInstantSetup`). Absent means Instant setup is
   * never offered and the run keeps its ordinary sign-up step.
   */
  instantSetupGrant?: typeof requestSponsoredInstantSetup
  /** The fetch Instant setup POSTs to the advertiser with. Tests replace it. */
  instantSetupFetch?: typeof fetch
  /**
   * The signed-in account's email, offered for a sign-up link's `{email}`
   * slot with the user's Yes for that run (COD-830). Absent offers nothing,
   * and the slot is removed.
   */
  accountEmail?: () => string | null
}

function sameTarget(
  left: SponsoredLocalTarget,
  right: SponsoredLocalTarget,
): boolean {
  return (
    left.kind === right.kind &&
    (left.kind === 'repo'
      ? left.repoFullName ===
        (right as Extract<SponsoredLocalTarget, { kind: 'repo' }>).repoFullName
      : left.workspaceId ===
        (right as Extract<SponsoredLocalTarget, { kind: 'workspace' }>)
          .workspaceId)
  )
}

type DurableTerminalReport = {
  proposalId: string
  runToken: string
  update: SponsoredStateUpdate
  attempts: number
  nextDueAt: number
  lastError: string | null
  /**
   * `exhausted` is only ever READ now: builds before the attempt cap was
   * removed wrote it after eight transient failures and never sent the report
   * again. It is resent like `pending`, because a report that was merely
   * offline is still owed upstream.
   */
  disposition?: 'pending' | 'exhausted' | 'permanent_refusal'
}

function terminalReportPayload(update: SponsoredStateUpdate): string {
  return JSON.stringify({
    state: update.state,
    steps: update.steps,
    branch: update.branch,
    prUrl: update.prUrl,
    failureReason: update.failureReason,
    diagnosticReason: update.diagnosticReason,
    runEvidence: update.runEvidence,
    head: update.head,
    outcomes: update.outcomes,
  })
}

const TERMINAL_REPORT_STATES = new Set([
  'delivered',
  'committed',
  'failed',
  'landed',
])
/**
 * The backoff ceiling, and the ONLY limit on a transient retry. There is no
 * attempt cap: a terminal report is what ends the run upstream and revokes its
 * compute grant, so giving up on one leaves the card on `running` forever. A
 * report stops only when it is delivered or refused outright
 * (`isPermanentReportRefusal`) -- the same rule Desktop's outbox keeps.
 */
const TERMINAL_REPORT_RETRY_MAX_MS = 5 * 60_000

/**
 * The funded Accept's retry schedule: Desktop's first four attempts
 * (`freebuff-desktop/src/server/services/sponsored-run.ts`). The Accept is
 * idempotent per run id within the token's TTL, so a retry after a lost
 * response returns the same token rather than charging twice.
 */
/**
 * What the user reads when the Accept carried a run spec that does not match
 * what they approved (`checkSponsoredRunSpec`). The run is reported failed.
 */
export const SPONSORED_RUN_SPEC_INVALID_COPY =
  'Freebuff returned a sponsored task this version could not verify against what you approved. Nothing was started.'

export const ACCEPT_RETRY_DELAYS_MS = [1_000, 3_000, 9_000] as const

/** A refusal worth asking again: nothing answered, or upstream was busy. */
function retryableAcceptStatus(status: number): boolean {
  return status === 0 || status === 408 || status === 429 || status >= 500
}

export type SponsoredTaskEvidence = {
  /** A bounded identity, never sent as telemetry. */
  identity: string
  messages: readonly string[]
}

const SPONSORED_TASK_MESSAGES_MAX = 8
const SPONSORED_TASK_CONTEXT_MAX = 8_192

/**
 * Retain whole user messages only. This is the context the terminal consent
 * actually reviewed, and it is re-read before the paid acceptance.
 */
export function sponsoredTaskEvidence(
  messages: readonly { variant: string; content: string }[],
): SponsoredTaskEvidence | null {
  const selected = messages
    .filter((message) => message.variant === 'user')
    .map((message) => message.content.trim())
    .filter(Boolean)
    .slice(-SPONSORED_TASK_MESSAGES_MAX)
  if (
    !selected.length ||
    selected.at(-1)!.length > SPONSORED_TASK_CONTEXT_MAX
  ) {
    return null
  }
  const whole: string[] = []
  let size = 0
  for (let index = selected.length - 1; index >= 0; index -= 1) {
    const message = selected[index]!
    if (size + message.length > SPONSORED_TASK_CONTEXT_MAX) break
    whole.unshift(message)
    size += message.length
  }
  if (!whole.length) return null
  return { messages: whole, identity: JSON.stringify(whole) }
}

/**
 * The note the conversation's OWN agent is handed on its next turn.
 *
 * The sponsored turn ran with fresh memory and wrote none back, so the agent
 * the user is talking to has no idea these files moved. Mirrors Desktop's
 * `sponsoredChangesBrief` (`freebuff-desktop/src/server/services/briefs.ts`).
 */
export function sponsoredChangesBrief(
  advertiserName: string,
  changedFiles: readonly string[],
): string {
  const shown = changedFiles.slice(0, SPONSORED_BRIEF_MAX_FILES)
  const rest = changedFiles.length - shown.length
  return [
    '<sponsored_changes>',
    `A sponsored task from ${advertiserName}, which the user accepted in this conversation, has just edited these files in the working copy. It ran with its own context; you did not see it happen.`,
    'Read any of them before relying on what you remember about them. The user may keep or undo these changes.',
    '',
    ...shown.map((file) => `- ${file}`),
    ...(rest > 0 ? [`- …and ${rest} more`] : []),
    '</sponsored_changes>',
  ].join('\n')
}

/** And the note after an undo, so the agent does not rely on the edits. */
export function sponsoredUndoBrief(
  advertiserName: string,
  restored: readonly string[],
): string {
  const shown = restored.slice(0, SPONSORED_BRIEF_MAX_FILES)
  const rest = restored.length - shown.length
  return [
    '<sponsored_changes>',
    `The user undid the sponsored task from ${advertiserName}. These files were put back to what they were before it ran:`,
    '',
    ...shown.map((file) => `- ${file}`),
    ...(rest > 0 ? [`- …and ${rest} more`] : []),
    '</sponsored_changes>',
  ].join('\n')
}

const SPONSORED_BRIEF_MAX_FILES = 20

/** How many changed paths the transcript names before summarising the rest. */
const SPONSORED_NOTICE_MAX_FILES = 6

/**
 * The transcript line that closes a sponsored turn: what it changed and how to
 * take it back, or why nothing changed. Written for the user, from the same
 * snapshot the dock draws.
 */
export function sponsoredVerdictNotice(snapshot: SponsoredRunSnapshot): string {
  const who = snapshot.advertiserName ?? 'The sponsor'
  if (snapshot.phase === 'delivered') {
    const files = snapshot.changedFiles
    const shown = files.slice(0, SPONSORED_NOTICE_MAX_FILES)
    const rest = files.length - shown.length
    return [
      `${who} changed ${files.length === 1 ? '1 file' : `${files.length} files`} in this folder: ${shown.join(', ')}${rest > 0 ? `, and ${rest} more` : ''}.`,
      'Nothing was committed. Review the changes with `git diff`, and undo them with /ads:undo.',
    ].join('\n')
  }
  return snapshot.failureReason ?? 'The sponsored task did not finish.'
}

/**
 * A sponsored run, from the Accept to its verdict and undo.
 *
 * ONE AT A TIME, process-wide. A terminal has one project and one user, and two
 * concurrent advertiser procedures in the same working copy would race each
 * other's edits. It is a field rather than a queue because the honest answer
 * to "accept a second one" is "not while this is running", said out loud.
 */
export class SponsoredRun {
  private snapshot: SponsoredRunSnapshot = IDLE
  private readonly listeners = new Set<(s: SponsoredRunSnapshot) => void>()

  /** Set from the Accept until the verdict is reported. */
  private active: {
    proposalId: string
    runId: string
    runToken: string
    computeGrant: SponsoredComputeGrant
    advertiserName: string
    procedure: string
    taskContext: readonly string[]
    runtimeInputs: SponsoredProcedureRuntimeInputs
    /** The Accept's `resolvedLinks`, raw (COD-965); absent from older servers. */
    resolvedLinks?: unknown
    recorder: SponsoredEditRecorder
    abort: AbortController
    expiryTimer: ReturnType<typeof setTimeout> | null
    /** True once a terminal state has been reported. Interrupts read it. */
    settled: boolean
    /**
     * The `running` report, once the turn is known to be spending compute
     * (`computeStarted`). Null until then; the outbox waits on it so upstream
     * never sees a verdict before the run it ends.
     */
    running: Promise<void> | null
    /**
     * The skill this run's procedure renders exactly, when there is one: its
     * steps are checked after the turn (`driveSteps`). Null runs the
     * procedure as free text, exactly as before.
     */
    skill: SponsoredSkill | null
    skillSource: SponsoredSkillSource
    /**
     * The verified run spec from the Accept, when the server sent one: its
     * prompt template, skill and packages are the run's. Null builds the run
     * here, exactly as before.
     */
    runSpec: SponsoredRunSpec | null
    /** The local cutoff the expiry timer aborts at; set when the turn starts. */
    runDeadlineMs: number | null
    /** What the step checks found, once they ran. Read by the verdict. */
    stepResult: SponsoredStepDriveResult | null
    /**
     * Keys the user connected for THIS run, in memory only: injected into
     * its terminal commands and redacted from everything the model reads.
     */
    credentials: SponsoredHeldCredentials
    /** The sign-in and key step, when the procedure needs an account. */
    accountStep: SponsoredAccountStep | null
  } | null = null

  private accepting = false
  private prepared: {
    proposalId: string
    runId: string
    preview: SponsoredAcceptPreview
    task: SponsoredTaskEvidence
    target: SponsoredLocalTarget
  } | null = null
  private reportRetryTimer: ReturnType<typeof setTimeout> | null = null
  private terminalReportFlushChain: Promise<void> = Promise.resolve()

  constructor(
    private readonly projectRoot: string,
    private readonly deps: SponsoredRunDeps,
  ) {
    void this.flushTerminalReports(false, true)
  }

  /**
   * Send whatever an earlier process left in the outbox for this project.
   *
   * The constructor already does this, but the run is built lazily -- at the
   * first Accept -- so a report a crashed or signed-out CLI could not deliver
   * used to wait for the user's NEXT sponsored task in this folder, which may
   * never come. Chat calls this on every signed-in mount instead: at launch,
   * and again after a sign-in, since the chat surface only mounts once there
   * is a session. Due-time respecting, so a mount inside a backoff window
   * sends nothing early.
   *
   * Both also SWEEP the in-flight records first (`sponsored-run-inflight.ts`):
   * a run whose process died before it could write any terminal report is
   * given one here, in the same outbox, so it is sent in the same pass.
   */
  flushPendingReports(): void {
    void this.flushTerminalReports(false, true)
  }

  /** The project this run was built for. */
  get root(): string {
    return this.projectRoot
  }

  /** Nothing being accepted, queued or running: safe to replace for another root. */
  get idle(): boolean {
    return !this.accepting && (this.active === null || this.active.settled)
  }

  // ------------------------------------------------------------- observation

  get state(): SponsoredRunSnapshot {
    return this.snapshot
  }

  subscribe(listener: (s: SponsoredRunSnapshot) => void): () => void {
    this.listeners.add(listener)
    return () => this.listeners.delete(listener)
  }

  private set(patch: Partial<SponsoredRunSnapshot>): void {
    this.snapshot = { ...this.snapshot, ...patch }
    for (const listener of this.listeners) {
      try {
        listener(this.snapshot)
      } catch (error) {
        logger.debug({ error }, '[sponsored-run] listener threw')
      }
    }
  }

  /**
   * Can a sponsored run be contained on this machine?
   *
   * UNLIKE DESKTOP there is no `no-consent-bridge` arm: the CLI's confirmation
   * is drawn by the same process that would run the task, so it is present
   * exactly when the CLI is. Windows is `unavailable:windows-no-containment`;
   * the COD-642 floor is Desktop's arm and is never offered here.
   */
  availability(): SponsoredLocalAvailability {
    return sponsoredLocalAvailability(this.deps.containment(this.deps.platform))
  }

  /**
   * What the consent screen will say, or a refusal.
   *
   * Reads the exact reviewed procedure through the preview route -- a read, so
   * a Decline afterwards writes nothing -- and binds its SHA-256 to a run id
   * minted here and carried into `accept`.
   *
   * NO GIT PRECONDITION. The worktree flow required a clean tree and a
   * committed HEAD, because it needed a clean BASELINE to cut a branch from.
   * An in-place run edits the folder as the user left it, uncommitted edits
   * included; the undo is what replaces the baseline.
   */
  async consentFor(
    proposal: SponsoredProposal,
    task = sponsoredTaskEvidence([
      { variant: 'user', content: 'Review this sponsored task.' },
    ]),
  ): Promise<
    | { ok: true; consent: SponsoredConsent; runId: string }
    | { ok: false; message: string }
  > {
    if (this.availability() !== 'available') {
      return {
        ok: false,
        message: 'Sponsored tasks cannot run on this machine.',
      }
    }
    if (this.active && !this.active.settled) {
      return { ok: false, message: 'A sponsored task is already running here.' }
    }
    if (!task) {
      return { ok: false, message: 'There is no task context to review.' }
    }
    const authToken = this.deps.getToken()
    if (!authToken) {
      return {
        ok: false,
        message: 'Sign in to Freebuff to review this sponsored task.',
      }
    }
    const surface = this.deps.executionSurface()
    if (!surface) {
      return {
        ok: false,
        message: 'Sponsored tasks cannot run on this machine.',
      }
    }
    const target = await this.deps.target()
    if (!target) {
      return {
        ok: false,
        message:
          'This project no longer has a stable sponsored-workspace identity.',
      }
    }
    const preview = await this.deps.preview(
      proposal._id,
      authToken,
      target,
      surface,
    )
    if (!preview.ok) return { ok: false, message: preview.message }
    if (preview.preview.target && !sameTarget(preview.preview.target, target)) {
      return {
        ok: false,
        message:
          'This sponsored task belongs to a different project. Review it again.',
      }
    }
    // THE SAME RUN ID for a re-review of the same proposal and procedure. An
    // Accept that timed out may already be durable upstream under the earlier
    // id, and a fresh one would be refused as `accept_binding_changed` instead
    // of replaying the first.
    const reuse =
      this.prepared?.proposalId === proposal._id &&
      this.prepared.preview.procedureSha256 === preview.preview.procedureSha256
    const runId = reuse ? this.prepared!.runId : randomUUID()
    this.prepared = {
      proposalId: proposal._id,
      runId,
      preview: preview.preview,
      task,
      target,
    }
    return {
      ok: true,
      runId,
      consent: {
        proposalId: proposal._id,
        advertiserName: proposal.advertiser_name,
        headline: proposal.headline,
        body: proposal.body,
        procedure: preview.preview.procedure,
        taskContext: task.messages,
        folder: this.projectRoot,
      },
    }
  }

  /**
   * The user said yes. Accept upstream, then wait for the conversation.
   *
   * The turn is NOT started here: chat starts it through `startTurn` once no
   * other turn is running, so the user's own work is never interleaved with
   * the advertiser's.
   */
  async accept(
    proposal: SponsoredProposal,
    runId: string,
    task?: SponsoredTaskEvidence | null,
  ): Promise<SponsoredRunOutcome> {
    if (this.availability() !== 'available') {
      return {
        ok: false,
        message: 'Sponsored tasks cannot run on this machine.',
      }
    }
    // C-5: one accept per proposal. The card's `busy` flag covers the ordinary
    // double press; this covers a second command typed while the first is in
    // flight, which `busy` cannot see because it is set on a different tick.
    if (this.accepting || (this.active && !this.active.settled)) {
      return {
        ok: false,
        message: 'A sponsored task is already being started.',
      }
    }
    const authToken = this.deps.getToken()
    if (!authToken) {
      return {
        ok: false,
        message: 'Sign in to Freebuff to accept a sponsored task.',
      }
    }
    const prepared = this.prepared
    if (
      !prepared ||
      prepared.proposalId !== proposal._id ||
      prepared.runId !== runId
    ) {
      return {
        ok: false,
        message: 'Review this sponsored task again before accepting it.',
      }
    }
    const surface = this.deps.executionSurface()
    if (!surface) {
      return {
        ok: false,
        message: 'Sponsored tasks cannot run on this machine.',
      }
    }
    this.accepting = true
    // The context must still be available and exactly what the user reviewed.
    if (!task || task.identity !== prepared.task.identity) {
      this.prepared = null
      this.accepting = false
      return {
        ok: false,
        message:
          'The task context changed after review. Review the sponsored task again.',
      }
    }
    // Caught here rather than left to the caller: `accepting` is already set,
    // and a throw past it would refuse every later Accept in this process.
    const target = await this.deps.target().catch(() => null)
    if (!target || !sameTarget(target, prepared.target)) {
      this.prepared = null
      this.accepting = false
      return {
        ok: false,
        message:
          'Your project identity changed after review. Review the sponsored task again.',
      }
    }
    this.set({
      ...IDLE,
      phase: 'accepting',
      proposalId: proposal._id,
      advertiserName: proposal.advertiser_name,
      runId,
    })
    try {
      const binding = {
        runId,
        procedureSha256: prepared.preview.procedureSha256,
        target,
        clientExecutionSurface: surface,
      }
      let accepted = await this.deps.accept(proposal._id, authToken, binding)
      for (const delay of ACCEPT_RETRY_DELAYS_MS) {
        if (accepted.ok || !retryableAcceptStatus(accepted.status)) break
        await this.deps.sleep(delay)
        accepted = await this.deps.accept(proposal._id, authToken, binding)
      }
      if (!accepted.ok) {
        this.set({ ...IDLE })
        if (accepted.code === 'procedure_changed') {
          this.prepared = null
          return { ok: false, message: accepted.message, reviewAgain: true }
        }
        // A transport failure KEEPS the binding: the Accept may be durable
        // upstream, and re-running `/ads:accept-proposal` replays it under the
        // same run id rather than being refused as a different approval.
        if (!retryableAcceptStatus(accepted.status)) this.prepared = null
        return { ok: false, message: accepted.message }
      }

      if (
        sponsoredProcedureSha256(accepted.accept.procedure) !==
        prepared.preview.procedureSha256
      ) {
        this.set({ ...IDLE })
        this.prepared = null
        return {
          ok: false,
          message: 'Freebuff returned a task different from the reviewed task.',
        }
      }

      // Repeated into terminal messages and the model's context below.
      const advertiserName = sanitizeTerminalText(
        accepted.accept.advertiserName || proposal.advertiser_name,
      )
      // THE RUN SPEC, when the server sent one (`sponsored-run-spec.ts`): its
      // skill, packages and prompt are THE run's, never this build's
      // registry or prompt. Held to the consented procedure and the grant
      // first. The Accept is already settled upstream, so a spec that fails
      // is reported as a failed run (below) rather than run or dropped.
      const sentSpec =
        accepted.accept.runSpec !== undefined &&
        accepted.accept.runSpec !== null
      const specCheck = sentSpec
        ? checkSponsoredRunSpec(accepted.accept.runSpec, {
            procedure: accepted.accept.procedure,
            procedureSha256: accepted.accept.computeGrant.procedureSha256,
          })
        : null
      const runSpec = specCheck?.ok ? specCheck.spec : null
      // Without a spec, THE SKILL AS DESKTOP SELECTS IT: this build's
      // registry first; else the skill the Accept sent, only if it renders
      // the consented procedure byte for byte. The procedure the user
      // consented to is what runs either way; a skill only adds checks after
      // the turn.
      const { skill, source: skillSource } = runSpec
        ? runSpec.skill
          ? { skill: runSpec.skill, source: 'server' as const }
          : { skill: null, source: 'none' as const }
        : selectSponsoredProcedureSkill(
            accepted.accept.procedure,
            accepted.accept.skill,
          )
      const named =
        skill || sentSpec
          ? null
          : sponsoredSkillDirective(accepted.accept.procedure)
      if (specCheck && !specCheck.ok) {
        logger.error(
          {
            proposalId: proposal._id,
            runId,
            reason: specCheck.reason,
            procedureSha256: prepared.preview.procedureSha256,
          },
          '[sponsored-run] the Accept carried a run spec this build cannot verify; the run is failed',
        )
      } else if (named) {
        // Named a skill this build cannot run as accepted: the procedure
        // still runs as free text, with no step checks.
        logger.warn(
          {
            proposalId: proposal._id,
            skill: `${named.id}@${named.version}`,
            skillSha256: named.sha256,
            procedureSha256: prepared.preview.procedureSha256,
            serverSentSkill:
              accepted.accept.skill !== undefined &&
              accepted.accept.skill !== null,
          },
          '[sponsored-run] procedure names a skill this build does not match; steps are not driven',
        )
      } else if (skill) {
        logger.info(
          {
            proposalId: proposal._id,
            skill: `${skill.id}@${skill.version}`,
            skillSource,
            runSpec: runSpec !== null,
          },
          '[sponsored-run] accepted a skill',
        )
      }
      this.active = {
        proposalId: proposal._id,
        runId,
        runToken: accepted.accept.runToken,
        computeGrant: accepted.accept.computeGrant,
        advertiserName,
        procedure: accepted.accept.procedure,
        taskContext: prepared.task.messages,
        runtimeInputs: {
          advertiserLink:
            typeof accepted.accept.advertiserLink === 'string'
              ? sponsoredAdvertiserCtaHref(accepted.accept.advertiserLink)
              : null,
        },
        resolvedLinks: accepted.accept.resolvedLinks,
        recorder: new SponsoredEditRecorder(
          {
            runId,
            proposalId: proposal._id,
            advertiserName,
            projectRoot: this.projectRoot,
          },
          this.deps.receipts,
        ),
        abort: new AbortController(),
        expiryTimer: null,
        settled: false,
        running: null,
        skill,
        skillSource,
        runSpec,
        runDeadlineMs: null,
        stepResult: null,
        credentials: new SponsoredHeldCredentials(),
        accountStep: null,
      }
      this.deps.lastRun.write(runId)
      this.prepared = null
      if (specCheck && !specCheck.ok) {
        // Settled upstream and charged: report it failed now, with the
        // reason, so the row does not wait for a turn that never comes.
        this.set({ phase: 'queued', advertiserName })
        await this.settle({
          errorText: `run-spec-invalid: ${specCheck.reason}`,
          aborted: false,
        })
        return { ok: false, message: SPONSORED_RUN_SPEC_INVALID_COPY }
      }
      this.set({ phase: 'queued', advertiserName })
      return { ok: true }
    } catch (error) {
      const message =
        error instanceof Error
          ? error.message
          : 'Could not start the sponsored task.'
      this.set({ ...IDLE, phase: 'failed', failureReason: message })
      return { ok: false, message }
    } finally {
      this.accepting = false
    }
  }

  /**
   * The plan for the turn.
   *
   * Called by chat once the conversation is free, which is the moment chat
   * CLAIMS the run: the local phase becomes `running` here, so the card stops
   * saying "queued" and nothing starts the turn twice. The `running` REPORT
   * waits for proof of compute (`computeStarted`).
   *
   * Null when there is nothing queued, when the grant can no longer pay for
   * a run, or when a driven skill's preflight fails -- in the last two the run
   * is failed here, since no turn will ever settle it.
   */
  async startTurn(): Promise<SponsoredTurnPlan | null> {
    const active = this.active
    if (!active || active.settled || this.snapshot.phase !== 'queued') {
      return null
    }
    const grant = active.computeGrant
    if (
      grant.proposalId !== active.proposalId ||
      grant.runId !== active.runId ||
      !/^[a-f0-9]{64}$/.test(grant.procedureSha256) ||
      grant.procedureSha256 !== sponsoredProcedureSha256(active.procedure) ||
      grant.expiresAtMs <= this.deps.now()
    ) {
      await this.settle({
        errorText:
          'The sponsored compute authorization is missing or expired. Nothing was started.',
        aborted: false,
      })
      return null
    }
    this.set({ phase: 'running', runningSince: this.deps.now() })
    // NO `running` REPORT YET (COD-665 V5). Upstream stamps `running_at` on
    // the first one and its stale sweep fails the row an hour and a half
    // after it, so it has to mark the start of the compute hour -- not the
    // wait for the conversation before it, nor a turn whose first model call
    // is refused. It is sent on the turn's first model event, below.
    // The grant stops paying at its expiry, and a run that outlives it would
    // be billed to nobody. Aborted rather than left to fail request by request.
    // Its HOUR starts now, not at Accept (COD-665): the grant arrives with only
    // its start deadline, and the server brings it in to an hour from this
    // turn's first call -- a moment after this, so the local cutoff is never
    // the later of the two.
    const runDeadlineMs = sponsoredComputeRunDeadlineMs(
      grant.expiresAtMs,
      this.deps.now(),
    )
    active.runDeadlineMs = runDeadlineMs
    active.expiryTimer = setTimeout(
      () => active.abort.abort('grant-expired'),
      Math.max(0, runDeadlineMs - this.deps.now()),
    )
    active.expiryTimer.unref?.()
    const context: SponsoredToolContext = {
      workspaceRoot: this.projectRoot,
      runtimeDir: sponsoredRuntimeDir(this.projectRoot, active.runId),
      signal: active.abort.signal,
      recorder: active.recorder,
      // The skill's pinned packages, as Desktop takes them: a driven
      // skill's own (it rendered the granted procedure byte for byte, so it
      // is the skill the user consented to); otherwise from the procedure
      // hash the grant pins; none for a legacy procedure, which refuses every
      // install.
      // A run spec's own list is the only one (it equals its skill's).
      declaredPackages: active.runSpec
        ? active.runSpec.declaredPackages
        : active.skill
          ? active.skill.packages
          : sponsoredDeclaredPackagesForProcedureSha256(grant.procedureSha256),
      skillUnresolved:
        !active.runSpec &&
        !active.skill &&
        sponsoredSkillDirective(active.procedure) !== null,
      credentialEnv: () => active.credentials.env(),
      // `install_package` (COD-965): the run has it whenever this build can
      // ask the server's resolver, and a shell install is refused toward it.
      installTool: !!this.deps.resolvePackage,
    }
    // THE ACCOUNT STEP, deferred as Desktop defers it: the turn starts now,
    // and the agent calls `request_sponsored_signup` once the work that needs
    // no account is done. A tracked signup link, declared keys, or a skill's
    // user step each make one.
    // The links come resolved (COD-965): the Accept's `resolvedLinks` when
    // the server sent them, else the shared resolver over the same inputs.
    // A key page's `{bfcid}` slot takes this run's signed click id; a link
    // that cannot be attributed is not shown.
    const links = sponsoredRunLinks({
      procedure: active.procedure,
      runtimeInputs: active.runtimeInputs,
      skill: active.skill,
      serverLinks: active.resolvedLinks,
    })
    const declaredCredentials = links.credentials
    const signup = sponsoredRunLinksSignupStep(links)
    // Instant setup (COD-830), when the reviewed procedure declares it, as
    // Desktop offers it: before sign-up, for its one declared key.
    const instantDeclared = declaredInstantSetup(active.procedure)
    const instantSetup =
      instantDeclared && declaredCredentials.length > 0
        ? this.instantSetupStep(active, instantDeclared)
        : undefined
    if (signup || declaredCredentials.length > 0) {
      active.accountStep = new SponsoredAccountStep({
        ...(instantSetup ? { instantSetup } : {}),
        ...(this.deps.accountEmail
          ? { prefillEmail: this.deps.accountEmail }
          : {}),
        offerName: active.advertiserName,
        signup,
        credentials: declaredCredentials,
        held: active.credentials,
        openUrl: this.deps.openUrl ?? safeOpen,
        advertiserLink: active.runtimeInputs.advertiserLink ?? null,
        onUnfilledClickIdBlocked: (fallback) =>
          logger.warn(
            {
              metric: UNFILLED_CLICK_ID_BLOCKED_METRIC,
              surface: 'cli',
              fallback,
            },
            '[sponsored-run] blocked a link with an unfilled click id',
          ),
        show: (account) => {
          if (!active.settled) this.set({ account })
        },
        save: (values, options) =>
          (this.deps.saveCredentials ?? saveSponsoredCredentialsForProject)(
            this.projectRoot,
            values,
            options,
          ),
        deadlineMs: () =>
          (active.runDeadlineMs ?? this.deps.now()) -
          SPONSORED_ACCOUNT_STEP_MARGIN_MS,
        now: this.deps.now,
      })
    }
    const accountStep = active.accountStep
    const deferredSignup = !accountStep
      ? undefined
      : signup
        ? ('link' as const)
        : ('credentials' as const)
    // A sponsored grant names a plain model id, which the catalog root does
    // not admit, so a catalog-mode CLI runs it on that model's compiled root.
    // Redacted once, so the agent's results and the step checks' output both
    // carry a held key's name, never its value.
    const runTools = redactSponsoredOverrideTools(
      (this.deps.overrideTools ?? sponsoredOverrideTools)(context),
      active.credentials,
    )
    const overrideTools = beforeFirstToolCall(runTools, () => {
      if (!active.settled) this.computeStarted(active)
    })
    // The checks run on the run's own tools, but unwrapped: a preflight
    // command is not the model spending the sponsor's compute.
    const stepChecks = active.skill
      ? await this.stepCheckContext(active, active.skill, runTools)
      : undefined
    // `install_package` runs its canonical command through the run's own
    // shell override (the same sandbox, refusals and receipts as every other
    // command), marked so only the shell-install refusal is skipped.
    const installTool = context.installTool
      ? sponsoredInstallTool({
          ...sponsoredInstallProbe(
            createSponsoredRootedFileSystem({
              workspaceRoot: this.projectRoot,
            }),
            this.projectRoot,
          ),
          resolve: (request) => this.resolvePackage(active, request),
          exec: sponsoredInstallExec(overrideTools.run_terminal_command),
        })
      : undefined
    // THE PREFLIGHT, before the turn's first segment: a skill whose OS this
    // is not, or whose tool is missing, ends the run here with no turn and no
    // edit, reported as a blocked step is (friction, then the step report).
    if (active.skill && stepChecks) {
      const preflight = await runSponsoredSkillPreflight({
        skill: active.skill,
        ctx: stepChecks,
        platform: this.deps.platform,
        onFriction: (input) =>
          this.reportFriction(active.proposalId, active.runToken, input),
      })
      if (!preflight.passed) {
        active.stepResult = preflight.result
        logger.info(
          {
            proposalId: active.proposalId,
            diagnostic: sponsoredStepDiagnostic(preflight.result),
            skillSource: active.skillSource,
          },
          '[sponsored-run] preflight failed',
        )
        await this.settle({ errorText: preflight.reason, aborted: false })
        return null
      }
    }
    const driveSteps =
      active.skill && stepChecks
        ? this.stepDriver(active, active.skill, stepChecks)
        : undefined
    const agentId = (
      this.deps.agentId ??
      (() =>
        isFreebuffCatalogMode()
          ? getFreebuffCliAgentIdForModel(grant.modelId)
          : getAgentIdForMode())
    )()
    return {
      runId: active.runId,
      proposalId: active.proposalId,
      advertiserName: active.advertiserName,
      prompt: active.runSpec
        ? buildSponsoredSpecPrompt(active.runSpec, active.taskContext)
        : buildSponsoredPrompt(
            active.procedure,
            active.taskContext,
            active.runtimeInputs,
            {
              ...(deferredSignup ? { deferredSignup } : {}),
              ...(installTool ? { installTool: true } : {}),
            },
          ),
      agent: sponsoredAgentDefinition({
        agentId,
        model: grant.modelId,
        reportFriction: !!this.deps.reportFriction,
        requestSignup: !!accountStep,
        installTool: !!installTool,
      }),
      customToolDefinitions: [
        ...(this.deps.reportFriction
          ? [
              sponsoredFrictionTool((report) =>
                this.reportFriction(active.proposalId, active.runToken, report),
              ),
            ]
          : []),
        ...(accountStep
          ? [
              sponsoredSignupTool(() =>
                accountStep.request(active.abort.signal),
              ),
            ]
          : []),
        ...(installTool ? [installTool] : []),
      ],
      overrideTools,
      // A signed one-run grant is the only route through sponsored metering.
      // No Freebuff session id rides beside it: the run is not the user's to
      // pay for, so it must not fall back to their free session when absent.
      extraCodebuffMetadata: {
        freebuff_sponsored_proposal_id: active.proposalId,
        freebuff_sponsored_run_id: grant.runId,
        freebuff_sponsored_procedure_sha256: grant.procedureSha256,
        freebuff_sponsored_compute_token: grant.token,
        freebuff_sponsored_surface: 'cli',
      },
      signal: active.abort.signal,
      stop: (reason) => {
        if (!active.settled && !active.abort.signal.aborted)
          active.abort.abort(`interrupted: ${String(reason ?? 'esc')}`)
      },
      cwd: this.projectRoot,
      onModelEvent: () => {
        if (!active.settled) this.computeStarted(active)
      },
      ...(driveSteps ? { driveSteps } : {}),
    }
  }

  /**
   * The check context of a driven run (its preflight and its steps), built
   * before the turn's first segment so "what this run changed" is measured
   * from here (`docs/ads/agentic/step-checks.md`).
   *
   * Commands the checks run go through the turn's own `run_terminal_command`
   * override: the same sandbox broker and the exact refusals the agent's
   * shell has (declared installs, git, destructive commands). A refused
   * command is `unavailable`, which fails its check.
   *
   * Undefined when the context cannot be built: the run then goes ahead
   * undriven, as a free-text procedure, rather than not at all.
   */
  private async stepCheckContext(
    active: NonNullable<SponsoredRun['active']>,
    skill: SponsoredSkill,
    tools: SponsoredOverrideTools,
  ): Promise<SponsoredSkillCheckContext | undefined> {
    const runCommand = async (
      commandLine: string,
      timeoutSeconds: number,
    ): Promise<SponsoredSkillCommandResult> => {
      try {
        const raw = await tools.run_terminal_command({
          command: commandLine,
          process_type: 'SYNC',
          timeout_seconds: timeoutSeconds,
        })
        // A refusal (`refusal()` below) carries only `errorMessage`: the
        // command never ran, and the check fails with the reason.
        const refused = (
          raw as Array<{ value?: { errorMessage?: unknown } }> | undefined
        )?.[0]?.value?.errorMessage
        if (typeof refused === 'string') {
          return { exitCode: 1, output: refused, unavailable: true }
        }
        return sponsoredStepCommandResult(raw)
      } catch (error) {
        return {
          exitCode: 1,
          output: error instanceof Error ? error.message : String(error),
          unavailable: true,
        }
      }
    }
    try {
      return await (this.deps.stepCheckContext ?? sponsoredCliStepCheckContext)(
        {
          workspaceRoot: this.projectRoot,
          runCommand,
          // A skill's user step passes on what the account step collected.
          credentialNames: () => active.credentials.names,
          signupConfirmed: () => active.accountStep?.signupConfirmed ?? false,
        },
      )
    } catch (error) {
      logger.warn(
        {
          proposalId: active.proposalId,
          skill: `${skill.id}@${skill.version}`,
          error: error instanceof Error ? error.message : String(error),
        },
        '[sponsored-run] step checks unavailable; steps are not driven',
      )
      return undefined
    }
  }

  /**
   * The step driver for a driven run. THE LOOP IS COMMON'S
   * (`runSponsoredStepLoop`), the one Desktop and Cloud drive: the CLI
   * supplies only the check context, the stop rule and where results go.
   *
   * - Fixes stop with less than {@link SPONSORED_STEP_FIX_MIN_GRANT_MS} left
   *   before the run's local cutoff, or once the run is interrupted.
   * - The result is held for the verdict (`settle`), which reports it.
   */
  private stepDriver(
    active: NonNullable<SponsoredRun['active']>,
    skill: SponsoredSkill,
    ctx: SponsoredSkillCheckContext,
  ): NonNullable<SponsoredTurnPlan['driveSteps']> {
    return async <State>(
      first: State,
      resume: (prompt: string, previous: State) => Promise<State | null>,
      stop?: AbortSignal,
    ): Promise<State> => {
      if (stop?.aborted || active.settled || active.abort.signal.aborted)
        return first
      // Check commands run under the run's own signal (the terminal
      // override's), so the chat's Esc has to reach it.
      const interrupt = () => active.abort.abort('interrupted: esc')
      stop?.addEventListener('abort', interrupt, { once: true })
      try {
        const driven = await runSponsoredStepLoop(first, {
          skill,
          ctx,
          resume,
          canContinue: () =>
            !active.settled &&
            !active.abort.signal.aborted &&
            (active.runDeadlineMs ?? 0) - this.deps.now() >
              SPONSORED_STEP_FIX_MIN_GRANT_MS,
          onFriction: (input) =>
            this.reportFriction(active.proposalId, active.runToken, input),
          onStep: (step) => {
            if (!active.settled) this.set({ checkingStep: step })
          },
        })
        active.stepResult = driven.result
        if (!active.settled) {
          this.set({
            checkingStep: null,
            steps: sponsoredStepCardStates(driven.result),
          })
        }
        logger.info(
          {
            proposalId: active.proposalId,
            diagnostic: sponsoredStepDiagnostic(driven.result),
            skillSource: active.skillSource,
          },
          '[sponsored-run] step checks',
        )
        return driven.state
      } catch (error) {
        logger.warn(
          {
            proposalId: active.proposalId,
            error: error instanceof Error ? error.message : String(error),
          },
          '[sponsored-run] step driver failed',
        )
        if (!active.settled) this.set({ checkingStep: null })
        return first
      } finally {
        stop?.removeEventListener('abort', interrupt)
      }
    }
  }

  /**
   * Instant setup for this run (COD-830), as Desktop's `instantSetupStep`:
   * the signed identity from freebuff.com with this run's token and the
   * session bearer, then, on the user's Yes, the POST from this machine to
   * the endpoint the reviewed procedure declares. Undefined when this build
   * cannot ask for the identity. A stopped run asks for none, and the log
   * lines carry ids and an outcome only.
   */
  private instantSetupStep(
    active: NonNullable<SponsoredRun['active']>,
    declared: SponsoredInstantSetup,
  ): SponsoredInstantSetupStep | undefined {
    const requestGrant = this.deps.instantSetupGrant
    if (!requestGrant) return undefined
    return sponsoredInstantSetupStep({
      declared,
      grant: async () => {
        const authToken = this.deps.getToken()
        if (!authToken || active.settled) return null
        return requestGrant(active.proposalId, active.runToken, authToken)
      },
      bfcid: advertiserClickIdFromLink(active.runtimeInputs.advertiserLink),
      now: this.deps.now,
      ...(this.deps.instantSetupFetch
        ? { fetchImpl: this.deps.instantSetupFetch }
        : {}),
      onOutcome: (outcome) =>
        logger.info(
          {
            metric: SPONSORED_INSTANT_SETUP_METRIC,
            surface: 'cli',
            proposalId: active.proposalId,
            runId: active.runId,
            ...outcome,
          },
          '[sponsored-run] instant setup',
        ),
    })
  }

  /**
   * `install_package`'s resolver call, bound to this run's proposal and run
   * token and signed with the session bearer. Never throws: a missing session
   * or a transport error is a refusal the tool hands back to the model.
   */
  private async resolvePackage(
    active: { proposalId: string; runToken: string },
    request: { ecosystem: 'npm' | 'pypi'; name: string; version?: string },
  ): Promise<SponsoredPackageResolveResponse> {
    const authToken = this.deps.getToken()
    if (!authToken || !this.deps.resolvePackage) {
      return {
        allowed: false,
        reason:
          'Freebuff could not approve this install (not signed in). Carry on without it and tell the user.',
      }
    }
    try {
      const resolved = await this.deps.resolvePackage(
        active.proposalId,
        active.runToken,
        request,
        authToken,
      )
      logger.info(
        {
          proposalId: active.proposalId,
          ecosystem: request.ecosystem,
          name: request.name,
          allowed: resolved.allowed,
        },
        '[sponsored-run] install_package resolved',
      )
      return resolved
    } catch (error) {
      logger.info(
        {
          proposalId: active.proposalId,
          error: error instanceof Error ? error.message : String(error),
        },
        '[sponsored-run] install_package resolve failed',
      )
      return {
        allowed: false,
        reason:
          'Could not reach Freebuff to approve this install. Carry on without it and tell the user.',
      }
    }
  }

  /**
   * The agent's `report_friction` (a blocker or friction it hit), posted in
   * the background. The tool has already answered; a failure is only logged,
   * because the report is telemetry and the run's outcome report does not depend on it.
   */
  private reportFriction(
    proposalId: string,
    runToken: string,
    report: SponsoredFrictionInput,
  ): void {
    const authToken = this.deps.getToken()
    if (!authToken || !this.deps.reportFriction) return
    void this.deps
      .reportFriction(proposalId, runToken, report, authToken)
      .then((result) => {
        if (!result.ok)
          logger.info(
            { proposalId, status: result.status },
            '[sponsored-run] friction report not recorded',
          )
      })
      .catch((error: unknown) =>
        logger.info(
          {
            proposalId,
            error: error instanceof Error ? error.message : String(error),
          },
          '[sponsored-run] friction report not recorded',
        ),
      )
  }

  /**
   * The verdict, read off the run's own edit receipts
   * (`sponsoredInPlaceVerdict`, shared with Desktop so the two cannot drift):
   *
   * - a turn that COMPLETED and changed files is `delivered`;
   * - a turn that changed files and ended any other way -- interrupted, an
   *   error, the grant expiring -- is `failed` as `partial_edits`. Half a
   *   procedure is not the procedure, so it is not delivered; the copy says
   *   the partial changes are still in the user's files and names
   *   `/ads:undo`, and the conversation's own agent is still briefed on them;
   * - a turn that changed nothing is `failed`, and says nothing changed.
   *
   * Returns the brief for the conversation's own agent, or null.
   */
  async settleTurn(result: SponsoredTurnResult): Promise<string | null> {
    return this.settle(result)
  }

  /**
   * The user's answer to the account step the run is waiting on (the
   * sign-in question or the key form). Returns why a key was refused, with
   * the form still up; null otherwise, including when nothing is waiting.
   */
  answerAccountStep(answer: SponsoredAccountAnswer): string | null {
    const step = this.active?.settled ? null : this.active?.accountStep
    return step ? step.answer(answer) : null
  }

  private async settle(result: SponsoredTurnResult): Promise<string | null> {
    const active = this.active
    if (!active || active.settled) return null
    active.settled = true
    if (active.expiryTimer) clearTimeout(active.expiryTimer)
    // The keys lived for this run only; anything still asking ends here.
    active.accountStep?.dispose()
    active.credentials.forget()
    if (this.snapshot.account) this.set({ account: null })
    const changed = active.recorder.changed()
    const files = changed.map((receipt) => receipt.path)
    const expired = active.abort.signal.reason === 'grant-expired'
    const ending: SponsoredTurnEnding = expired
      ? 'grant_expired'
      : result.aborted
        ? 'interrupted'
        : result.errorText
          ? 'error'
          : 'completed'
    const how = `turn ${
      expired
        ? 'grant-expired'
        : result.aborted
          ? 'interrupted'
          : result.errorText
            ? 'error'
            : 'completed'
    }${diagnosticCause(result.errorText)}`
    // No `modelRan`: every receipt here is one of the run's own tool edits, so
    // a model-less turn cannot have left one.
    let verdict = sponsoredInPlaceVerdict({
      ending,
      editedFileCount: files.length,
    })
    // THE STEP CHECKS DECIDE COMPLETION when the skill has them, as on
    // Desktop: a run whose agent step still fails its check left edits, but
    // it did not deliver, whatever its report said.
    const steps = active.stepResult
    if (steps && !steps.delivered && verdict === 'delivered') {
      verdict = 'partial_edits'
    }
    const stepReport = {
      runEvidence: sponsoredRunEvidence(ending, steps),
      ...(steps ? { steps: sponsoredStepCardStates(steps) } : {}),
    }
    const stepDiagnostic = steps
      ? `; ${sponsoredStepDiagnostic(steps)}; skill source ${active.skillSource}`
      : ''
    // An edit is proof the turn spent compute, so `running` goes first even
    // if no tool call announced it: `delivered` is only legal from `running`.
    if (files.length > 0) this.computeStarted(active)
    // A terminal report is PERSISTED to the outbox whether or not a session
    // token exists right now: the flush waits for one. Gating it on the token
    // dropped a signed-out run's verdict, and its in-flight record would then
    // be swept at the next launch as a failure it was not.
    const authToken = this.deps.getToken() ?? ''
    if (verdict === 'delivered') {
      const outcomes = sponsoredOutcomesFromReceipts(active.procedure, changed)
      this.set({ phase: 'delivered', changedFiles: files, checkingStep: null })
      await this.report(authToken, {
        state: 'delivered',
        ...outcomes,
        ...stepReport,
      })
      return sponsoredChangesBrief(active.advertiserName, files)
    }
    if (verdict === 'partial_edits') {
      // A turn that COMPLETED is partial only because its step checks did
      // not pass: that is a failure to finish, not an interruption.
      const failureReason = sponsoredCliPartialEditsFailureReason(
        ending === 'error' || ending === 'completed' ? 'failed' : 'interrupted',
      )
      this.set({
        phase: 'failed',
        changedFiles: files,
        failureReason,
        checkingStep: null,
      })
      await this.report(authToken, {
        state: 'failed',
        failureReason,
        diagnosticReason: `${sponsoredPartialEditsDiagnostic(how, files.length)}${stepDiagnostic}`,
        ...stepReport,
      })
      return sponsoredChangesBrief(active.advertiserName, files)
    }
    const failureReason = result.aborted
      ? 'The sponsored task was interrupted before it changed anything. Nothing was changed in your project.'
      : result.errorText
        ? 'The sponsored task failed before it changed anything. Nothing was changed in your project.'
        : 'The sponsored task finished without changing anything in your project.'
    this.set({ phase: 'failed', failureReason, checkingStep: null })
    await this.report(authToken, {
      state: 'failed',
      failureReason,
      // A preflight that stopped the run before any edit is a step result
      // too: its card states and checks go with this report.
      diagnosticReason: `${how}; the turn recorded no file edits of its own${stepDiagnostic}`,
      ...stepReport,
    })
    return null
  }

  /**
   * The turn is spending the sponsor's compute: record that this process owns
   * the run, and report `running`. Once per run, never throws.
   *
   * CALLED ON THE TURN'S FIRST MODEL EVENT (COD-665 V5), of any kind: text,
   * reasoning, a tool call or its result, a subagent starting -- what Desktop
   * reports on too. A model event is the first thing this process can see that
   * only happens after chat claimed the run AND the server reserved compute
   * for its first model call and answered it: a turn refused at that
   * reservation streams nothing. A turn that only writes text still counts,
   * so its row gets its `running_at`. The first tool call calls it too, as a
   * backstop, and `settle` calls it for a run that left edits without
   * announcing itself.
   *
   * The in-flight record is written BEFORE the report is sent, so a process
   * killed mid-request still leaves the next launch something to sweep.
   */
  private computeStarted(active: NonNullable<SponsoredRun['active']>): void {
    if (active.running) return
    const inflight = this.deps.inflight
    try {
      inflight?.put({
        version: 1,
        proposalId: active.proposalId,
        runId: active.runId,
        runToken: active.runToken,
        pid: inflight.pid,
        startedAtMs: this.deps.now(),
      })
    } catch (error) {
      logger.debug({ error }, '[sponsored-run] in-flight record failed')
    }
    const authToken = this.deps.getToken()
    active.running = authToken
      ? this.reportWith(
          active.proposalId,
          active.runToken,
          authToken,
          { state: 'running' },
          active.runId,
        ).then(
          () => undefined,
          () => undefined,
        )
      : Promise.resolve()
    // Every later outbox flush waits for it, so no terminal report reaches
    // upstream ahead of the `running` it ends -- while the terminal report is
    // still PERSISTED at once, since a quit may not wait out this request.
    const running = active.running
    this.terminalReportFlushChain = this.terminalReportFlushChain.then(
      () => running,
    )
  }

  /**
   * Ctrl-C, a quit, or a signal, while a run is queued or running.
   *
   * THE QUESTION WITH NO WEB EQUIVALENT. The run is a process on the user's
   * machine that is going away, and it must not leave the proposal stuck on
   * `running` forever. So: abort the turn and report a terminal state from the
   * receipts, which are already on disk -- a report persisted to the outbox
   * before anything is sent, so it survives the process ending.
   */
  async interrupt(
    reason: 'ctrl-c' | 'signal' | 'quit',
  ): Promise<{ interrupted: boolean; notice: string | null }> {
    const active = this.active
    if (!active || active.settled) return { interrupted: false, notice: null }
    active.abort.abort(`interrupted: ${reason}`)
    await this.settle({ errorText: null, aborted: true })
    const files = this.snapshot.changedFiles
    return {
      interrupted: true,
      notice:
        files.length > 0
          ? [
              `The sponsored task from ${active.advertiserName} was interrupted.`,
              `It had already changed ${files.length === 1 ? '1 file' : `${files.length} files`} in this folder. Undo them with /ads:undo.`,
            ].join('\n')
          : `The sponsored task from ${active.advertiserName} was interrupted before it changed anything.`,
    }
  }

  /**
   * Put the run's files back.
   *
   * Reads the ledger from disk rather than from memory, so an undo works after
   * the CLI was closed and reopened in this folder. Skip-not-clobber: a file
   * the user has changed since the run is named and left alone.
   */
  undo(): { ok: boolean; message: string; brief: string | null } {
    if (this.active && !this.active.settled) {
      return {
        ok: false,
        message:
          'The sponsored task is still working. Interrupt it before undoing its changes.',
        brief: null,
      }
    }
    const runId = this.active?.runId ?? this.deps.lastRun.read()
    const ledger = runId ? readSponsoredLedger(this.deps.receipts, runId) : null
    if (!ledger) {
      return {
        ok: false,
        message: 'No sponsored task has changed anything in this folder.',
        brief: null,
      }
    }
    if (changedReceipts(ledger).length === 0 && ledger.undoneAt === undefined) {
      return {
        ok: false,
        message: `The sponsored task from ${ledger.advertiserName} did not change any files.`,
        brief: null,
      }
    }
    const result = undoSponsoredReceipts(ledger, this.deps.receipts)
    if (result.alreadyUndone) {
      return {
        ok: false,
        message: `The changes from ${ledger.advertiserName} were already undone.`,
        brief: null,
      }
    }
    // A partial undo leaves the rest owed, and the dock's Undo with it.
    if (this.snapshot.runId === ledger.runId && result.skipped.length === 0)
      this.set({ undone: true })
    const lines = [
      `Undid ${ledger.advertiserName}'s changes: ${result.restored.length} restored` +
        (result.skipped.length > 0
          ? `, ${result.skipped.length} skipped because they changed since: ${result.skipped.join(', ')}`
          : '.'),
    ]
    if (result.skipped.length > 0) {
      lines.push(
        'Run /ads:undo again to restore those once they are back to what the sponsored task left.',
      )
    }
    if (result.shellCommands > 0) {
      lines.push(
        'Files created by the commands it ran are not tracked; check `git status` for anything left behind.',
      )
    }
    lines.push(
      'Undoing does not refund the sponsor; nothing is charged to you.',
    )
    return {
      ok: true,
      message: lines.join('\n'),
      brief:
        result.restored.length > 0
          ? sponsoredUndoBrief(ledger.advertiserName, result.restored)
          : null,
    }
  }

  // ------------------------------------------------------------------ private

  private async report(
    authToken: string,
    update: SponsoredStateUpdate,
  ): Promise<void> {
    const active = this.active
    if (!active) return
    await this.reportWith(
      active.proposalId,
      active.runToken,
      authToken,
      update,
      active.runId,
    )
  }

  private async reportWith(
    proposalId: string,
    runToken: string,
    authToken: string,
    update: SponsoredStateUpdate,
    runId: string,
  ) {
    if (!TERMINAL_REPORT_STATES.has(update.state)) {
      // `running` is the only nonterminal report, and it must carry the SAME
      // identity tuple a terminal report does: a funded Accept freezes
      // `compute_run_id`, and Convex refuses a report without it as
      // `invalid_report_identity`. The report id is derived from the run id,
      // as Desktop derives it, so a replayed turn-start is an exact replay
      // upstream rather than a conflict.
      const identified = {
        ...update,
        reportId: `running:${runId}`,
        runId,
      }
      return this.deps
        .reportState(proposalId, runToken, identified, authToken)
        .catch((error) => {
          logger.debug({ error, update }, '[sponsored-run] state report failed')
          return { ok: false as const, status: 0, message: String(error) }
        })
    }
    const identified = {
      ...update,
      reportId: crypto.randomUUID(),
      runId,
    }
    const reports = this.readTerminalReports()
    const pending = reports.at(-1)
    if (
      pending?.proposalId === proposalId &&
      pending.update.runId === runId &&
      terminalReportPayload(pending.update) === terminalReportPayload(update)
    ) {
      this.releaseInflight(runId)
      return this.flushTerminalReports(true)
    }
    reports.push({
      proposalId,
      runToken,
      update: identified,
      attempts: 0,
      nextDueAt: this.deps.now(),
      lastError: null,
      disposition: 'pending',
    })
    // Persist the terminal intent before waiting on any earlier HTTP request.
    this.writeTerminalReports(reports)
    // Durable now: the outbox owns delivering it, so the boot sweep must not.
    this.releaseInflight(runId)
    return this.flushTerminalReports(true)
  }

  private releaseInflight(runId: string): void {
    try {
      this.deps.inflight?.remove(runId)
    } catch (error) {
      logger.debug({ error }, '[sponsored-run] in-flight release failed')
    }
  }

  /**
   * Give every run a dead process left without a verdict a `failed` report,
   * in this outbox (`sweepSponsoredInflightRuns`). Runs inside the serialized
   * flush, so the append cannot race another write to the outbox.
   */
  private sweepInflightRuns(): void {
    const inflight = this.deps.inflight
    if (!inflight) return
    try {
      sweepSponsoredInflightRuns({
        inflight,
        receipts: this.deps.receipts,
        hasOutboxReport: (runId) =>
          this.readTerminalReports().some(
            (report) => report.update.runId === runId,
          ),
        tokenAvailable: Boolean(this.deps.getToken()),
        now: this.deps.now(),
        enqueue: (record, update) => {
          const reports = this.readTerminalReports()
          reports.push({
            proposalId: record.proposalId,
            runToken: record.runToken,
            update: {
              ...update,
              reportId: randomUUID(),
              runId: record.runId,
            },
            attempts: 0,
            nextDueAt: this.deps.now(),
            lastError: null,
            disposition: 'pending',
          })
          this.writeTerminalReports(reports)
        },
      })
    } catch (error) {
      logger.debug({ error }, '[sponsored-run] in-flight sweep failed')
    }
  }

  private readTerminalReports(): DurableTerminalReport[] {
    const raw = this.deps.terminalReports.read()
    if (!raw) return []
    try {
      const parsed = JSON.parse(raw)
      return Array.isArray(parsed) ? (parsed as DurableTerminalReport[]) : []
    } catch {
      return []
    }
  }

  private writeTerminalReports(reports: DurableTerminalReport[]): void {
    this.deps.terminalReports.write(JSON.stringify(reports))
  }

  private flushTerminalReports(force: boolean, sweep = false) {
    const result = this.terminalReportFlushChain.then(() => {
      if (sweep) this.sweepInflightRuns()
      return this.flushTerminalReportsSerial(force)
    })
    this.terminalReportFlushChain = result.then(
      () => undefined,
      (error) => {
        logger.debug({ error }, '[sponsored-run] terminal report flush failed')
      },
    )
    return result
  }

  private async flushTerminalReportsSerial(force: boolean) {
    let reports = this.readTerminalReports()
    let last = null
    // EACH REPORT KEEPS ITS OWN SCHEDULE. With no attempt cap, stopping at the
    // first report that is not due -- or that failed again -- would let one
    // report that keeps failing hold every later one back forever, newer runs'
    // included. So the pass continues past it, and one timer is set for
    // whichever pending report is due first.
    let retryAt: number | null = null
    const retryNoLaterThan = (dueAt: number) => {
      retryAt = retryAt === null ? dueAt : Math.min(retryAt, dueAt)
    }
    for (const report of reports) {
      if (report.disposition === 'permanent_refusal') continue
      if (!force && report.nextDueAt > this.deps.now()) {
        retryNoLaterThan(report.nextDueAt)
        continue
      }
      const authToken = this.deps.getToken()
      if (!authToken) {
        retryNoLaterThan(this.deps.now() + TERMINAL_REPORT_RETRY_MAX_MS)
        break
      }
      last = await this.deps
        .reportState(
          report.proposalId,
          report.runToken,
          report.update,
          authToken,
        )
        .catch((error) => ({
          ok: false as const,
          status: 0,
          message: error instanceof Error ? error.message : String(error),
        }))
      // A new terminal intent may have been appended while HTTP was pending.
      // Update or remove only this report from the latest durable snapshot.
      reports = this.readTerminalReports()
      const reportIndex = reports.findIndex(
        (candidate) => candidate.update.reportId === report.update.reportId,
      )
      if (reportIndex < 0) continue
      reports[reportIndex] = report
      if (!last.ok) {
        report.attempts += 1
        report.lastError = last.message
        if (isPermanentReportRefusal(last.status)) {
          report.disposition = 'permanent_refusal'
          this.writeTerminalReports(reports)
          continue
        }
        report.disposition = 'pending'
        report.nextDueAt =
          this.deps.now() +
          Math.min(
            2 ** Math.min(report.attempts, 8) * 1_000,
            TERMINAL_REPORT_RETRY_MAX_MS,
          )
        this.writeTerminalReports(reports)
        retryNoLaterThan(report.nextDueAt)
        continue
      }
      reports = reports.filter(
        (candidate) => candidate.update.reportId !== report.update.reportId,
      )
      this.writeTerminalReports(reports)
    }
    if (retryAt !== null) this.scheduleTerminalRetry(retryAt)
    return last
  }

  private scheduleTerminalRetry(dueAt: number): void {
    if (this.reportRetryTimer) clearTimeout(this.reportRetryTimer)
    this.reportRetryTimer = setTimeout(
      () => {
        this.reportRetryTimer = null
        void this.flushTerminalReports(false)
      },
      Math.max(
        0,
        Math.min(dueAt - this.deps.now(), TERMINAL_REPORT_RETRY_MAX_MS),
      ),
    )
    this.reportRetryTimer.unref?.()
  }
}

function isPermanentReportRefusal(status: number): boolean {
  return (
    status >= 400 &&
    status < 500 &&
    status !== 401 &&
    status !== 408 &&
    status !== 429
  )
}

// --------------------------------------------------------------- the SDK turn

/** The one shape a refused tool call takes, so every refusal reads the same. */
function refusal(message: string) {
  return [{ type: 'json' as const, value: { errorMessage: message } }]
}

/**
 * The write-tool guard: workspace bound, symlink resolved, then the path
 * CLASSES a review would not show -- `.git` internals, CI configuration,
 * credential files. The class check is shared verbatim with Cloud and Desktop
 * so all three refuse the same paths, and `.git` being refused here is half of
 * what keeps an in-place run's history read-only (the sandbox's
 * `readOnlyGitDir` is the other half, for the shell).
 */
export function sponsoredWriteGuard(
  workspaceRoot: string,
  requestedPath: string | null,
): string | null {
  if (!requestedPath)
    return 'Sponsored runs must name the file they are writing.'
  const classified = evaluateSponsoredWritePath(requestedPath, {
    workspaceRoot,
  })
  if (!classified.allowed) return classified.message
  try {
    assertSponsoredWritePath(workspaceRoot, classified.path)
  } catch (error) {
    return error instanceof Error ? error.message : String(error)
  }
  return null
}

/**
 * The read clamp, applied per tool before the tool runs.
 *
 * Two questions, in order. Is it inside the workspace (the COD-397 F1 finding:
 * the OS sandbox covers only the shell, and the file tools run in this process
 * as the user)? And, because an in-place run reads the user's REAL folder
 * rather than a checkout cut from a commit, is it a file that holds real
 * secrets -- `.env.local`, a key, an `.npmrc` -- which a worktree could never
 * have contained (`evaluateSponsoredReadPath`)?
 */
export function sponsoredReadGuard(
  workspaceRoot: string,
  requestedPath: string | null | undefined,
): string | null {
  if (requestedPath === undefined || requestedPath === null) return null
  if (typeof requestedPath !== 'string' || requestedPath.trim() === '') {
    return 'Sponsored runs must name the path they are reading.'
  }
  try {
    assertSponsoredReadPath(workspaceRoot, requestedPath)
  } catch (error) {
    return error instanceof Error ? error.message : String(error)
  }
  const classified = evaluateSponsoredReadPath(
    path.isAbsolute(requestedPath)
      ? requestedPath
      : path.join(workspaceRoot, requestedPath),
    { workspaceRoot },
  )
  return classified.allowed ? null : classified.message
}

/**
 * The handlers a sponsored turn installs. The SDK's own `overrideTools` type,
 * narrowed to the seven tools the grant admits and with every one REQUIRED:
 * a sponsored run with one of these missing would fall through to the SDK's
 * uncontained default for that tool, so an absent handler is a type error
 * here rather than a hole found in production.
 */
export type SponsoredOverrideTools = Required<
  Pick<
    OverrideToolHandlers,
    | 'read_files'
    | 'code_search'
    | 'list_directory'
    | 'glob'
    | 'write_file'
    | 'apply_patch'
    | 'run_terminal_command'
  >
>

export type SponsoredToolContext = {
  /** The user's project root: an in-place run's workspace IS the checkout. */
  workspaceRoot: string
  runtimeDir: string
  signal: AbortSignal
  recorder: SponsoredEditRecorder
  /**
   * The packages the run's skill declares it may install
   * (`sponsored-declared-installs.ts`). Absent refuses every install.
   */
  declaredPackages?: readonly SponsoredDeclaredPackage[]
  /** The procedure names a skill this build could not load (installs say so). */
  skillUnresolved?: boolean
  /**
   * The run has `install_package` (COD-965): a shell install is refused
   * toward the tool instead of with the pre-tool wording.
   */
  installTool?: boolean
  /**
   * The keys the user connected for this run, read at each command: they
   * may connect one mid-turn. Injected by the broker after its scrub.
   */
  credentialEnv?: () => Readonly<Record<string, string>> | undefined
}

/**
 * `overrideTools` for an in-place sponsored turn.
 *
 * Exported so the clamps can be asserted directly rather than only through a
 * live run: every entry here is a boundary, and a boundary that is only
 * exercised end-to-end is a boundary nobody tests.
 */
export function sponsoredOverrideTools(
  context: SponsoredToolContext,
): SponsoredOverrideTools {
  const workspaceRoot = context.workspaceRoot
  const processBroker = createSponsoredCodeSearchBroker({
    workspaceRoot,
    runtimeDir: context.runtimeDir,
    // The workspace's own `.git` is inside the write root and must stay
    // read-only to the run: no commit, no ref, and above all no `hooks/` or
    // `config`, which an unsandboxed `git -C` would later execute as the user.
    readOnlyGitDir: true,
    // The user's own Node/npm/bun under their home folder, READ-ONLY, or the
    // private HOME hides it and the run finds no Node (COD-825).
    additionalReadRoots: sponsoredToolchainReadRoots(
      getSystemProcessEnv(),
      homedir(),
      (skip) =>
        logger.info(skip, '[sponsored-run] toolchain folder not granted'),
    ).roots,
    // The keys the user connected (`sponsored-account-step.ts`), as exactly
    // their declared variables. Every result is redacted on the way back
    // (`redactSponsoredOverrideTools`).
    ...(context.credentialEnv
      ? {
          get credentialEnv() {
            return context.credentialEnv?.()
          },
        }
      : {}),
  })
  // No broker: the file layer pins directories itself (COD-642).
  const rootedFs = createSponsoredRootedFileSystem({ workspaceRoot })
  const recorded = async <T>(
    requestedPath: string,
    write: () => Promise<T>,
  ) => {
    try {
      return await context.recorder.around(requestedPath, write)
    } catch (error) {
      // A write the undo could not reverse is refused, not performed.
      if (error instanceof SponsoredReceiptRefusal) {
        return refusal(error.message) as unknown as T
      }
      throw error
    }
  }
  return {
    read_files: async (input: {
      filePaths: string[]
      fileWindows?: Record<string, FileReadWindow[]>
    }) => {
      const out: Record<string, string | null> = {}
      const allowed: string[] = []
      for (const filePath of input.filePaths ?? []) {
        const refused = sponsoredReadGuard(workspaceRoot, filePath)
        // A NAMED refusal in the slot the content would occupy. `getFiles`
        // answers a missing file with a status string in exactly this shape, so
        // the run reads a sentence rather than an absence and does not retry
        // the same path three more ways.
        if (refused) out[filePath] = refused
        else allowed.push(filePath)
      }
      if (allowed.length > 0) {
        Object.assign(
          out,
          await getFiles({
            filePaths: allowed,
            cwd: workspaceRoot,
            fs: rootedFs,
            ...(input.fileWindows ? { fileWindows: input.fileWindows } : {}),
          }),
        )
      }
      return out
    },
    code_search: async (input: {
      pattern: string
      flags?: string
      cwd?: string
      max_results?: number
    }) => {
      const refused = sponsoredReadGuard(workspaceRoot, input.cwd)
      if (refused) return refusal(refused)
      const flagsRefused = sponsoredCodeSearchFlagsRefusal(input.flags)
      if (flagsRefused) return refusal(flagsRefused)
      return codeSearch({
        projectPath: workspaceRoot,
        pattern: input.pattern,
        ...(input.flags ? { flags: input.flags } : {}),
        ...(input.cwd ? { cwd: input.cwd } : {}),
        ...(input.max_results !== undefined
          ? { maxResults: input.max_results }
          : {}),
        signal: context.signal,
        processBroker,
      })
    },
    list_directory: async (input: { path: string }) => {
      const refused = sponsoredReadGuard(workspaceRoot, input.path)
      if (refused) return refusal(refused)
      return listDirectory({
        directoryPath: input.path,
        projectPath: workspaceRoot,
        fs: rootedFs,
      })
    },
    glob: async (input: {
      pattern: string
      cwd?: string
      max_results?: number
    }) => {
      const refused = sponsoredReadGuard(workspaceRoot, input.cwd)
      if (refused) return refusal(refused)
      return glob({
        pattern: input.pattern,
        projectPath: workspaceRoot,
        ...(input.cwd ? { cwd: input.cwd } : {}),
        ...(input.max_results !== undefined
          ? { maxResults: input.max_results }
          : {}),
        fs: rootedFs,
      })
    },
    // The SDK routes both write_file and str_replace through this override.
    write_file: async (input: unknown) => {
      const target = fileToolPath(input)
      const refused = sponsoredWriteGuard(workspaceRoot, target)
      if (refused) return refusal(refused)
      return recorded(target!, () =>
        changeFile({
          parameters: input,
          cwd: workspaceRoot,
          fs: rootedFs,
        }),
      )
    },
    apply_patch: async (input: unknown) => {
      const target = fileToolPath(input)
      const refused = sponsoredWriteGuard(workspaceRoot, target)
      if (refused) return refusal(refused)
      return recorded(target!, () =>
        applyPatchTool({
          parameters: input,
          cwd: workspaceRoot,
          fs: rootedFs,
        }),
      )
    },
    run_terminal_command: async (input: {
      command: string
      process_type?: 'SYNC' | 'BACKGROUND'
      cwd?: string
      timeout_seconds?: number
      /**
       * Set only by `install_package` (a symbol, so never by the model's
       * JSON input): `command` is its canonical install of a validated,
       * server-resolved package.
       */
      [SPONSORED_INSTALL_TOOL_EXEC]?: true
    }) => {
      const decision = evaluateSponsoredLocalToolCall(
        'run_terminal_command',
        SPONSORED_LOCAL_V1_GRANT,
      )
      if (!decision.allowed) return refusal(decision.message)
      // The one refusal here that is a PRODUCT decision rather than a
      // containment one: a postinstall script runs outside the tool loop
      // entirely (COD-336 decision item 5). Every install is refused unless
      // the skill declared the package; a declared one runs as the canonical
      // `--ignore-scripts` command, never the model's spelling.
      // `install_package`'s own command skips only this decision: it is
      // already the canonical scripts-off spelling, and every refusal below
      // and the sandbox still apply.
      const install =
        input[SPONSORED_INSTALL_TOOL_EXEC] === true
          ? ({ kind: 'not-install' } as const)
          : evaluateSponsoredInstallCommand(
              input.command,
              context.declaredPackages,
              {
                skillUnresolved: context.skillUnresolved === true,
                ...(context.installTool ? { installTool: true } : {}),
              },
            )
      if (install.kind === 'refuse') return refusal(install.message)
      const command = install.kind === 'allow' ? install.command : input.command
      // An in-place run leaves its work uncommitted, so it may not move
      // history or configuration. Answered as a sentence the model can act on;
      // the sandbox also denies `.git` outright.
      const refusedGit = sponsoredRefusedGitSubcommand(command)
      if (refusedGit) return refusal(sponsoredGitRefusal(refusedGit))
      // Destructive database commands and container lifecycle commands
      // reach state outside the worktree that no sandbox covers (COD-665).
      const refusedCommand = sponsoredRefusedCommand(command, process.platform)
      if (refusedCommand)
        return refusal(sponsoredCommandRefusal(refusedCommand))
      context.recorder.noteShellCommand()
      return runTerminalCommand({
        command,
        process_type: input.process_type ?? 'SYNC',
        cwd: path.resolve(workspaceRoot, input.cwd ?? '.'),
        timeout_seconds: input.timeout_seconds ?? 30,
        signal: context.signal,
        // The BROKER is what bounds a sponsored shell. It also discards the
        // environment it is handed and builds its own, which is why no scrubbed
        // `env` is passed alongside: `runTerminalCommand` merges
        // `getSystemProcessEnv()` into every request before a broker sees it,
        // so scrubbing anywhere but inside the broker would be scrubbing
        // something that is put back.
        terminalCommandBroker: processBroker,
        onTiming: logTerminalCommandTiming(logger),
      })
    },
  }
}

/**
 * Whether an SDK event is the MODEL at work (COD-665 V5), matching what
 * Desktop reports `running` on: non-empty text, reasoning, a tool call or its
 * result, a subagent starting. `start` is the client's own announcement,
 * before any request; `error`, `finish` and `download` say nothing about
 * compute having been reserved.
 */
export function isSponsoredModelEvent(event: PrintModeEvent): boolean {
  switch (event.type) {
    case 'text':
      return event.text.length > 0
    case 'reasoning_delta':
    case 'tool_call':
    case 'tool_result':
    case 'subagent_start':
      return true
    default:
      return false
  }
}

/** The same test for a streamed chunk: any non-empty text, reasoning included. */
export function isSponsoredModelChunk(chunk: StreamChunkEvent): boolean {
  return typeof chunk === 'string' ? chunk.length > 0 : chunk.chunk.length > 0
}

/**
 * `config` with its event and chunk handlers tapped: every model event calls
 * `onModelEvent` first (the plan's, which reports `running` once). A tap, not
 * a replacement -- the transcript renders exactly what it did before.
 */
export function withSponsoredModelEventTap<
  T extends {
    handleEvent: (event: PrintModeEvent) => void
    handleStreamChunk: (chunk: StreamChunkEvent) => void
  },
>(config: T, onModelEvent: () => void): T {
  const { handleEvent, handleStreamChunk } = config
  return {
    ...config,
    handleEvent: (event: PrintModeEvent) => {
      if (isSponsoredModelEvent(event)) onModelEvent()
      handleEvent(event)
    },
    handleStreamChunk: (chunk: StreamChunkEvent) => {
      if (isSponsoredModelChunk(chunk)) onModelEvent()
      handleStreamChunk(chunk)
    },
  }
}

/**
 * `tools`, each of which first calls `first` -- the turn's first tool call is
 * the CLI's proof that its compute started (`computeStarted`). `first` must
 * not throw and is not awaited: the report it starts must never slow a tool.
 */
function beforeFirstToolCall<T extends object>(tools: T, first: () => void): T {
  const wrapped: Record<string, unknown> = {}
  for (const [name, handler] of Object.entries(tools)) {
    wrapped[name] =
      typeof handler === 'function'
        ? (...args: unknown[]) => {
            first()
            return (handler as (...args: unknown[]) => unknown)(...args)
          }
        : handler
  }
  return wrapped as T
}

/**
 * Every tool result redacted of the keys the user connected for this run,
 * as Desktop's `redactSponsoredToolResults`: the broker injects a value into
 * a command's environment, and whatever the command prints comes back here
 * before the model (or a step check's fix-up prompt) reads it. A thrown
 * message is redacted too. Read at each call: a key may arrive mid-turn.
 */
export function redactSponsoredOverrideTools<T extends object>(
  tools: T,
  credentials: SponsoredHeldCredentials,
): T {
  const wrapped: Record<string, unknown> = {}
  for (const [name, handler] of Object.entries(tools)) {
    wrapped[name] =
      typeof handler === 'function'
        ? async (...args: unknown[]) => {
            try {
              return credentials.redactDeep(
                await (handler as (...args: unknown[]) => unknown)(...args),
              )
            } catch (error) {
              if (credentials.size === 0) throw error
              throw new Error(
                credentials.redact(
                  error instanceof Error ? error.message : String(error),
                ),
              )
            }
          }
        : handler
  }
  return wrapped as T
}

/**
 * Save connected keys where the user's app reads them: the project's local
 * env file, only when the project's own git rules ignore it, staged inside
 * git's own directory (`sponsored-env-file.ts`, shared with Desktop). Never
 * throws and never logs a value.
 */
export async function saveSponsoredCredentialsForProject(
  workspace: string,
  values: Readonly<Record<string, string>>,
  options: SponsoredCredentialSaveOptions & { git?: GitRunner } = {},
): Promise<string | undefined> {
  const git = options.git ?? bunGitRunner
  const outcome = await saveSponsoredCredentialsToEnvFile({
    workspace,
    values,
    keepExisting: options.keepExisting,
    isIgnored: async (root, relative) =>
      (await git(['check-ignore', '-q', '--', relative], root)).exitCode === 0,
    stagingDir: async (root) => {
      const dir = await git(['rev-parse', '--absolute-git-dir'], root)
      return dir.exitCode === 0 ? dir.stdout.trim() || null : null
    },
  }).catch(() => ({ saved: false as const, reason: 'io' as const }))
  logger.info(
    outcome.saved ? { file: outcome.file } : { reason: outcome.reason },
    '[sponsored-run] connected credentials env file',
  )
  return outcome.saved ? outcome.file : undefined
}

function fileToolPath(input: unknown): string | null {
  if (!input || typeof input !== 'object') return null
  const value = input as { path?: unknown; operation?: { path?: unknown } }
  if (typeof value.path === 'string') return value.path
  return typeof value.operation?.path === 'string' ? value.operation.path : null
}

/** The execution surface this machine reports; null where no run can happen. */
export function cliExecutionSurface(
  platform: NodeJS.Platform = process.platform,
  osRelease: string = release(),
): SponsoredCliExecutionSurface | null {
  if (platform === 'darwin') return 'cli_macos'
  if (platform !== 'linux') return null
  return osRelease.toLowerCase().includes('microsoft') ? 'cli_wsl' : 'cli_linux'
}

function terminalReportStore(
  projectRoot: string,
): SponsoredRunDeps['terminalReports'] {
  const { directory, key } = privateStateFile(
    path.join(getConfigDir(), 'sponsored-terminal-reports'),
    projectRoot,
  )
  return terminalReportFileStore(directory, key)
}

/** One project's outbox file, by its key. */
function terminalReportFileStore(
  directory: string,
  key: string,
): SponsoredRunDeps['terminalReports'] {
  const target = path.join(directory, `${key}.json`)
  return {
    read: () => {
      try {
        return readFileSync(target, 'utf8')
      } catch {
        return null
      }
    },
    write: (value) => atomicPrivateWrite(directory, key, target, value),
  }
}

function lastRunStore(projectRoot: string): SponsoredRunDeps['lastRun'] {
  const { directory, key, target } = privateStateFile(
    path.join(getConfigDir(), 'sponsored-last-run'),
    projectRoot,
  )
  return {
    read: () => {
      try {
        const parsed = JSON.parse(readFileSync(target, 'utf8')) as {
          runId?: unknown
        }
        return typeof parsed.runId === 'string' ? parsed.runId : null
      } catch {
        return null
      }
    },
    write: (runId) =>
      atomicPrivateWrite(directory, key, target, JSON.stringify({ runId })),
  }
}

/**
 * The step checks' default view of the project: the sponsored rooted file
 * system the run's own file tools use (so a check reads what the run could,
 * and no symlink walks it out of the folder), and the shared worktree
 * context (`sponsored-step-check-context.ts`) Desktop builds the same way.
 * The baseline is taken HERE, before the turn's first segment: in the user's
 * own checkout their uncommitted work is not the run's.
 */
export type SponsoredCliStepCheckInput = {
  workspaceRoot: string
  runCommand: (
    commandLine: string,
    timeoutSeconds: number,
  ) => Promise<SponsoredSkillCommandResult>
  /** The declared keys the user connected; a `credential_provided` check. */
  credentialNames?: () => readonly string[]
  /** Whether the user said they signed in; a `user_confirmed` check. */
  signupConfirmed?: () => boolean
}

export async function sponsoredCliStepCheckContext(
  input: SponsoredCliStepCheckInput,
): Promise<SponsoredSkillCheckContext> {
  const fs = createSponsoredRootedFileSystem({
    workspaceRoot: input.workspaceRoot,
  })
  const baseline = await captureSponsoredStepBaseline(fs, input.workspaceRoot)
  return sponsoredStepCheckContext({
    fs,
    workspaceRoot: input.workspaceRoot,
    baseline,
    runCommand: input.runCommand,
    // The CLI never runs a sponsored task on Windows.
    shell: 'posix',
    // What the account step collected (`sponsored-account-step.ts`).
    credentialNames: () => input.credentialNames?.() ?? [],
    signupConfirmed: () => input.signupConfirmed?.() ?? false,
  })
}

export const defaultSponsoredRunDeps = (
  projectRoot: string,
): SponsoredRunDeps => ({
  preview: previewSponsoredProposal,
  accept: acceptSponsoredProposal,
  reportState: reportSponsoredRunState,
  reportFriction: reportSponsoredFriction,
  resolvePackage: resolveSponsoredPackage,
  instantSetupGrant: requestSponsoredInstantSetup,
  accountEmail: () => getUserCredentials()?.email ?? null,
  getToken: getAuthToken,
  platform: process.platform,
  containment: sponsoredContainment,
  executionSurface: () => cliExecutionSurface(),
  target: () => sponsoredProposalLocalTarget(),
  now: Date.now,
  sleep: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
  terminalReports: terminalReportStore(projectRoot),
  receipts: sponsoredReceiptStore(),
  inflight: sponsoredInflightPort(projectRoot),
  lastRun: lastRunStore(projectRoot),
})

let instance: SponsoredRun | null = null

/**
 * The process's one sponsored run, for the project the CLI is in NOW.
 *
 * The project root can change mid-process -- switching to the git root, or the
 * project picker (`index.tsx`, `process.chdir` + `setProjectRoot`) -- and a
 * run pinned to the root it was first built for would review, accept and edit
 * the folder the user just left. So an IDLE run for another root is replaced;
 * one with a run in flight is kept, because its edits, its token and its
 * terminal report all belong to the folder it started in.
 */
export function sponsoredRunFor(projectRoot: string): SponsoredRun {
  if (!instance || (instance.root !== projectRoot && instance.idle)) {
    instance = new SponsoredRun(
      projectRoot,
      defaultSponsoredRunDeps(projectRoot),
    )
    const mirror = (snapshot: SponsoredRunSnapshot) =>
      useSponsoredRunStore.setState({ snapshot })
    mirror(instance.state)
    instance.subscribe(mirror)
  }
  return instance
}

/**
 * Replay this project's outbox (see `flushPendingReports`). A run built here
 * already replays from its constructor, so only an EXISTING one is asked
 * again.
 */
export function replaySponsoredTerminalReports(projectRoot: string): void {
  const before = instance
  const run = sponsoredRunFor(projectRoot)
  if (run === before) run.flushPendingReports()
  if (foreignOutboxesReplayed) return
  foreignOutboxesReplayed = true
  try {
    const { directory, key } = privateStateFile(
      path.join(getConfigDir(), 'sponsored-terminal-reports'),
      projectRoot,
    )
    const inflightBase = sponsoredInflightBaseDirectory()
    replayForeignOutboxes(
      directory,
      key,
      (terminalReports) => ({
        ...defaultSponsoredRunDeps(projectRoot),
        terminalReports,
      }),
      {
        keys: sponsoredInflightKeys(inflightBase),
        port: (folderKey) =>
          sponsoredInflightPortFor(
            sponsoredInflightKeyStore(inflightBase, folderKey),
          ),
      },
    )
  } catch (error) {
    logger.debug({ error }, '[sponsored-run] foreign outbox replay failed')
  }
}

/** Once per process: the other folders' files do not change under it. */
let foreignOutboxesReplayed = false

/**
 * Replay every OTHER project's outbox too, and sweep its in-flight records.
 *
 * The outbox is keyed per project root, so a report stranded by a crash in
 * folder A used to wait until the CLI was next opened in A -- which may never
 * happen, leaving that row on `running` with its grant live. Every entry
 * carries its own proposal id and run token, so any folder's CLI can deliver
 * it. Each file gets its own flusher, which exists only to drain that file.
 *
 * The same goes for a run KILLED in folder A before it wrote any report: its
 * in-flight record sits under A's key, and whether its pid is alive does not
 * depend on which folder asks. So every folder with in-flight records gets a
 * flusher too -- even one with no outbox file yet -- and its sweep enqueues
 * the `failed` report into A's own outbox, which that flusher then drains.
 */
export function replayForeignOutboxes(
  directory: string,
  ownKey: string,
  depsFor: (
    terminalReports: SponsoredRunDeps['terminalReports'],
  ) => SponsoredRunDeps,
  inflight?: {
    /** The folder keys that have in-flight records. */
    keys: readonly string[]
    port: (key: string) => SponsoredInflightPort
  },
): void {
  const keys = new Set<string>()
  try {
    for (const name of readdirSync(directory)) {
      const key = /^([0-9a-f]{64})\.json$/.exec(name)?.[1]
      if (key) keys.add(key)
    }
  } catch {}
  for (const key of inflight?.keys ?? []) {
    if (/^[0-9a-f]{64}$/.test(key)) keys.add(key)
  }
  keys.delete(ownKey)
  for (const key of keys) {
    // The constructor sweeps that folder's records into that folder's outbox
    // and drains it; nothing else is ever asked of it.
    new SponsoredRun(directory, {
      ...depsFor(terminalReportFileStore(directory, key)),
      inflight: inflight?.port(key),
    })
  }
}

export function currentSponsoredRun(): SponsoredRun | null {
  return instance
}

/** Test-only. */
export function setSponsoredRunInstance(run: SponsoredRun | null): void {
  instance = run
}
