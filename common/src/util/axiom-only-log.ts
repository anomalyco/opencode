import { readClientEventId } from '../ads/ad-event-hygiene'
import { AnalyticsEvent } from '../constants/analytics-events'
import {
  ADS_BREAK_CLICKED_EVENT,
  ADS_BREAK_CLOSED_EVENT,
  ADS_BREAK_SHOWN_EVENT,
} from '../ads/sponsor-break-events'
import { canonicalPlacementId } from '../ads/placement-aliases'
import { PLACEMENT_SLOTS } from '../constants/freebuff-placements'
import {
  FIRST_PARTY_VIEW_ACK_CLIENT_APPS,
  FIRST_PARTY_VIEW_ACK_CLIENT_FAMILIES,
  FIRST_PARTY_VIEW_ACK_MAX_DURATION_MS,
  FIRST_PARTY_VIEW_ACK_OUTCOMES,
  type FirstPartyViewAckClientApp,
  type FirstPartyViewAckClientFamily,
  type FirstPartyViewAckObservation,
  type FirstPartyViewAckOutcome,
} from '../ads/first-party-view-ack'

export {
  FIRST_PARTY_VIEW_ACK_CLIENT_FAMILIES,
  FIRST_PARTY_VIEW_ACK_OUTCOMES,
  type FirstPartyViewAckClientFamily,
  type FirstPartyViewAckOutcome,
}
export {
  ADS_BREAK_CLICKED_EVENT,
  ADS_BREAK_CLOSED_EVENT,
  ADS_BREAK_SHOWN_EVENT,
}

import type { SponsorBreakEvent } from '../ads/sponsor-break-events'

/**
 * Operational events that belong in Axiom but not in product analytics.
 *
 * This allowlist lets a small set of content-free operational events retain
 * useful numeric/string/boolean metadata without becoming product events or
 * providing a general redaction bypass. Unknown fields and unexpected value
 * types are always discarded.
 */

export const CONTEXT_PRUNING_COMPLETED_EVENT =
  'context_pruning.completed' as const

/** Stream-cut / output-limit recovery (sdk/src/impl/stream-interruption.ts,
 *  packages/agent-runtime/src/tools/stream-parser.ts). `metric` distinguishes
 *  the log sites (stream_recovery_detected / _rescued) that share this one
 *  allowlisted event — `_gave_up` logs at error level, which ships its
 *  scalar fields (CLI error sanitizer) and doesn't need the allowlist. */
export const STREAM_RECOVERY_EVENT = 'stream_recovery' as const
/** A file edit was refused because it looked cut off mid-generation
 *  (packages/agent-runtime/src/util/truncated-write-guard.ts). `metric`
 *  distinguishes truncated tool-call arguments from a write_file that would
 *  replace a file with a cut-off copy of itself. Content-free: sizes, tool and
 *  model names only, never a path or file content. */
export const FILE_WRITE_GUARD_EVENT = 'file_write_guard' as const
/** A tool call the SDK repaired before running it (sdk/src/impl/llm.ts): arguments a repair in
 *  common/src/tools/repair-tool-json.ts made parse (`arguments_repaired`, with the repair names),
 *  or an invented tool name run as the real tool (`tool_renamed`, with the alias). Names only,
 *  never the arguments. */
export const TOOL_CALL_REPAIR_EVENT = 'tool_call_repair' as const
/** A native tool call that followed the model's text, timed from its last text
 *  delta to the finished call (packages/agent-runtime/src/tools/tool-input-stream.ts):
 *  the stretch the transcript stood still before tool arguments were painted
 *  as they streamed (COD-1820). Sizes and times only, never the arguments. */
export const TOOL_CALL_WRITE_EVENT = 'tool_call_write' as const
/** One `run_terminal_command` call, split into phases
 *  (sdk/src/tools/run-terminal-command.ts): the SDK's own work before the
 *  shell starts, the start call, and the whole call. Content-free: never the
 *  command, its cwd or its output. */
export const TERMINAL_COMMAND_TIMING_EVENT = 'terminal_command_timing' as const
/** A compaction the mechanical pass did not apply: it threw (the live request
 *  alone over budget), could not shrink the history, or would have left the
 *  run back at the threshold that triggered it. Content-free: a fixed
 *  `error_kind`, never the message. */
export const MECHANICAL_COMPACTION_SKIPPED_EVENT =
  'mechanical_compaction.skipped' as const
/** The runtime's mechanical compaction (packages/agent-runtime/src/compact-history.ts).
 *  Shares its field names
 *  with `context_pruning.completed`. Content-free sizes and counts only. */
export const CONTEXT_COMPACTION_COMPLETED_EVENT =
  'context_compaction_completed' as const
/** The runtime reminded a model that its to-do list had not moved for several
 *  tool calls (packages/agent-runtime/src/util/todo-progress-reminder.ts).
 *  Counts and labels only, never the to-dos or a user id. */
export const TODO_PROGRESS_REMINDER_EVENT = 'todo_progress_reminder' as const
/** A turn sitting on repeated rejected edits to the same file
 *  (packages/agent-runtime/src/util/file-edit-loop.ts), emitted for
 *  MEASUREMENT: it never stops a turn. `strictConsecutive` and `guardEligible`
 *  are what the stopping guard scored at the same moment, so the share of
 *  loops it does not see is a division rather than a guess, and
 *  `varied`/`interleaved`/`mixedStep` say which of its three preconditions the
 *  episode broke. Counts and labels only, never a path, an edit or a user id. */
export const FILE_EDIT_LOOP_EVENT = 'file_edit_loop' as const
/** One per compaction window, closed by the next compaction or the run's end:
 *  how much the run read after compacting, and how many of those reads were
 *  files whose contents the compaction dropped. Counts only, never a path. */
export const COMPACTION_FOLLOWUP_EVENT = 'context_compaction.followup' as const
/** One per structured-summary request (packages/agent-runtime/src/
 *  conversation-summary.ts): its outcome, how much of its input came from the
 *  prompt cache, and its size. Counts and labels only, never the summary. */
export const COMPACTION_SUMMARY_EVENT = 'compaction_summary' as const
export const COMPACTION_ATTEMPT_EVENT = 'context_compaction.attempt' as const
/** One per finished-turn review request (packages/agent-runtime/src/
 *  turn-review.ts): its outcome, verdict, how many actions it offered and how
 *  much of its input came from the prompt cache. Never the actions' text. */
export const TURN_REVIEW_EVENT = 'turn_review' as const
/** One per physical provider bill (web/src/llm-api/compaction-usage.ts): what
 *  a request cost and which compaction it belongs to. Ids, labels and counts
 *  only, never a prompt, an email or a user id. */
export const COMPACTION_REQUEST_USAGE_EVENT =
  'compaction.request_usage' as const
export const COMPACTION_FIRST_OUTPUT_EVENT =
  'context_compaction.first_output' as const
export const ADS_FETCH_COMPLETED_EVENT = AnalyticsEvent.ADS_FETCH_COMPLETED
export const ADS_FIRST_PARTY_DECISION_EVENT =
  AnalyticsEvent.ADS_FIRST_PARTY_DECISION
export const ADS_FIRST_PARTY_SETTLEMENT_EVENT =
  AnalyticsEvent.ADS_FIRST_PARTY_SETTLEMENT
export const ADS_FIRST_PARTY_VIEW_ACK_EVENT =
  AnalyticsEvent.ADS_FIRST_PARTY_VIEW_ACK
export const ADS_FIRST_PARTY_CLICK_RECORDED_EVENT =
  'ads.first_party_click_recorded' as const
export const ADS_FIRST_PARTY_IMPRESSION_RECORDED_EVENT =
  'ads.first_party_impression_recorded' as const
/** Advertiser S2S conversion postbacks. This event is deliberately limited to
 * a small, content-free operational census; partner credentials and the
 * opaque click/event identifiers never leave the request handler. */
export const ADS_EXTERNAL_CONVERSION_POSTBACK_EVENT =
  'ads.external_conversion_postback' as const
/**
 * Why an authenticated S2S postback failed the click-id shape guard before
 * body validation. Values describe only the failed predicate; the presented
 * value, API key, campaign, IP and request body stay out of Axiom.
 */
export const ADS_EXTERNAL_CONVERSION_CLICK_ID_SHAPES = [
  'missing',
  'wrong_type',
  'empty',
  'oversized',
  'control_char',
] as const
export type AdsExternalConversionClickIdShape =
  (typeof ADS_EXTERNAL_CONVERSION_CLICK_ID_SHAPES)[number]
/** Selected ingress branch, including requests rejected before a lookup. */
export const ADS_EXTERNAL_CONVERSION_SELECTED_RAILS = [
  'click_id',
  'identity_email',
  'none',
] as const
export type AdsExternalConversionSelectedRail =
  (typeof ADS_EXTERNAL_CONVERSION_SELECTED_RAILS)[number]

/** The payload field names `replay_mismatch_fields` may carry. */
export const ADS_EXTERNAL_CONVERSION_REPLAY_MISMATCH_FIELDS = [
  'event_type',
  'value',
  'currency',
  'plan',
  'occurred_at',
] as const
/**
 * Durable campaign-health evidence. This stream also carries an opaque
 * campaign identifier, beyond the postback census's authenticated advertiser, so
 * the health reader can distinguish independent ingress binding from a join
 * learned only after click resolution. Raw click ids, event ids, credentials,
 * email, IP and user-agent data are never fields on this event.
 */
export const ADS_CAMPAIGN_INGRESS_EVIDENCE_EVENT =
  'ads.campaign_ingress_evidence_v1' as const
export const ADS_ADVERTISER_REPORTING_READ_EVENT =
  'ads.advertiser_reporting_read' as const
/** Content-free advertiser MCP operation census; never arguments or results. */
export const ADS_MCP_TOOL_CALL_EVENT = 'ads.mcp_tool_call' as const
/** Settlement-time click quality features. Opaque join ids and bounded facts
 * only; raw IPs, device identifiers and request content are never fields. */
export const AD_CLICK_IVT_SCORED_EVENT = 'ad_click_ivt_scored' as const
/**
 * One row per completed paid API chat completion (`POST /api/v1/paid/chat/
 * completions` on `web`), whatever the outcome: success, rejection at auth or
 * admission, upstream failure, or client abort. Ids and counters only -- the
 * key SECRET, prompts, completions and upstream error bodies are never
 * fields. Money is integer micro-dollars. See docs/paid-api-axiom-dashboard.md.
 */
export const PAID_API_REQUEST_EVENT = 'paid_api_request' as const
/**
 * Ad routes refusing a request (COD-372) — rate limits and capability
 * failures on both rails, one event per refusal.
 *
 * A census of REFUSALS, never a forensic record: the capability token, the
 * impression id, the campaign and the ip are all absent by construction, so
 * this stream can be aggregated without ever having handled a bearer secret.
 * `reason` is a closed enum owned by `ad-route-rate-limit.ts`.
 */
export const ADS_REQUEST_REJECTED_EVENT = 'ads.request_rejected' as const
export const ADS_SHOWCASE_PRESENTED_EVENT =
  AnalyticsEvent.ADS_SHOWCASE_PRESENTED

const SHOWCASE_PRESENTATION_VARIANTS = [
  'curated',
  'legacy',
  'inline_fallback',
  'text_only_image_failure',
] as const

/** Web does not run Desktop's Gravity creative experiment. Keep this shape
 * distinct so a presentation never fabricates its experiment identifiers. */
export function createWebShowcasePresentationTelemetry(
  value: unknown,
): Record<string, string | number | boolean> | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null
  const row = value as Record<string, unknown>
  if (
    row.placement_id !== 'Desktop-Showcase:web' ||
    row.surface !== 'freebuff_web_chat' ||
    row.format !== 'showcase' ||
    row.client_family !== 'web' ||
    !readClientEventId(row.client_event_id)
  )
    return null
  const clean = sanitizeAllowlistedFields(row, ADS_SPONSOR_BREAK_FIELDS)
  if (
    ['curated', 'legacy', 'text_only_image_failure'].includes(
      String(row.showcase_variant),
    )
  )
    clean.showcase_variant = String(row.showcase_variant)
  if (row.showcase_arm === 'control' || row.showcase_arm === 'showcase')
    clean.showcase_arm = row.showcase_arm
  return clean
}

/** Bounded client report of a presentation; this does not prove delivery. */
export function createGravityShowcasePresentationTelemetry(
  value: unknown,
): Record<string, string> | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null
  const row = value as Record<string, unknown>
  const variant = row.gravity_showcase_variant
  const inlineFallback = variant === 'inline_fallback'
  if (
    row.gravity_showcase_version !== 'gravity-showcase-v1' ||
    typeof row.gravity_showcase_config_id !== 'string' ||
    !/^gsc_[a-z0-9]{1,60}$/.test(row.gravity_showcase_config_id) ||
    (row.gravity_showcase_arm !== 'treatment' &&
      row.gravity_showcase_arm !== 'control') ||
    typeof row.gravity_showcase_attempt_id !== 'string' ||
    !/^[0-9a-f]{8}-[0-9a-f]{4}-[1-5][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i.test(
      row.gravity_showcase_attempt_id,
    ) ||
    typeof row.gravity_showcase_opportunity_id !== 'string' ||
    !/^opp_[0-9a-f]{32}$/.test(row.gravity_showcase_opportunity_id) ||
    typeof variant !== 'string' ||
    !(SHOWCASE_PRESENTATION_VARIANTS as readonly string[]).includes(variant) ||
    row.placement_id !==
      (inlineFallback ? 'Desktop-Below-Chat' : 'Desktop-Showcase') ||
    row.format !== (inlineFallback ? 'inline' : 'showcase') ||
    row.surface !== 'cli_chat' ||
    row.client_family !== 'desktop' ||
    typeof row.client_event_id !== 'string' ||
    !/^[0-9a-f]{8}-[0-9a-f]{4}-[1-5][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i.test(
      row.client_event_id,
    )
  )
    return null
  return {
    gravity_showcase_version: row.gravity_showcase_version,
    gravity_showcase_config_id: row.gravity_showcase_config_id,
    gravity_showcase_arm: row.gravity_showcase_arm,
    gravity_showcase_attempt_id: row.gravity_showcase_attempt_id,
    gravity_showcase_opportunity_id: row.gravity_showcase_opportunity_id,
    gravity_showcase_variant: variant,
    placement_id: inlineFallback ? 'Desktop-Below-Chat' : 'Desktop-Showcase',
    surface: row.surface,
    format: inlineFallback ? 'inline' : 'showcase',
    client_event_id: row.client_event_id,
    client_family: row.client_family,
  }
}

type AxiomOnlyFieldType = 'string' | 'number' | 'boolean'
type AxiomOnlyFieldSchema = Record<string, AxiomOnlyFieldType>

const AD_CLICK_IVT_SCORED_FIELDS = {
  impressionId: 'string',
  advertiserId: 'string',
  verdict: 'string',
  ivtVersion: 'string',
  settlementStatus: 'string',
  settlementReason: 'string',
  chargedCents: 'number',
  servedToClickMs: 'number',
  viewToClickMs: 'number',
  viewState: 'string',
  prefetchAvailable: 'boolean',
  accountBanned: 'boolean',
  bannedIdentityMatch: 'boolean',
  thirdPartyClient: 'boolean',
  hourOfDayPacific: 'number',
  accountAgeDays: 'number',
  trustLevel: 'string',
  hasPaid: 'boolean',
  emailVerified: 'boolean',
  privacyFlagged: 'boolean',
  privacyCorroborated: 'boolean',
  emailDomainClass: 'string',
  asn: 'number',
  hosting: 'boolean',
  anonymizing: 'boolean',
  clickCountry: 'string',
  signupCountry: 'string',
  countryMatchesSignup: 'boolean',
  deviceKind: 'string',
  deviceAccountsClickingCampaignToday: 'number',
  userPaidClicksToday: 'number',
  campaignId: 'string',
  placementId: 'string',
  surface: 'string',
  clientSurface: 'string',
  trafficClass: 'string',
} as const satisfies AxiomOnlyFieldSchema

function sanitizeAdClickIvtScoredFields(
  record: Record<string, unknown>,
): AxiomOnlyLogEvent['data'] {
  const data: AxiomOnlyLogEvent['data'] = sanitizeAllowlistedFields(
    record,
    AD_CLICK_IVT_SCORED_FIELDS,
  )
  // Unknown is a feature value, not false or zero. Keep explicit nulls on
  // this event only; other operational allowlists retain their scalar rules.
  for (const key of Object.keys(AD_CLICK_IVT_SCORED_FIELDS)) {
    if (record[key] === null) data[key] = null
  }
  if (
    Array.isArray(record.reasons) &&
    record.reasons.length <= 32 &&
    record.reasons.every(
      (reason) => typeof reason === 'string' && /^[a-z_]{1,64}$/.test(reason),
    )
  ) {
    data.reasons = [...record.reasons]
  }
  return data
}

const CONTEXT_PRUNING_FIELDS = {
  agent_run_id: 'string',
  parent_agent_run_id: 'string',
  client_session_id: 'string',
  client_request_id: 'string',
  trigger_reason: 'string',
  context_token_count: 'number',
  max_context_length: 'number',
  cache_gap_ms: 'number',
  cache_expiry_ms: 'number',
  cache_expiry_min_tokens: 'number',
  previous_summary_entry_count: 'number',
  user_budget: 'number',
  user_entry_count: 'number',
  dropped_user_entry_count: 'number',
  assistant_tool_budget: 'number',
  assistant_tool_entry_count: 'number',
  dropped_assistant_tool_entry_count: 'number',
  summary_estimated_tokens: 'number',
  mid_turn: 'boolean',
  live_user_prompt_found: 'boolean',
  live_user_prompt_text_preserved: 'boolean',
  newest_entry_forced: 'boolean',
} as const satisfies AxiomOnlyFieldSchema

const STREAM_RECOVERY_FIELDS = {
  metric: 'string',
  source: 'string',
  model: 'string',
  agentId: 'string',
  runId: 'string',
  userInputId: 'string',
  finishReason: 'string',
  hasYieldedContent: 'boolean',
  /** stream_silent_timeout_*: any model output part (text, reasoning, tool
   *  input) had arrived before the timeout; the step is then not repeated. */
  receivedModelOutput: 'boolean',
  /** stream_silent_timeout_failed: the timed-out request was itself the repeat. */
  repeated: 'boolean',
  consecutive: 'number',
  /** A 'provider-error' recovery's HTTP status (502, 429, ...). */
  statusCode: 'number',
} as const satisfies AxiomOnlyFieldSchema

const FILE_WRITE_GUARD_FIELDS = {
  metric: 'string',
  toolName: 'string',
  model: 'string',
  agentId: 'string',
  runId: 'string',
  receivedChars: 'number',
  oldLines: 'number',
  newLines: 'number',
  openBrackets: 'number',
  mixedLineEndings: 'boolean',
} as const satisfies AxiomOnlyFieldSchema

const TOOL_CALL_REPAIR_FIELDS = {
  metric: 'string',
  toolName: 'string',
  repair: 'string',
  alias: 'string',
  model: 'string',
} as const satisfies AxiomOnlyFieldSchema

const TOOL_CALL_WRITE_FIELDS = {
  model: 'string',
  agent_id: 'string',
  tool_name: 'string',
  /** Last text delta to the finished tool call. */
  gap_ms: 'number',
  /** First streamed argument delta to the finished call; absent when the
   *  provider sent the call whole. */
  write_ms: 'number',
  arg_chars: 'number',
  /** Estimated (three characters a token), not the provider's count. */
  arg_tokens: 'number',
  /** Whether the arguments arrived as deltas the clients can paint. */
  streamed: 'boolean',
} as const satisfies AxiomOnlyFieldSchema

const TERMINAL_COMMAND_TIMING_FIELDS = {
  platform: 'string',
  /** `bash`, `git_bash` (Windows) or `broker_shell` (a broker that picks its own). */
  shell: 'string',
  broker: 'boolean',
  process_type: 'string',
  /** `exit`, `started` (BACKGROUND), `timeout`, `abort`, `start_error` or `error`. */
  outcome: 'string',
  exit_code: 'number',
  /** Entry to just before the shell is started: env merge, scrub, shell lookup. */
  prep_ms: 'number',
  /** The synchronous start call (spawn or broker.start). */
  start_ms: 'number',
  /** Shell started to its first stdout/stderr byte. Absent when it printed nothing. */
  first_output_ms: 'number',
  /** Entry to the result. */
  total_ms: 'number',
} as const satisfies AxiomOnlyFieldSchema

const MECHANICAL_COMPACTION_SKIPPED_FIELDS = {
  model: 'string',
  agent_run_id: 'string',
  trigger_reason: 'string',
  /** `no_shrink`, `above_low_water` (the pass would have landed back at its
   *  own trigger), `over_budget` (the live request alone does not fit) or
   *  `error`. */
  error_kind: 'string',
  error_name: 'string',
  context_token_count: 'number',
  max_context_length: 'number',
  /** What an `above_low_water` pass would have left behind; absent otherwise. */
  post_tokens: 'number',
} as const satisfies AxiomOnlyFieldSchema

const COMPACTION_CORRELATION_FIELDS = {
  compaction_version: 'string',
  compaction_root_version: 'string',
  compaction_root_run_id: 'string',
  trace_session_id: 'string',
  compaction_id: 'string',
  summary_id: 'string',
  /** 'true' when the run's prompt continues work the user already asked for
   *  (a drained Cloud turn's resume, a mission pass); absent otherwise. */
  continuation_prompt: 'string',
} as const satisfies AxiomOnlyFieldSchema

const COMPACTION_ATTEMPT_FIELDS = {
  ...COMPACTION_CORRELATION_FIELDS,
  agent_run_id: 'string',
  model: 'string',
  trigger_reason: 'string',
  outcome: 'string',
  duration_ms: 'number',
  ready_summary: 'boolean',
  waited_for_pending: 'boolean',
  generated_foreground: 'boolean',
  /** The applied summary's context size when it was requested. */
  summary_context_tokens: 'number',
  context_token_count: 'number',
  max_context_length: 'number',
} as const satisfies AxiomOnlyFieldSchema

const CONTEXT_COMPACTION_COMPLETED_FIELDS = {
  ...COMPACTION_CORRELATION_FIELDS,
  agent_run_id: 'string',
  trigger_reason: 'string',
  context_token_count: 'number',
  max_context_length: 'number',
  cache_gap_ms: 'number',
  cache_expiry_ms: 'number',
  cache_expiry_min_tokens: 'number',
  message_count: 'number',
  mid_turn: 'boolean',
  user_budget: 'number',
  assistant_tool_budget: 'number',
  previous_summary_entry_count: 'number',
  user_entry_count: 'number',
  dropped_user_entry_count: 'number',
  assistant_tool_entry_count: 'number',
  dropped_assistant_tool_entry_count: 'number',
  newest_entry_forced: 'boolean',
  live_user_prompt_found: 'boolean',
  summary_estimated_tokens: 'number',
  budget_dropped_summary_parts: 'number',
  preserved_fresh_messages: 'number',
  /** Files re-provided whole, files left as an outline stub, and their size. */
  working_set_files: 'number',
  working_set_stubs: 'number',
  working_set_tokens: 'number',
  post_tokens: 'number',
} as const satisfies AxiomOnlyFieldSchema

const COMPACTION_FOLLOWUP_FIELDS = {
  compaction_id: 'string',
  agent_run_id: 'string',
  model: 'string',
  trigger_reason: 'string',
  /** `compaction` (the next one) or `run_end`. */
  ended_by: 'string',
  next_trigger_reason: 'string',
  /** Distinct files read before the compaction whose results it dropped. */
  elided_read_paths: 'number',
  read_calls_after: 'number',
  read_paths_after: 'number',
  /** Distinct `elided_read_paths` read again inside the window. */
  reread_paths: 'number',
  read_tokens_after: 'number',
  tool_calls_after: 'number',
  window_ms: 'number',
} as const satisfies AxiomOnlyFieldSchema

const COMPACTION_SUMMARY_FIELDS = {
  ...COMPACTION_CORRELATION_FIELDS,
  agent_run_id: 'string',
  model: 'string',
  /** Why a foreground summary was made, `manual` included; absent on a
   *  background one, which no compaction asked for yet. */
  trigger_reason: 'string',
  /** `completed`, `failed`, or `cancelled`. */
  outcome: 'string',
  /** `background` (prepared ahead) or `foreground` (the run waited for it). */
  mode: 'string',
  /** Started while the agent's next request may run beside it. */
  mid_turn: 'boolean',
  /** `empty`, `unrecognized` (a reply without the summary format),
   *  `output_limit`, `provider_error`, `timeout` or `no_history`. */
  error_kind: 'string',
  finish_reason: 'string',
  context_token_count: 'number',
  input_tokens: 'number',
  cached_input_tokens: 'number',
  output_tokens: 'number',
  summary_tokens: 'number',
  duration_ms: 'number',
} as const satisfies AxiomOnlyFieldSchema

const TURN_REVIEW_FIELDS = {
  ...COMPACTION_CORRELATION_FIELDS,
  agent_run_id: 'string',
  /** The agent's own model: `catalog` when it ran on a per-session catalog handle. */
  model: 'string',
  /** The canonical model id a catalog handle resolved to (`fbc/...`), never
   *  the handle; absent when `model` is already a plain id. */
  resolved_model: 'string',
  /** `claude-code` or `codex` for a review of a turn on the user's computer; absent for Freebuff's agent. */
  harness: 'string',
  /** `completed`, `empty` (nothing to suggest), `unrecognized` (no review in the reply) or `failed`. */
  outcome: 'string',
  finish_reason: 'string',
  /** `ready`, `needs_changes` or `not_promising`; absent with no verdict. */
  verdict: 'string',
  action_count: 'number',
  /** Whether the review offered the "Code review" button. */
  offers_code_review: 'boolean',
  /** Whether the review offered the "Brainstorm follow-ups" button. */
  offers_brainstorm: 'boolean',
  /** Whether the review offered the "Challenge the change" button. */
  offers_challenge: 'boolean',
  input_tokens: 'number',
  cached_input_tokens: 'number',
  output_tokens: 'number',
  duration_ms: 'number',
} as const satisfies AxiomOnlyFieldSchema

const COMPACTION_REQUEST_USAGE_FIELDS = {
  ...COMPACTION_CORRELATION_FIELDS,
  compaction_root_model: 'string',
  compaction_root_start_context_tokens: 'string',
  compaction_request_id: 'string',
  compaction_request_group: 'string',
  compaction_summary_id: 'string',
  compaction_trigger: 'string',
  compaction_summary: 'string',
  /** Every request of this root ships; false rows may be a free-mode sample. */
  receipt_complete: 'boolean',
  settlement_id: 'string',
  message_id: 'string',
  agent_run_id: 'string',
  agent_id: 'string',
  model: 'string',
  provider: 'string',
  surface: 'string',
  cost_mode: 'string',
  byok: 'boolean',
  sponsored: 'boolean',
  provider_cost_usd: 'number',
  input_tokens: 'number',
  cached_input_tokens: 'number',
  output_tokens: 'number',
  duration_ms: 'number',
  ttft_ms: 'number',
} as const satisfies AxiomOnlyFieldSchema

const TODO_PROGRESS_REMINDER_FIELDS = {
  model: 'string',
  agentId: 'string',
  runId: 'string',
  done: 'number',
  total: 'number',
  callsSinceUpdate: 'number',
} as const satisfies AxiomOnlyFieldSchema

const FILE_EDIT_LOOP_FIELDS = {
  metric: 'string',
  model: 'string',
  agentId: 'string',
  runId: 'string',
  toolName: 'string',
  /** Trailing steps that re-sent a rejected edit to the same file. */
  consecutive: 'number',
  /** The stopping guard's own count at the same moment. */
  strictConsecutive: 'number',
  /** Whether the step even met the stopping guard's precondition. */
  guardEligible: 'boolean',
  varied: 'boolean',
  interleaved: 'boolean',
  mixedStep: 'boolean',
} as const satisfies AxiomOnlyFieldSchema

const ADS_FETCH_COMPLETED_FIELDS = {
  outcome: 'string',
  /**
   * Browser client cadence stamped in the validated client context. Absent
   * means unknown or a client that predates the measurement; it never drives
   * serving, eligibility, pricing, or billing.
   */
  client_inline_cadence: 'string',
  /**
   * Why the request's stored client context is what it is: `parsed`,
   * `absent`, `invalid`, `gpc`, `opted_out` or `consent_denied`
   * (`AdClientContextStatus`). A label for counting dropped contexts; it never
   * drives serving, eligibility, pricing, or billing.
   */
  client_context_status: 'string',
  /**
   * The REQUEST-grain correlation handle (`adr_`, COD-406): one per HTTP ad
   * request on both rails. Opaque and server-minted: never derived from the
   * prompt, the IP, or the session.
   */
  request_id: 'string',
  /**
   * The AUCTION-grain handle (`opp_`, COD-369). Since COD-406 both rails mint
   * one per resolved placement; this event is request-grain, so it carries
   * the FIRST placement's -- exact for the single-placement request that is
   * the overwhelming case, and the same coarsest-honest answer it always gave
   * for a batch. Every placement's own id is on its `ad_impression` row.
   *
   * Every join the first-party chain needs already hangs off
   * `ad_impression.id`, so this is what connects an auction -- including the
   * ones that filled nothing -- to the row the rest of that chain reaches.
   */
  opportunity_id: 'string',
  /**
   * The frozen decision policy. `policy_version` is a 12-character digest of
   * the selection version, the deploy commit and the serving flag tuple;
   * `policy_commit` is the deploy SHA, `unknown` where the platform supplies
   * none (every local run). Two events sharing a `policy_version` were
   * decided by the same rules, on every pod.
   */
  policy_version: 'string',
  policy_commit: 'string',
  /**
   * Integer denominator for this event. Always 1 today -- nothing samples --
   * and present from the start so that future sampling becomes a divisor
   * rather than a silent break in every count already built on this stream.
   */
  sample_rate: 'number',
  /**
   * The precomputed-score arm (`adScoreArmForUser` in `ad-experiment.ts`), on
   * every request: `ad_score_arm` is `control` or `treatment`, intent to
   * treat. `ad_score_lookup` is `not_read` (control, or no ranking leg ran),
   * `hit`, or the miss that left a treatment request ranked as control:
   * `no_run`, `no_user`, `opted_out` (GPC; nothing read), `timeout`, `error`.
   * `ad_score_run_id` is the live snapshot's `manifest_id` and
   * `ad_score_as_of` its scoring cutoff, when a valid pointer was read;
   * `ad_score_payload_bytes` the user's compressed score vector and
   * `ad_score_decode_ms` the pointer parse (cold reads) plus payload decode;
   * `ad_score_ranked` whether a served first-party campaign was ordered by
   * its score.
   */
  ad_score_arm: 'string',
  ad_score_lookup: 'string',
  ad_score_run_id: 'string',
  ad_score_as_of: 'string',
  ad_score_payload_bytes: 'number',
  ad_score_decode_ms: 'number',
  // Online scoring transport time for the representative placement; absent
  // when no prediction call was timed, never synthesized from decode time.
  ad_score_prediction_ms: 'number',
  ad_score_ranked: 'boolean',
  /**
   * The online feature store's SHADOW read (COD-755), on every request:
   * `ad_features_lookup` is `not_read` (no leg asked: no user or no loaded
   * book), `opted_out` (GPC; nothing read), `unconfigured` (no
   * `AD_SERVING_REDIS_URL`), `disabled` (the rollout gate is off),
   * `gate_unavailable` (the gate could not be read and was never read),
   * `ready`, `unavailable` or `timeout`. `ad_features_ms` is the read's wall time,
   * connect included, present only when a read was attempted. Nothing ranks
   * on the read; the served vector rides the decision, never this line.
   */
  ad_features_lookup: 'string',
  ad_features_ms: 'number',
  /**
   * On a `ready` read only: the model's live click history
   * (`liveLabels.status`: `ready`, `expired`, `not_ready`, `no_through`,
   * `no_version` or `disabled`; anything but `ready` serves the frozen labels
   * alone) and, when `ready`, `ad_features_live_label_days`, L's day through
   * today (60 is the last before `expired`).
   */
  ad_features_live_labels: 'string',
  ad_features_live_label_days: 'number',
  /**
   * The conversation's newest message classification, read beside the
   * feature store's user read (`ml-feature-store/message-classification.ts`)
   * for the Flash pCTR call's `state.messageClassification`:
   * `message_classification_lookup` is `ready`, `missing` (none for this
   * conversation), `no_conversation` (no `sessionId`), `opted_out`,
   * `unconfigured`, `disabled`, `gate_unavailable`, `unavailable`, `timeout`
   * or `not_read`; `message_classification_age_s` how old the one found was.
   * Id-free.
   */
  message_classification_lookup: 'string',
  message_classification_age_s: 'number',
  /**
   * The pclick SHADOW (`pclick-shadow.ts`) for the request's first shadow
   * decision, as known on the serve path; absent when none ran:
   * `pclick_shadow_outcome` (`pending` once the call to the pclick-scorer
   * service is started) and `pclick_shadow_inputs` (feature store or
   * no-history defaults). The scores land after the response; they ride the
   * decision to the training log.
   */
  pclick_shadow_outcome: 'string',
  pclick_shadow_inputs: 'string',
  /**
   * The eligibility census: two counts and two producer-encoded histogram
   * strings. `eligible_campaign_labels` comma-joins opaque allocation labels
   * (`unlabeled` for a campaign carrying none) and `exclusion_reasons` is
   * `code:count` pairs sorted by code, omitted when nothing was excluded.
   * Campaign and advertiser ids never enter this event -- the label is the
   * campaign handle on Axiom, the raw id stays in Postgres.
   */
  eligible_campaign_count: 'number',
  /**
   * THE UNIFORM ARM (`first-party-selection.ts`, `firstPartyExploreArm`):
   * the placement's arm on every request whose direct stage ran on a leg in
   * the experiment, `uniform` or `ranked`, no-fills included, so the split
   * can be checked. Absent on the exempt legs and where our book was never
   * asked. The served campaign's propensity is on `ad_candidate`.
   */
  explore_arm: 'string',
  /**
   * COD-996, the served ad's translation step (`ad-translation/serve.ts`):
   * `ad_translation_result` (`off`, `no_language`, `unassigned`, `skipped`,
   * `no_copy`, `control`, `translated`, `timeout`, `error`) and its two waits,
   * the viewer decision (zero after a request's first placement) and the copy
   * lookup. Absent where the step never ran: no first-party fill, the agentic
   * pool, a shadow leg.
   */
  ad_translation_result: 'string',
  ad_translation_viewer_ms: 'number',
  ad_translation_copy_ms: 'number',
  excluded_campaign_count: 'number',
  eligible_campaign_labels: 'string',
  exclusion_reasons: 'string',
  /**
   * The HOUSE leg's own census, beside the book's: the same two counts and
   * histogram, from the house decision only. The fields above keep the paid
   * census whenever a paid leg consulted the book first, so on a released
   * request they never say why house was empty; these do. Absent when the
   * house leg never ran.
   */
  house_eligible_campaign_count: 'number',
  house_excluded_campaign_count: 'number',
  house_exclusion_reasons: 'string',
  /** Frozen decision context a later ranker cannot reconstruct after the fact. */
  hour_utc: 'number',
  /** Ads already served in this session; `-1` when the counter is unavailable. */
  session_ad_seq: 'number',
  /** The caller's model id, validated against the catalog; `unknown` when absent. */
  model: 'string',
  /** Slot value prior. `unscored` until provider eRPM priors exist (COD-272). */
  slot_erpm_bucket: 'string',
  requested_provider: 'string',
  served_provider: 'string',
  // This is a producer-encoded, bounded string such as
  // "gravity>first_party". Keep the raw attempted_providers array out
  // of Axiom so operational events remain scalar-only.
  attempted_provider_chain: 'string',
  experiment_arm: 'string',
  /**
   * Which ad Redis held this user's per-user ad state ('shared' |
   * 'dedicated'); under FREEBUFF_AD_SERVING_REDIS=split it is the store A/B
   * arm, the same value the request's `ad_impression.ad_redis_store` carries.
   */
  ad_redis_store: 'string',
  first_party_route: 'string',
  first_party_backfill_enabled: 'boolean',
  /** Geo-aware inventory controls and the bounded request classification used
   * by the routing policy. Country is an ISO-style two-letter code or absent;
   * no IP address or user identifier enters this event. */
  first_party_geo_routing_enabled: 'boolean',
  /**
   * COD-370. The viewer tier resolved on EVERY request, whether or not geo
   * routing was allowed to act on it: `tier1`, `tier2`, or `unknown`.
   *
   * Deliberately NOT a replacement for `first_party_inventory_geo_tier` below,
   * which keeps its gated meaning -- that field says what the ROUTING POLICY
   * saw, and reads `unknown` on every request while the flag is off. Merging
   * them would erase the distinction between "the viewer is in Tier 2" and
   * "we declined to look", which is the difference between an inventory fact
   * and a configuration fact. Carrying both is what lets a geo ramp be sized
   * from traffic that predates it.
   */
  request_geo_tier: 'string',
  first_party_inventory_geo_tier: 'string',
  first_party_geo_source: 'string',
  first_party_country_code: 'string',
  /** Effective runtime money gates, emitted as bounded configuration state.
   * These are not campaign pricing or advertiser identifiers. */
  first_party_billing_mode: 'string',
  /** The opaque cohort that actually produced a first-party fill, or `none`. */
  first_party_served_cohort: 'string',
  /** `gravity_no_fill_backfill`, `house_leg`, ..., or `none`. */
  first_party_entrypoint: 'string',
  /** Whether the COD-358 house leg could run on this request (not whether it did). */
  first_party_house_leg: 'boolean',
  /**
   * COD-654, present only when the CPM leg was evaluated (never under `off`).
   * `first_party_cpm_outcome` is its verdict: `fill`, `no_fill`,
   * `shadow_would_fill`, `shadow_no_fill`, `geo_unknown` (`not_tier1` before
   * COD-673 opened tier 2), `gravity_not_no_fill`, `gravity_not_released` or `error`. Phase 1's capacity readout is `shadow_would_fill` grouped by
   * day; `first_party_cpm_campaign_id` names the CPM campaign it would have
   * (or did) serve.
   */
  first_party_cpm_outcome: 'string',
  first_party_cpm_mode: 'string',
  first_party_cpm_campaign_id: 'string',
  /**
   * COD-713, present only when the Tier-2 per-conversion leg ran: `fill`,
   * `no_fill` or `error`. That leg offers a Tier-2 Gravity no-fill to
   * campaigns that bill per conversion, and only to them.
   */
  first_party_tier2_per_conversion_outcome: 'string',
  /** CPC geo-pricing state. These names predate inventory geo routing and are
   * kept separate from `first_party_inventory_geo_tier`. */
  first_party_geo_tier: 'string',
  first_party_geo_floored: 'boolean',
  /** COD-264: the multiplier actually applied, and the resulting click price
   * as a bounded cents bucket. Both are carried because neither recovers the
   * other -- a scale that lands on the floor and one that lands below it
   * price the same, and only `first_party_geo_floored` tells them apart. */
  first_party_geo_multiplier_bps: 'number',
  first_party_geo_cpc_bucket: 'string',
  /**
   * COD-635: the price book the charge came from -- `static-v1`, a learned
   * version id, or `none` when nothing was priced. One value per promotion,
   * so bounded however many requests carry it.
   */
  first_party_geo_cpc_version: 'string',
  /**
   * COD-635: what the served click WOULD have billed under the shadow
   * (candidate) book, which is never charged. Present only when a shadow book
   * rode the request; absent rather than zeroed otherwise, so "no candidate"
   * cannot read as a candidate that priced the click at nothing. The price
   * is bucketed exactly like `first_party_geo_cpc_bucket`, never raw cents.
   */
  first_party_geo_shadow_version: 'string',
  first_party_geo_shadow_multiplier_bps: 'number',
  first_party_geo_shadow_cpc_bucket: 'string',
  geo_cpc_enabled: 'boolean',
  /** Whether the immediately preceding Gravity attempt filled, no-filled, or
   * failed. This makes recovered no-fill inventory observable without logging
   * any campaign or creative identity. */
  gravity_outcome: 'string',
  /** A Gravity no-fill that was a 205 release, which opens our paid first-party
   * legs. False on a 204 no-fill, which leaves the slot to house ads only. */
  gravity_no_fill_released: 'boolean',
  /**
   * Which identity signals the Gravity request carried, as presence flags
   * (`gravity-signal-flags.ts`), never their values. Present only when
   * Gravity was actually asked; absent when `gravity_outcome` is
   * `not_attempted` and on rows logged before 2026-11-13.
   */
  gravity_signal_messages: 'boolean',
  gravity_signal_session_id: 'boolean',
  gravity_signal_user_id: 'boolean',
  gravity_signal_user_id_top_level: 'boolean',
  gravity_signal_email_hash: 'boolean',
  gravity_signal_phone_hash: 'boolean',
  gravity_signal_user_agent: 'boolean',
  gravity_signal_ip: 'boolean',
  gravity_signal_os: 'boolean',
  gravity_signal_device_type: 'boolean',
  gravity_signal_advertising_id: 'boolean',
  selection_reason: 'string',
  ad_count: 'number',
  surface: 'string',
  placement_id: 'string',
  duration_ms: 'number',
  client_ua_product: 'string',
  client_ua_version: 'string',
  /**
   * COD-2257: the request's app (`AD_CLIENT_APPS`: desktop, web, cli, ios,
   * android), from its first placement's targeting surface. Hybrid Desktop's
   * Web slots read `desktop`. Absent on the CLI rail and older rows.
   */
  client_app: 'string',
  /** Each asked provider and its outcome, `gravity:no_fill>first_party:fill`. */
  yield_actual_attempt_chain: 'string',
  /**
   * COD-453. The sticky cadence-holdout arm this request's viewer is in
   * (`control` | `reduced`; historical rows also carry the removed
   * `reduced_spotlight` / `reduced_intermission`), and the separate
   * showcase-cadence arm beside it. The field keeps its sponsor-break name so
   * every readout built on it still works.
   *
   * Present on EVERY completion event, because the arm is a property of the
   * PERSON, and the inline delivery a `reduced` user gets is exactly what the
   * arm has to be compared on.
   *
   * While `FREEBUFF_SPONSOR_BREAK_EXPERIMENT` is `off` this reads `control`
   * for everyone, which is the same value it carried before the field
   * existed -- so the knob's `off` state remains a true no-op.
   */
  sponsor_break_arm: 'string',
  showcase_arm: 'string',
  /** COD-548: bounded server-derived Gravity Showcase experiment correlation. */
  gravity_showcase_version: 'string',
  gravity_showcase_config_id: 'string',
  gravity_showcase_arm: 'string',
  gravity_showcase_attempt_id: 'string',
  /**
   * The new-user ad ramp (`ad-serving/new-user-ad-ramp.ts`). Present only for
   * a real account under the ramp's age window; absent on every other
   * completion event. `new_user_ramp_outcome` is `decided`,
   * or `timeout` / `error` when the decision failed open (then only that
   * field is present, and the request was served as before).
   * `session_index` is the account's lifetime `free_session_admit` count,
   * capped at 4; `new_user_ramp_keep_bps` the keep probability it implied;
   * `new_user_signup_day` the Pacific day the account was created.
   */
  new_user_ramp_outcome: 'string',
  session_index: 'number',
  new_user_ramp_suppressed: 'boolean',
  new_user_ramp_keep_bps: 'number',
  new_user_signup_day: 'string',
  /**
   * The zero-ads holdout (`zero_ads_holdout_2026_12`,
   * `ad-serving/zero-ads-holdout.ts`): `control` or `no_ads`. Present only
   * for an assigned account while the experiment is running.
   */
  zero_ads_arm: 'string',
  /**
   * Why a response carried zero ads (COD-760; COD-453 introduced it for
   * `break_capped` alone). Set on EVERY response with zero ads, on both
   * rails, naming the PAID stage that decided it -- never the house floor.
   * Plain-English codes; the glossary is `docs/ads/ad-training-log.md`:
   *
   * - a refusal ahead of the chain: `break_capped` (unchanged; it also
   *   drives `exclusion_reasons: 'break_capped:1'`), `setup_invitation`,
   *   `invitation_recheck`, `partner_slot_empty`, `billboard_slot_empty`,
   *   `no_visible_slot`, `global_load`, `no_placements`, `new_user_ramp`
   *   (COD-904: the new-user ad ramp withheld this request),
   *   `zero_ads_holdout` (COD-1680: the zero-ads holdout withheld it);
   * - Gravity, when it was the last paid stage asked:
   *   `gravity_passed_to_us` (a 205), `gravity_kept_slot_empty` (a 204),
   *   `gravity_timeout`, `gravity_error`, `gravity_no_api_key`,
   *   `gravity_missing_client_info`, `gravity_ads_rejected_by_slot` (a fill
   *   every placement fence dropped), `gravity_ads_not_recorded` (a native
   *   fill withheld because its row could not be saved);
   * - our direct book, when it was: `direct_` + `direct_result` below
   *   (`direct_all_filtered`, `direct_all_ahead_of_daily_pace`, ...), or
   *   `direct_error_after_save` for a fill that failed after its rows were
   *   durable;
   * - `timed_out` (the chain ran out of time), `no_paid_source_asked`.
   *
   * Absent on a response that carried ads. Deliberately NOT folded into
   * `outcome`: every dashboard built on this stream partitions on `outcome`,
   * and adding a value to it would silently drop requests out of every
   * no-fill count that already exists.
   */
  no_fill_reason: 'string',
  /**
   * COD-760. What our PAID direct (first-party) book answered on this
   * request, on every completion event: `served`, `skipped` (never
   * consulted), `error`, `no_campaign_for_slot`, `all_filtered`,
   * `all_frequency_capped`, `all_ahead_of_daily_pace`, `holdout`,
   * `traffic_slice_unsold`, `traffic_slice_misconfigured`,
   * `frequency_store_down`, or `picked_not_served` (the book picked a
   * campaign and the rail did not serve it). One mapping on both rails
   * (`directResultFor`). The CPM stage keeps its own
   * `first_party_cpm_outcome`; a CPM fill still reads `served` here.
   */
  direct_result: 'string',
  /**
   * COD-760. What the house ad answered, on every completion event:
   * `served`, `skipped` (a paid ad won, or the request never reached it),
   * the floor's refusals `promo_disabled` / `user_subscribed` / `no_slot`,
   * or the house campaign stage's `house_campaign_empty` / `error`. When
   * both the stage and the floor ran, the floor's answer (the last one) is
   * reported.
   */
  house_result: 'string',
} as const satisfies AxiomOnlyFieldSchema

/**
 * The `ads.fetch_completed` allowlist, exported for the decision-contract test
 * (COD-367).
 *
 * It is the Axiom half of the contract the durable decision record is the
 * warehouse half of, and it was pinned nowhere: a field could be added,
 * renamed or dropped here and no test would notice, on a stream several
 * dashboards and the yield read are built on.
 *
 * RAIL PARITY -- that both rails actually EMIT the same subset -- is COD-406's
 * test, not this one. This pins the vocabulary; that pins the producers.
 */
export const ADS_FETCH_COMPLETED_FIELD_NAMES: readonly string[] = Object.keys(
  ADS_FETCH_COMPLETED_FIELDS,
)

/**
 * First-party inventory selection is operational telemetry only. In
 * particular, campaign/creative/placement arrays and user/session IDs stay
 * out: their cardinality makes them unsuitable for the event stream and they
 * are available in the database when an operator needs drill-down.
 */
const ADS_FIRST_PARTY_DECISION_FIELDS = {
  outcome: 'string',
  primary_allocation_invalid: 'boolean',
  no_fill_reason: 'string',
  selection_reason: 'string',
  /** The uniform arm per request: `uniform`, `ranked` or `mixed`; absent on an exempt leg. */
  explore_arm: 'string',
  ad_count: 'number',
  placement_count: 'number',
  candidate_count: 'number',
  candidate_load_ms: 'number',
  frequency_status: 'string',
  frequency_unavailable_cause: 'string',
  frequency_unavailable_causes: 'string',
  frequency_reservation_ms: 'number',
  frequency_max_reservation_ms: 'number',
  /**
   * Frequency reservations whose Redis reply arrived after the 75 ms bound but
   * inside the short grace (`packages/internal/src/ad-serving/ad-redis-bound.ts`):
   * each one served where a plain race would have refused. Absent when zero.
   */
  frequency_late_replies: 'number',
  duration_ms: 'number',
  /**
   * The L2 v0 ranker, present only while `FREEBUFF_FIRST_PARTY_RANKER` is not
   * `off`: its mode and model version, the state of its evidence -- `ready`
   * (scoring produced scores), `unscored` (evidence, but nothing scorable),
   * `uncovered` (the newest window is not covered and nothing was retained)
   * or `unavailable` (not loaded yet, loads failing, or aged out) -- and per
   * request the placements it scored and those whose ranked pick differs
   * from today's rotation pick -- the shadow disagreement rate. Counts only;
   * the two picks' campaign ids stay in-process.
   */
  ranker_mode: 'string',
  ranker_version: 'string',
  ranker_evidence: 'string',
  ranker_scored_placements: 'number',
  ranker_disagreements: 'number',
  /**
   * F, the fatigue layer (`docs/ads/fatigue-layer.md` §8), with
   * the ranker. Aggregates only, never a campaign or user id: the history
   * read's status (`ready`, `no_history`, `opted_out`, `timeout`,
   * `unavailable`, `skipped`), its time and length (200 is the cap binding),
   * the evidence's W normalization (`ready`, `partial`, `none`), and over the
   * request's scored candidates how many were fatigued (f < 1), f's min and
   * mean in ppm, and the placements whose F lead differs from the v0 lead.
   * `ranker_version` is `l2v0f_*` only when F entered the scores.
   */
  ranker_fatigue_status: 'string',
  ranker_fatigue_read_ms: 'number',
  ranker_fatigue_history_len: 'number',
  ranker_fatigue_normalization: 'string',
  ranker_fatigue_fatigued_candidates: 'number',
  ranker_fatigue_min_ppm: 'number',
  ranker_fatigue_mean_ppm: 'number',
  ranker_fatigue_disagreements: 'number',
  /**
   * The company-email boost (`ad-score/company-email-boost.ts`), shipped at
   * a neutral 1.0: the viewer's fact as read (`yes`, `no`, `unknown`, or
   * `unread` when no boosted advertiser's campaign loaded), the placements
   * where a boosted advertiser had a scored campaign for a `yes` viewer,
   * and those whose lead would change at the proposed multiplier. Counts
   * only; never a campaign, advertiser or user id.
   */
  company_email: 'string',
  ranker_company_email_placements: 'number',
  ranker_company_email_disagreements: 'number',
  /**
   * The request's one Flash pCTR batch (`ad-model/decisions-pctr.ts`), present
   * whenever the scorer is configured: the model label, the attempt outcome
   * (`scored`, `control`, `timeout`, `http_error`, `no_candidates`, ...), its
   * latency, how many ads it asked about out of how many were eligible (the
   * cut keeps the best 10), and the input budget's token estimate, provider
   * usage and whether it trimmed context or omitted view history. Id-free.
   */
  decisions_pctr_model: 'string',
  decisions_pctr_outcome: 'string',
  decisions_pctr_latency_ms: 'number',
  decisions_pctr_questions: 'number',
  decisions_pctr_eligible_ads: 'number',
  decisions_pctr_estimated_input_tokens: 'number',
  decisions_pctr_input_tokens: 'number',
  decisions_pctr_context_trimmed: 'boolean',
  decisions_pctr_history_omitted: 'boolean',
  /**
   * The message-context split (`DECISIONS_PCTR_MESSAGES_WITHHELD_SHARE_BPS`,
   * `ad-model/decisions-pctr.ts`): `sent`, the conversation went as
   * `state.messages`; `withheld`, the batch went with an empty conversation.
   * Set on every outcome inside the Flash arm, `no_context` included.
   */
  decisions_pctr_message_context: 'string',
  /**
   * Whether the conversation's message classification went with the batch:
   * `sent`, `none` (the store had none), `other_model` (from a classifier
   * version this prompt does not describe) or `omitted` (dropped to fit the
   * token budget). The block itself rides the decision into the training log.
   */
  decisions_pctr_message_classification: 'string',
  /**
   * The intent pipeline's one Flash relevance batch
   * (`ad-model/intent-relevance.ts`), on composer intent decisions only: the
   * model label, the outcome (`scored`, `disabled`, `timeout`, ...), its
   * latency, how many ads it asked about out of how many were eligible, how
   * many it judged relevant, the partner slot it chose, and provider-reported
   * input tokens. Id-free.
   */
  intent_relevance_model: 'string',
  intent_relevance_outcome: 'string',
  intent_relevance_latency_ms: 'number',
  intent_relevance_questions: 'number',
  intent_relevance_eligible_ads: 'number',
  intent_relevance_relevant_ads: 'number',
  intent_relevance_chosen_placement: 'string',
  intent_relevance_input_tokens: 'number',
} as const satisfies AxiomOnlyFieldSchema

/** Settlement telemetry deliberately excludes impression, campaign, and
 * advertiser identifiers. The bounded status/reason and amount fields are
 * sufficient for charge and absorption dashboards. */
const ADS_FIRST_PARTY_SETTLEMENT_FIELDS = {
  metric: 'string',
  billing_model: 'string',
  settlement_status: 'string',
  absorbed_reason: 'string',
  amount_cents: 'number',
  balance_cents: 'number',
  duration_ms: 'number',
} as const satisfies AxiomOnlyFieldSchema

const ADS_FIRST_PARTY_TRACKING_FIELDS = {
  provider: 'string',
  surface: 'string',
  placement_id: 'string',
  already_clicked: 'boolean',
  impression_recorded: 'boolean',
  pixel_count: 'number',
  /**
   * COD-365 hygiene. `client_event_id` is the client-minted, per-logical-
   * event UUID (opaque, bounded, never parsed); `deduped` says this request
   * did NOT transition the row, so a transition count is
   * `where deduped == false`. `render_delay_ms` is the client-measured
   * receipt-to-mount delay, clamped and never derived. `opportunity_id` and
   * `creative_version` are copied off the impression row so the event can
   * join the auction and the copy without a database read.
   * `client_family` is derived server-side from the UA; `sample_rate` is the
   * integer denominator, 1 until something samples.
   */
  client_event_id: 'string',
  deduped: 'boolean',
  render_delay_ms: 'number',
  opportunity_id: 'string',
  creative_version: 'number',
  client_family: 'string',
  sample_rate: 'number',
  /**
   * COD-2257: copied off the impression row (`ad_impression.client_app`), so
   * hybrid Desktop's Web-slot views and clicks count as Desktop. Absent on
   * rows written before the column, or with no surface match.
   */
  client_app: 'string',
  /**
   * COD-453. On a first-party CLICK only, and only from a sponsor break: how
   * long the break had been on screen. Absent means the client measured none,
   * which is every inline click. Here as well as on `ads.break_clicked` so the
   * SETTLED click -- the one the ledger actually billed -- carries its own
   * dwell, without a join to a client event that may have been lost.
   */
  dwell_ms: 'number',
} as const satisfies AxiomOnlyFieldSchema

/**
 * A client attempt to acknowledge a first-party unit it mounted. This is an
 * operational transport census, never an attribution record: opaque tokens,
 * identifiers, URLs, bodies, and raw errors are rejected rather than redacted.
 */
export type FirstPartyViewAckTelemetry = FirstPartyViewAckObservation

const FIRST_PARTY_VIEW_ACK_FIELDS = [
  'surface',
  'placement_id',
  'outcome',
  'attempt',
  'duration_ms',
  'client_family',
] as const

/**
 * Fields a NEWER client may add to the exact set above (COD-365). Optional
 * on the check, not appended to the exact set, because a released CLI or
 * Desktop binary still sends the six-field shape and its events must stay
 * valid. Each is still validated when present -- a malformed value rejects
 * the whole event exactly as a malformed required field does.
 */
const FIRST_PARTY_VIEW_ACK_OPTIONAL_FIELDS = [
  'client_event_id',
  'sample_rate',
  // COD-2257: `desktop` | `web`, the app the unit was shown in.
  'client_app',
] as const
const FIRST_PARTY_VIEW_ACK_CLIENT_EVENT_ID_RE = /^[A-Za-z0-9._:-]{1,128}$/

const FIRST_PARTY_VIEW_ACK_PLACEMENTS = new Map<string, string>(
  PLACEMENT_SLOTS.map((slot) => [slot.id, slot.surface]),
)

/**
 * Validate the only telemetry payload a client may send for view
 * acknowledgement. Returning null rejects the entire event: dropping an
 * unsafe field but retaining the count would make malformed client input look
 * like a real rendering signal.
 */
export function createFirstPartyViewAckTelemetry(
  input: unknown,
): FirstPartyViewAckTelemetry | null {
  if (input == null || typeof input !== 'object' || Array.isArray(input)) {
    return null
  }
  const record = input as Record<string, unknown>
  const keys = Object.keys(record)
  const required = new Set<string>(FIRST_PARTY_VIEW_ACK_FIELDS)
  const optional = new Set<string>(FIRST_PARTY_VIEW_ACK_OPTIONAL_FIELDS)
  if (
    keys.some((key) => !required.has(key) && !optional.has(key)) ||
    FIRST_PARTY_VIEW_ACK_FIELDS.some((key) => !(key in record))
  ) {
    return null
  }
  const clientEventId = record.client_event_id
  const sampleRate = record.sample_rate
  const clientApp = record.client_app
  if (
    clientApp !== undefined &&
    !FIRST_PARTY_VIEW_ACK_CLIENT_APPS.includes(
      clientApp as FirstPartyViewAckClientApp,
    )
  ) {
    return null
  }
  if (
    (clientEventId !== undefined &&
      (typeof clientEventId !== 'string' ||
        !FIRST_PARTY_VIEW_ACK_CLIENT_EVENT_ID_RE.test(clientEventId))) ||
    (sampleRate !== undefined &&
      (typeof sampleRate !== 'number' ||
        !Number.isInteger(sampleRate) ||
        sampleRate < 1))
  ) {
    return null
  }

  const surface = record.surface
  const placementId = record.placement_id
  const outcome = record.outcome
  const attempt = record.attempt
  const durationMs = record.duration_ms
  const clientFamily = record.client_family
  if (
    typeof surface !== 'string' ||
    typeof placementId !== 'string' ||
    // Shipped clients still ack under legacy ids (COD-1043): look up by the
    // canonical id, keep the id as sent.
    FIRST_PARTY_VIEW_ACK_PLACEMENTS.get(canonicalPlacementId(placementId)) !==
      surface ||
    !FIRST_PARTY_VIEW_ACK_OUTCOMES.includes(
      outcome as FirstPartyViewAckOutcome,
    ) ||
    typeof attempt !== 'number' ||
    !Number.isInteger(attempt) ||
    attempt < 1 ||
    attempt > 3 ||
    typeof durationMs !== 'number' ||
    !Number.isFinite(durationMs) ||
    durationMs < 0 ||
    durationMs > FIRST_PARTY_VIEW_ACK_MAX_DURATION_MS ||
    !FIRST_PARTY_VIEW_ACK_CLIENT_FAMILIES.includes(
      clientFamily as FirstPartyViewAckClientFamily,
    )
  ) {
    return null
  }
  return {
    surface,
    placement_id: placementId,
    outcome: outcome as FirstPartyViewAckOutcome,
    attempt: attempt as 1 | 2 | 3,
    duration_ms: durationMs,
    client_family: clientFamily as FirstPartyViewAckClientFamily,
    ...(clientEventId !== undefined
      ? { client_event_id: clientEventId as string }
      : {}),
    ...(sampleRate !== undefined ? { sample_rate: sampleRate as number } : {}),
    ...(clientApp !== undefined
      ? { client_app: clientApp as FirstPartyViewAckClientApp }
      : {}),
  }
}

/** Keep the advertiser postback stream safe to aggregate. The authenticated
 * advertiser id correlates integration health; all other fields describe
 * bounded operational dimensions. Emails, hashes and click/event identifiers
 * stay out of Axiom. */
const ADS_EXTERNAL_CONVERSION_POSTBACK_FIELDS = {
  // Which ingress reported: 's2s' (key-authenticated postback) or 'client'
  // (the keyless browser endpoint). Two-valued, never a partner identifier.
  channel: 'string',
  // Server-resolved after authentication, never a request-body field.
  advertiser_id: 'string',
  selected_rail: 'string',
  // Raw canonical field presence, including fields ignored by click-id routing.
  // Presence does not imply the supplied email or hash was valid.
  email_present: 'boolean',
  email_hash_present: 'boolean',
  // Whether canonical `em` contains an accepted SHA-256 digest or digest array.
  email_hash_valid: 'boolean',
  outcome: 'string',
  rejection_reason: 'string',
  // Only on `outcome: 'replay_mismatch'`: which payload fields of a reused
  // event id differ from its first report, comma-joined from the fixed
  // vocabulary below. Field names, never their values.
  replay_mismatch_fields: 'string',
  click_id_shape: 'string',
  event_type: 'string',
  traffic_class: 'string',
  primary_allocation_cohort: 'string',
  settlement_status: 'string',
  charged_cents: 'number',
  duration_ms: 'number',
  // Identity rail only (docs/freebuff-placements-conversions.md §16): how the
  // hashed-email lookup ended — matched | observed_match |
  // observed_bridged_match | unmatched | ambiguous | gated | consent_denied —
  // and 'none' on every click-id row. Bounded by construction; never a
  // digest, never a user.
  match_outcome: 'string',
  // The identity rail's observe-only bridged pass
  // (docs/freebuff-identity-bridging.md, "Phase 3"): matched | unmatched |
  // ambiguous | gated | error, absent when it did not run; which linked
  // address named the matched account (work_email | personal_email |
  // student_email); and on `ambiguous`, how many distinct accounts clicked.
  bridge_outcome: 'string',
  bridge_via: 'string',
  bridge_clickers: 'number',
} as const satisfies AxiomOnlyFieldSchema

function sanitizeExternalConversionPostbackFields(
  record: Record<string, unknown>,
): AxiomOnlyLogEvent['data'] {
  const data = sanitizeAllowlistedFields(
    record,
    ADS_EXTERNAL_CONVERSION_POSTBACK_FIELDS,
  )
  if (
    typeof data.click_id_shape === 'string' &&
    !(ADS_EXTERNAL_CONVERSION_CLICK_ID_SHAPES as readonly string[]).includes(
      data.click_id_shape,
    )
  ) {
    delete data.click_id_shape
  }
  if (
    typeof data.selected_rail === 'string' &&
    !(ADS_EXTERNAL_CONVERSION_SELECTED_RAILS as readonly string[]).includes(
      data.selected_rail,
    )
  ) {
    delete data.selected_rail
  }
  if (
    typeof data.replay_mismatch_fields === 'string' &&
    !data.replay_mismatch_fields
      .split(',')
      .every((field) =>
        (
          ADS_EXTERNAL_CONVERSION_REPLAY_MISMATCH_FIELDS as readonly string[]
        ).includes(field),
      )
  ) {
    delete data.replay_mismatch_fields
  }
  return data
}

const ADS_CAMPAIGN_INGRESS_EVIDENCE_FIELDS = {
  evidence_version: 'string',
  evidence_id: 'string',
  advertiser_id: 'string',
  campaign_id: 'string',
  campaign_config_revision: 'number',
  binding_status: 'string',
  outcome: 'string',
  rail: 'string',
  traffic_class: 'string',
  traffic_class_version: 'string',
} as const satisfies AxiomOnlyFieldSchema

const ADS_MCP_TOOL_CALL_FIELDS = {
  advertiser_id: 'string',
  key_id: 'string',
  tool: 'string',
  outcome: 'string',
  error_code: 'string',
  duration_ms: 'number',
} as const satisfies AxiomOnlyFieldSchema

const PAID_API_REQUEST_FIELDS = {
  /** Our request id, echoed to the client as `x-request-id`. */
  request_id: 'string',
  api_key_id: 'string',
  account_id: 'string',
  /** The public model id the client asked for. */
  model: 'string',
  /** The provider that served (or last failed) the request. */
  provider: 'string',
  provider_request_id: 'string',
  /** success | rejected | unavailable | upstream_error | client_abort | internal_error */
  outcome: 'string',
  http_status: 'number',
  error_code: 'string',
  /** settled | pending | released | none -- what happened to the reservation. */
  billing_state: 'string',
  billing_reason: 'string',
  attempts: 'number',
  stream: 'boolean',
  input_tokens: 'number',
  cached_input_tokens: 'number',
  /** Cache-write input, sent only when nonzero; part of input_tokens. */
  cache_write_input_tokens: 'number',
  output_tokens: 'number',
  reasoning_tokens: 'number',
  upstream_cost_micros: 'number',
  charged_micros: 'number',
  latency_ms: 'number',
  ttft_ms: 'number',
  /** HTTP status the provider returned on the last attempt, when it answered. */
  upstream_status: 'number',
  /** timeout | transport | http | error_body | client_abort | settlement ... */
  failure_kind: 'string',
  /** True when the route was refused because a provider circuit was open. */
  circuit_open: 'boolean',
  /** First 12 hex of sha256(key) on invalid_api_key; matches secret_hash. */
  api_key_digest_prefix: 'string',
} as const satisfies AxiomOnlyFieldSchema

const ADS_ADVERTISER_REPORTING_READ_FIELDS = {
  advertiser_id: 'string',
  key_id: 'string',
  endpoint: 'string',
  range_days: 'number',
  rows: 'number',
  duration_ms: 'number',
  outcome: 'string',
} as const satisfies AxiomOnlyFieldSchema

/** The refusal census. Bounded producer-encoded labels only; the closed
 *  `reason` enum lives beside the limiter that produces it. */
const ADS_REQUEST_REJECTED_FIELDS = {
  route: 'string',
  rail: 'string',
  reason: 'string',
  limiter_backend: 'string',
  /** True in the `observe` phase: the request was SERVED and this records the
   *  verdict enforcement would have produced. */
  would_limit: 'boolean',
} as const satisfies AxiomOnlyFieldSchema

/**
 * The three SPONSOR-BREAK client events (COD-453). One allowlist for all
 * three: they share a subject -- one break, on one placement, for one person
 * in one arm -- and splitting them into three near-identical tables is how the
 * shown/closed pair drifts until a close cannot be matched to its show.
 *
 * Every field is a scalar and none of them identifies anybody:
 * `campaign_label` is the opaque allocation label the census already uses, and
 * no campaign id, advertiser id, creative text, url or user id may enter here.
 */
const ADS_SPONSOR_BREAK_FIELDS = {
  placement_id: 'string',
  surface: 'string',
  /** `showcase` (historically also `spotlight` | `intermission`). */
  format: 'string',
  sponsor_break_arm: 'string',
  policy_provenance: 'string',
  showcase_arm: 'string',
  campaign_label: 'string',
  creative_version: 'number',
  opportunity_id: 'string',
  /** `ads.break_shown` only. `turn_completed` today. */
  trigger: 'string',
  /** `ads.break_closed` only; the closed method vocabulary. */
  method: 'string',
  /**
   * How long the break held the screen, clamped to an hour. Absent means
   * UNKNOWN and is never reconstructed from timestamps -- the same rule
   * `render_delay_ms` follows.
   */
  dwell_ms: 'number',
  dismiss_lock_ms: 'number',
  lock_completed: 'boolean',
  // COD-365 hygiene, required on every client ads event by the CI guard.
  client_event_id: 'string',
  client_family: 'string',
  sample_rate: 'number',
} as const satisfies AxiomOnlyFieldSchema

export const ADS_SPONSOR_BREAK_FIELD_NAMES: readonly string[] = Object.keys(
  ADS_SPONSOR_BREAK_FIELDS,
)

export type AxiomOnlyLogEvent = {
  event:
    | typeof CONTEXT_PRUNING_COMPLETED_EVENT
    | typeof STREAM_RECOVERY_EVENT
    | typeof FILE_WRITE_GUARD_EVENT
    | typeof TOOL_CALL_REPAIR_EVENT
    | typeof TOOL_CALL_WRITE_EVENT
    | typeof TERMINAL_COMMAND_TIMING_EVENT
    | typeof MECHANICAL_COMPACTION_SKIPPED_EVENT
    | typeof CONTEXT_COMPACTION_COMPLETED_EVENT
    | typeof COMPACTION_FOLLOWUP_EVENT
    | typeof COMPACTION_SUMMARY_EVENT
    | typeof TURN_REVIEW_EVENT
    | typeof COMPACTION_ATTEMPT_EVENT
    | typeof COMPACTION_REQUEST_USAGE_EVENT
    | typeof COMPACTION_FIRST_OUTPUT_EVENT
    | typeof TODO_PROGRESS_REMINDER_EVENT
    | typeof FILE_EDIT_LOOP_EVENT
    | typeof ADS_FETCH_COMPLETED_EVENT
    | typeof ADS_FIRST_PARTY_DECISION_EVENT
    | typeof ADS_FIRST_PARTY_SETTLEMENT_EVENT
    | typeof ADS_FIRST_PARTY_VIEW_ACK_EVENT
    | typeof ADS_FIRST_PARTY_CLICK_RECORDED_EVENT
    | typeof ADS_FIRST_PARTY_IMPRESSION_RECORDED_EVENT
    | typeof ADS_EXTERNAL_CONVERSION_POSTBACK_EVENT
    | typeof ADS_CAMPAIGN_INGRESS_EVIDENCE_EVENT
    | typeof ADS_ADVERTISER_REPORTING_READ_EVENT
    | typeof ADS_MCP_TOOL_CALL_EVENT
    | typeof AD_CLICK_IVT_SCORED_EVENT
    | typeof PAID_API_REQUEST_EVENT
    | typeof ADS_REQUEST_REJECTED_EVENT
    | typeof ADS_SHOWCASE_PRESENTED_EVENT
    | SponsorBreakEvent
  data: Record<string, string | number | boolean | null | string[]>
}

/** Keep only the allowlisted keys whose value matches the declared type
 *  (strings truncated); everything else is dropped. */
function sanitizeAllowlistedFields(
  record: Record<string, unknown>,
  fields: AxiomOnlyFieldSchema,
): Record<string, string | number | boolean> {
  const sanitized: Record<string, string | number | boolean> = {}
  for (const [key, expectedType] of Object.entries(fields)) {
    const value = record[key]
    if (typeof value !== expectedType) continue
    if (typeof value === 'string') {
      sanitized[key] = value.slice(0, 200)
    } else if (typeof value === 'number' && Number.isFinite(value)) {
      sanitized[key] = value
    } else if (typeof value === 'boolean') {
      sanitized[key] = value
    }
  }
  return sanitized
}

/**
 * Return a sanitized Axiom-only event, or null for ordinary logger payloads.
 * The event name comes from `data.axiomEvent` (the in-process marker set at
 * the log call site) or the `event` param (the wire-format field a caller
 * already extracted, e.g. the server-side sink re-checking a persisted
 * `LogRow`). Unknown keys and unexpected value types are deliberately
 * discarded.
 *
 * Matched by exact equality (not a lookup keyed on the caller-supplied name)
 * so a value like 'constructor' can't resolve through an object's prototype.
 */
export function getAxiomOnlyLogEvent(
  data: unknown,
  event?: string | null,
): AxiomOnlyLogEvent | null {
  const record =
    data != null && typeof data === 'object' && !Array.isArray(data)
      ? (data as Record<string, unknown>)
      : {}
  const eventName =
    typeof record.axiomEvent === 'string' ? record.axiomEvent : event

  if (eventName === CONTEXT_PRUNING_COMPLETED_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(record, CONTEXT_PRUNING_FIELDS),
    }
  }
  if (eventName === STREAM_RECOVERY_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(record, STREAM_RECOVERY_FIELDS),
    }
  }
  if (eventName === FILE_WRITE_GUARD_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(record, FILE_WRITE_GUARD_FIELDS),
    }
  }
  if (eventName === TOOL_CALL_REPAIR_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(record, TOOL_CALL_REPAIR_FIELDS),
    }
  }
  if (eventName === TOOL_CALL_WRITE_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(record, TOOL_CALL_WRITE_FIELDS),
    }
  }
  if (eventName === TERMINAL_COMMAND_TIMING_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(record, TERMINAL_COMMAND_TIMING_FIELDS),
    }
  }
  if (eventName === MECHANICAL_COMPACTION_SKIPPED_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(
        record,
        MECHANICAL_COMPACTION_SKIPPED_FIELDS,
      ),
    }
  }
  if (eventName === CONTEXT_COMPACTION_COMPLETED_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(
        record,
        CONTEXT_COMPACTION_COMPLETED_FIELDS,
      ),
    }
  }
  if (eventName === COMPACTION_FOLLOWUP_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(record, COMPACTION_FOLLOWUP_FIELDS),
    }
  }
  if (eventName === COMPACTION_SUMMARY_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(record, COMPACTION_SUMMARY_FIELDS),
    }
  }
  if (eventName === TURN_REVIEW_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(record, TURN_REVIEW_FIELDS),
    }
  }
  if (eventName === COMPACTION_REQUEST_USAGE_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(record, COMPACTION_REQUEST_USAGE_FIELDS),
    }
  }
  if (eventName === COMPACTION_ATTEMPT_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(record, COMPACTION_ATTEMPT_FIELDS),
    }
  }
  if (eventName === COMPACTION_FIRST_OUTPUT_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(record, {
        ...COMPACTION_CORRELATION_FIELDS,
        agent_run_id: 'string',
        model: 'string',
        duration_ms: 'number',
        idle_return: 'boolean',
      }),
    }
  }
  if (eventName === FILE_EDIT_LOOP_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(record, FILE_EDIT_LOOP_FIELDS),
    }
  }
  if (eventName === TODO_PROGRESS_REMINDER_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(record, TODO_PROGRESS_REMINDER_FIELDS),
    }
  }
  if (eventName === ADS_FETCH_COMPLETED_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(record, ADS_FETCH_COMPLETED_FIELDS),
    }
  }
  if (eventName === ADS_FIRST_PARTY_DECISION_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(record, ADS_FIRST_PARTY_DECISION_FIELDS),
    }
  }
  if (eventName === ADS_FIRST_PARTY_SETTLEMENT_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(
        record,
        ADS_FIRST_PARTY_SETTLEMENT_FIELDS,
      ),
    }
  }
  if (eventName === ADS_FIRST_PARTY_VIEW_ACK_EVENT) {
    // `axiomEvent` is the in-process marker only; it is not telemetry data.
    const { axiomEvent: _axiomEvent, ...payload } = record
    const telemetry = createFirstPartyViewAckTelemetry(payload)
    return telemetry ? { event: eventName, data: { ...telemetry } } : null
  }
  if (
    eventName === ADS_FIRST_PARTY_CLICK_RECORDED_EVENT ||
    eventName === ADS_FIRST_PARTY_IMPRESSION_RECORDED_EVENT
  ) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(record, ADS_FIRST_PARTY_TRACKING_FIELDS),
    }
  }
  if (eventName === ADS_REQUEST_REJECTED_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(record, ADS_REQUEST_REJECTED_FIELDS),
    }
  }
  if (eventName === ADS_SHOWCASE_PRESENTED_EVENT) {
    const data =
      createGravityShowcasePresentationTelemetry(record) ??
      createWebShowcasePresentationTelemetry(record)
    // Keep the event inside the restricted branch even when malformed. The
    // sink treats `null` as an ordinary row and would otherwise retain the raw
    // client payload that failed validation.
    return { event: eventName, data: data ?? {} }
  }
  if (
    eventName === ADS_BREAK_SHOWN_EVENT ||
    eventName === ADS_BREAK_CLOSED_EVENT ||
    eventName === ADS_BREAK_CLICKED_EVENT
  ) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(record, ADS_SPONSOR_BREAK_FIELDS),
    }
  }
  if (eventName === ADS_EXTERNAL_CONVERSION_POSTBACK_EVENT) {
    return {
      event: eventName,
      data: sanitizeExternalConversionPostbackFields(record),
    }
  }
  if (eventName === ADS_CAMPAIGN_INGRESS_EVIDENCE_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(
        record,
        ADS_CAMPAIGN_INGRESS_EVIDENCE_FIELDS,
      ),
    }
  }
  if (eventName === ADS_ADVERTISER_REPORTING_READ_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(
        record,
        ADS_ADVERTISER_REPORTING_READ_FIELDS,
      ),
    }
  }
  if (eventName === ADS_MCP_TOOL_CALL_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(record, ADS_MCP_TOOL_CALL_FIELDS),
    }
  }
  if (eventName === AD_CLICK_IVT_SCORED_EVENT) {
    return {
      event: eventName,
      data: sanitizeAdClickIvtScoredFields(record),
    }
  }
  if (eventName === PAID_API_REQUEST_EVENT) {
    return {
      event: eventName,
      data: sanitizeAllowlistedFields(record, PAID_API_REQUEST_FIELDS),
    }
  }
  return null
}

/**
 * COD-365 hygiene contract, exported for the CI guard in
 * `__tests__/axiom-only-log.test.ts`: every ads event allowlist this module
 * owns for CLIENT-emitted events must carry these keys, and an unsampled
 * producer emits `sample_rate: 1`. `ADS_FETCH_COMPLETED_FIELDS` is a server
 * event owned by the rail slice (COD-369): it carries `sample_rate` already
 * and is deliberately outside this guard until it also carries
 * `client_family`, at which point the guard widens to
 * `ADS_FETCH_COMPLETED_FIELD_NAMES`.
 */
export const ADS_CLIENT_EVENT_HYGIENE_FIELDS = [
  'client_event_id',
  'client_family',
  'sample_rate',
] as const
export const ADS_FIRST_PARTY_TRACKING_FIELD_NAMES: readonly string[] =
  Object.keys(ADS_FIRST_PARTY_TRACKING_FIELDS)
export const FIRST_PARTY_VIEW_ACK_FIELD_NAMES: readonly string[] = [
  ...FIRST_PARTY_VIEW_ACK_FIELDS,
  ...FIRST_PARTY_VIEW_ACK_OPTIONAL_FIELDS,
]
