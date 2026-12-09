import { parseAgentId } from '../util/agent-id-parsing'

import {
  FREEBUFF_GEMINI_PRO_AGENT_IDS,
  FREEBUFF_GEMINI_THINKER_AGENT_ID,
} from './freebuff-gemini-thinker'
import {
  FALLBACK_FREEBUFF_MODEL_ID,
  FREEBUFF_DEEPSEEK_V4_FLASH_FAST_MODEL_ID,
  FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID,
  FREEBUFF_DEEPSEEK_V4_PRO_MODEL_ID,
  FREEBUFF_FABLE_5_1_MODEL_ID,
  FREEBUFF_GEMINI_38_FLASH_MODEL_ID,
  FREEBUFF_GEMINI_PRO_MODEL_ID,
  FREEBUFF_GLM_V52_MODEL_ID,
  FREEBUFF_GLM_V53_FLASH_MODEL_ID,
  FREEBUFF_GPT_5_6_LUNA_MODEL_ID,
  FREEBUFF_GPT_6_LUNA_MODEL_ID,
  FREEBUFF_GPT_61_SOL_MODEL_ID,
  FREEBUFF_GPT_61_TERRA_MODEL_ID,
  FREEBUFF_GEMINI_4_ARGON_MODEL_ID,
  FREEBUFF_DEEPSEEK_V41_FLASH_MODEL_ID,
  FREEBUFF_GLM_V53_MODEL_ID,
  FREEBUFF_GPT_6_SOL_MODEL_ID,
  FREEBUFF_GPT_6_SOL_PRO_MODEL_ID,
  FREEBUFF_GPT_6_LUNA_PRO_MODEL_ID,
  FREEBUFF_GPT_6_ASTRA_MODEL_ID,
  FREEBUFF_GPT_6_ASTRA_PRO_MODEL_ID,
  FREEBUFF_GPT_5_6_SOL_MODEL_ID,
  FREEBUFF_GPT_5_6_SOL_PRO_MODEL_ID,
  FREEBUFF_GPT_5_6_TERRA_MODEL_ID,
  FREEBUFF_GPT_5_6_TERRA_PRO_MODEL_ID,
  FREEBUFF_GPT_5_6_LUNA_PRO_MODEL_ID,
  FREEBUFF_GPT_5_5_MODEL_ID,
  FREEBUFF_GPT_5_5_PRO_MODEL_ID,
  FREEBUFF_GPT_5_4_PRO_MODEL_ID,
  FREEBUFF_O3_PRO_MODEL_ID,
  FREEBUFF_CLAUDE_OPUS_5_5_MODEL_ID,
  FREEBUFF_CLAUDE_OPUS_5_MODEL_ID,
  FREEBUFF_CLAUDE_SONNET_5_MODEL_ID,
  FREEBUFF_CLAUDE_OPUS_4_8_MODEL_ID,
  FREEBUFF_CLAUDE_SONNET_4_6_MODEL_ID,
  FREEBUFF_QWEN3_8_MAX_PRIME_MODEL_ID,
  FREEBUFF_QWEN3_8_MAX_0902_MODEL_ID,
  FREEBUFF_QWEN3_8_FLASH_MODEL_ID,
  FREEBUFF_QWEN3_8_27B_MODEL_ID,
  FREEBUFF_QWEN3_7_MAX_MODEL_ID,
  FREEBUFF_QWEN3_7_PLUS_MODEL_ID,
  FREEBUFF_QWEN3_6_MAX_PREVIEW_MODEL_ID,
  FREEBUFF_QWEN3_6_PLUS_MODEL_ID,
  FREEBUFF_GROK_4_7_MODEL_ID,
  FREEBUFF_GROK_4_6_MODEL_ID,
  FREEBUFF_GROK_4_5_MODEL_ID,
  FREEBUFF_GROK_4_20_MODEL_ID,
  FREEBUFF_GEMINI_3_7_FLASH_MODEL_ID,
  FREEBUFF_GEMINI_3_6_FLASH_MODEL_ID,
  FREEBUFF_GEMINI_3_5_FLASH_MODEL_ID,
  FREEBUFF_KIMI_K3_MODEL_ID,
  FREEBUFF_GLM_5_3_PRIME_MODEL_ID,
  FREEBUFF_GLM_5_3_FLASHX_MODEL_ID,
  FREEBUFF_GLM_5_TURBO_MODEL_ID,
  FREEBUFF_MISTRAL_LARGE_MODEL_ID,
  FREEBUFF_CODESTRAL_2508_MODEL_ID,
  FREEBUFF_LLAMA_4_MAVERICK_MODEL_ID,
  FREEBUFF_KIMI_K3_ECO_MODEL_ID,
  FREEBUFF_GPT_5_6_LUNA_ES_MODEL_ID,
  FREEBUFF_MINIMAX_M3_MODEL_ID,
  FREEBUFF_MUSE_SPARK_12_CONTRIBUTOR_MODEL_ID,
  FREEBUFF_MUSE_SPARK_13_CONTRIBUTOR_MODEL_ID,
  FREEBUFF_OX_ALPHA_MODEL_ID,
  FREEBUFF_SOLAR_MINI_4_MODEL_ID,
  FREEBUFF_SOLAR_PRO_4_MODEL_ID,
  FREEBUFF_SPACE_BUNNY_ALPHA_MODEL_ID,
  LIMITED_FREEBUFF_MODEL_ID,
  FREEBUFF_MIMO_V25_MODEL_ID,
  FREEBUFF_MIMO_V26_PRO_MODEL_ID,
} from './freebuff-models'
import {
  GEMINI_3_1_FLASH_LITE_MODEL_ID,
  GEMINI_3_5_FLASH_LITE_MODEL_ID,
} from './gemini'

import type { CostMode } from './model-config'

/**
 * The cost mode that indicates FREE mode.
 * Only allowlisted agent+model combinations cost 0 credits in this mode.
 */
export const FREE_COST_MODE = 'free' as const

/**
 * The root agent family Freebuff Desktop's hosted (codebuff) harness runs every
 * thread turn under (see freebuff-desktop thread-agent.ts). Unlike the CLI — which
 * has one root id per model (`base2-free-<model>`) — the desktop root ids support
 * every picker model and vary only by execution mode. They are first-party
 * free-mode roots just like `base2-free*`, so they are listed in
 * FREEBUFF_ROOT_AGENT_IDS below and carry the "You are Buffy" CLI marker in their
 * system prompts so they pass requestHasFreebuffSystemMarker.
 */
export const FREEBUFF_DESKTOP_THREAD_AGENT_ID = 'freebuff-desktop-thread'

/**
 * The root Freebuff Desktop's AUTO-RUN decider runs under: the agent that picks
 * what a tab on Auto does next when a turn ends with nothing queued (see
 * freebuff-desktop/src/server/services/mission.ts). It is not the working
 * agent — it never edits files or runs commands, it only chooses the next input.
 *
 * It is a first-party free-mode ROOT for the same reason the thread agent is,
 * and it has to be one: a decision is made BETWEEN turns, so there is no running
 * root for it to hang off and the subagent hierarchy gate would 403 it. Before
 * it was listed here it fell through to the metered path and 402'd
 * ("Out of credits") for the entire free-mode population, which is most of
 * Desktop — auto-run simply never produced a next step for them.
 *
 * One id for every model, like the thread roots: the decision runs on whatever
 * model the tab's turns run on, which is also the model its free session was
 * admitted with. Anything else would 403 with `session_model_mismatch`.
 */
export const FREEBUFF_DESKTOP_AUTORUN_AGENT_ID = 'freebuff-desktop-autorun'

/**
 * The root the project-understanding agent runs under: a read-only agent that looks over
 * the project a Desktop session is working in and fills in the
 * backend's project-understanding template (common/src/project-understanding/). It
 * never edits files or runs commands.
 *
 * A first-party free-mode ROOT for the auto-run decider's reason: it runs
 * beside a turn, not inside one, so there is no running root for it to hang
 * off and the subagent hierarchy gate would 403 it. Unlike the decider it is
 * pinned to one cheap model, whatever the session's model is: see
 * isFreebuffHelperOnSessionModel.
 */
export const FREEBUFF_PROJECT_UNDERSTANDING_AGENT_ID = 'freebuff-project-understanding'

/**
 * The one model the project-understanding agent asks for, on every surface:
 * GPT-6 Luna with reasoning off, on Respan (one-provider-then-deepseek.ts in
 * web; DeepSeek V4.1 Flash served every Freebuff Luna request from 2026-10-30
 * to 11-05, see docs/freebuff-project-understanding.md).
 */
export const FREEBUFF_PROJECT_UNDERSTANDING_MODEL_ID =
  FREEBUFF_GPT_6_LUNA_MODEL_ID

/**
 * Suffix for the base3 desktop roots. The single-loop agent is a different
 * agent with a different cost profile, so it gets its own root ids: spend and
 * run counts split by `agent_id` in the DB, which is what makes a base2 vs
 * base3 comparison possible while both are live across a staggered client
 * rollout. Without it the two blend into one id and neither can be measured.
 */
export const FREEBUFF_DESKTOP_THREAD_V3_SUFFIX = 'v3'

export function getFreebuffDesktopThreadAgentId(
  executionMode: 'local' | 'worktree',
  agentGeneration: 'base2' | 'base3' = 'base2',
): string {
  const base = `${FREEBUFF_DESKTOP_THREAD_AGENT_ID}-${executionMode}`
  return agentGeneration === 'base3'
    ? `${base}-${FREEBUFF_DESKTOP_THREAD_V3_SUFFIX}`
    : base
}

/**
 * Desktop originally shipped with the unsuffixed root id. Local/worktree
 * execution modes use distinct ids for trace and cache identity, while the
 * unsuffixed id remains accepted for older Desktop clients.
 */
export const FREEBUFF_DESKTOP_THREAD_AGENT_IDS = [
  FREEBUFF_DESKTOP_THREAD_AGENT_ID,
  getFreebuffDesktopThreadAgentId('local'),
  getFreebuffDesktopThreadAgentId('worktree'),
  getFreebuffDesktopThreadAgentId('local', 'base3'),
  getFreebuffDesktopThreadAgentId('worktree', 'base3'),
] as const

/**
 * The fast-mode root and the base3-fast worker subagent (agents/base3-fast.ts).
 * Since 2026-10-30 the root is Flash's base3 root on the fast model; until
 * then it ran the base3-fast fan-out (parallel code-searchers, and workers
 * that inherit its prompt and history). Both ids stay registered because
 * released CLI and Desktop builds still run that fan-out: the worker is pinned
 * to the fast model — it must be, or the session gate answers
 * session_model_mismatch — and allowlisted below like every free-mode subagent.
 */
export const FREEBUFF_BASE3_FAST_AGENT_ID = 'base3-fast-free-deepseek-flash'
export const FREEBUFF_BASE3_FAST_WORKER_AGENT_ID =
  'base3-fast-worker-deepseek-flash'

/**
 * The subagent a Freebuff Projects account's Desktop and Cloud threads may
 * spawn, up to FREEBUFF_PROJECTS_MAX_LIVE_SUBAGENTS at once (agents/projects-subagent.ts). It runs
 * its root's model with the root's prompt and history, has the root's coding
 * tools, and may spawn more of itself. The Projects allowlist only:
 * the completions route refuses this id for anyone else
 * (web/src/server/desktop-cloud/projects-access.ts), whatever a client sends.
 */
export const FREEBUFF_PROJECTS_SUBAGENT_ID = 'freebuff-projects-subagent'

/**
 * The auditor the Cloud root of an account allowed Ultra may spawn: on a turn
 * at Ultra effort, one at a time, up to three times, or whenever the user asks
 * for an audit (web/src/server/desktop-cloud/ultra.ts). It runs its root's
 * model with the root's prompt and history, may read and run but not edit,
 * and reports the four-dimension audit back to the root, which makes the
 * fixes.
 */
export const FREEBUFF_AUDITOR_AGENT_ID = 'freebuff-auditor'

/**
 * Most Projects subagents one root run may have running at once, nested ones
 * included (Owen, 2026-10-10: "a cap of like 10-15, not actually unlimited"; then "even for admin we should cap at like 20").
 * The agent runtime refuses a spawn past it (spawn-agents.ts); every
 * spawn_agents call is separately held to MAX_SPAWN_AGENTS_PER_CALL.
 */
export const FREEBUFF_PROJECTS_MAX_LIVE_SUBAGENTS = 20

/**
 * The Freebuff Web and Cloud roots that run the base3 single-loop harness
 * (agents/base3.ts): no subagents, no reviewer, windowed file reads, mechanical
 * compaction instead of a context-pruner spawn. One per selectable model,
 * because a bundled agent's model comes from its definition, not the request.
 *
 * Separate ids rather than a flag on the `base2-free-*` roots, for the reason
 * the desktop took a `-v3` suffix: spend and run counts split by `agent_id` in
 * the DB, which is what makes a base2 vs base3 comparison possible. The base2
 * roots stay registered either way — a session admitted under one keeps
 * resolving, and the FREEBUFF_BASE3_HARNESS_DISABLED kill switch routes new
 * turns back to them without a deploy.
 *
 * Every key here must also be a key of the web bundle's
 * FREEBUFF_MODEL_TO_AGENT_ID (freebuff_bundled_agents.ts asserts it): a model
 * whose base3 twin is missing resolves to the FALLBACK model's root instead,
 * and that root's allowlist rejects the requested model with
 * free_mode_invalid_agent_model.
 */
export const FREEBUFF_WEB_BASE3_AGENT_ID_BY_MODEL: Record<string, string> = {
  [FREEBUFF_DEEPSEEK_V4_PRO_MODEL_ID]: 'base3-free-deepseek',
  [FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID]: 'base3-free-deepseek-flash',
  // Fast mode: Flash's base3 root on the fast lane, under the id it had while
  // it ran the base3-fast fan-out (agents/base3-fast.ts).
  [FREEBUFF_DEEPSEEK_V4_FLASH_FAST_MODEL_ID]: FREEBUFF_BASE3_FAST_AGENT_ID,
  [FREEBUFF_MIMO_V25_MODEL_ID]: 'base3-free-mimo',
  [FREEBUFF_MIMO_V26_PRO_MODEL_ID]: 'base3-free-mimo-2-6-pro',
  [FREEBUFF_MINIMAX_M3_MODEL_ID]: 'base3-free-minimax-m3',
  [FREEBUFF_GPT_5_6_LUNA_MODEL_ID]: 'base3-free-luna',
  [FREEBUFF_GPT_6_LUNA_MODEL_ID]: 'base3-free-luna-6',
  [FREEBUFF_GPT_61_SOL_MODEL_ID]: 'base3-free-gpt-6-1-sol',
  [FREEBUFF_GPT_61_TERRA_MODEL_ID]: 'base3-free-gpt-6-1-terra',
  [FREEBUFF_GEMINI_4_ARGON_MODEL_ID]: 'base3-free-gemini-4-argon',
  [FREEBUFF_GLM_V52_MODEL_ID]: 'base3-free-glm',
  [FREEBUFF_GLM_V53_FLASH_MODEL_ID]: 'base3-free-glm-5-3-flash',
  [FREEBUFF_KIMI_K3_ECO_MODEL_ID]: 'base3-free-kimi-k3-eco',
  [FREEBUFF_GPT_5_6_LUNA_ES_MODEL_ID]: 'base3-free-luna-es',
  // 1.3 is the live row. 1.2 left every picker on 2026-09-28 and this entry
  // stays because released CLI and Desktop binaries still send it (paid-only).
  [FREEBUFF_MUSE_SPARK_12_CONTRIBUTOR_MODEL_ID]: 'base3-free-muse-spark',
  [FREEBUFF_MUSE_SPARK_13_CONTRIBUTOR_MODEL_ID]: 'base3-free-muse-spark-1-3',
  [FREEBUFF_OX_ALPHA_MODEL_ID]: 'base3-free-ox-alpha',
  [FREEBUFF_SOLAR_PRO_4_MODEL_ID]: 'base3-free-solar-pro4',
  [FREEBUFF_SOLAR_MINI_4_MODEL_ID]: 'base3-free-solar-mini4',
  [FREEBUFF_SPACE_BUNNY_ALPHA_MODEL_ID]: 'base3-free-space-bunny-alpha',
  [FREEBUFF_GEMINI_38_FLASH_MODEL_ID]: 'base3-free-gemini-3-8-flash',
}

/**
 * The Freebuff CLI roots that run the base3 single-loop harness (agents/
 * base3-free-*.ts), one per model the CLI picker can select.
 *
 * Deliberately the SAME ids as the Web map above wherever the two surfaces
 * offer the same model. That is the established shape for `base2-free-*` — the
 * CLI ships its definition compiled into the binary, Web ships its own copy
 * from the Convex bundle, and the two are told apart in the DB by
 * `message.surface`, not by agent id. Splitting them would double the id space
 * for no analysis that `surface` does not already answer.
 *
 * Kept as its own map rather than folded into the Web one because the model
 * sets genuinely differ in both directions: Web offers Kimi K3 Eco and GPT-5.6
 * Luna-ES, which no CLI build can select; the CLI offers Claude Fable 5.1 on
 * base2, which Web never surfaces. (Muse Spark was Web-only until 2026-09-04;
 * both versions are in both maps now.) `freebuff_bundled_agents.test.ts` asserts the Web
 * map covers exactly the Web base2 models, so a CLI-only model added there
 * would fail that parity check for the wrong reason.
 */
export const FREEBUFF_CLI_BASE3_AGENT_ID_BY_MODEL: Record<string, string> = {
  [FREEBUFF_DEEPSEEK_V4_PRO_MODEL_ID]: 'base3-free-deepseek',
  [FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID]: 'base3-free-deepseek-flash',
  // Fast mode: the same root id on both surfaces (see the Web map).
  [FREEBUFF_DEEPSEEK_V4_FLASH_FAST_MODEL_ID]: FREEBUFF_BASE3_FAST_AGENT_ID,
  [FREEBUFF_MIMO_V25_MODEL_ID]: 'base3-free-mimo',
  [FREEBUFF_MIMO_V26_PRO_MODEL_ID]: 'base3-free-mimo-2-6-pro',
  [FREEBUFF_MINIMAX_M3_MODEL_ID]: 'base3-free-minimax-m3',
  [FREEBUFF_GPT_5_6_LUNA_MODEL_ID]: 'base3-free-luna',
  [FREEBUFF_GPT_6_LUNA_MODEL_ID]: 'base3-free-luna-6',
  [FREEBUFF_GPT_61_SOL_MODEL_ID]: 'base3-free-gpt-6-1-sol',
  [FREEBUFF_GPT_61_TERRA_MODEL_ID]: 'base3-free-gpt-6-1-terra',
  [FREEBUFF_GEMINI_4_ARGON_MODEL_ID]: 'base3-free-gemini-4-argon',
  [FREEBUFF_GLM_V52_MODEL_ID]: 'base3-free-glm',
  [FREEBUFF_GLM_V53_FLASH_MODEL_ID]: 'base3-free-glm-5-3-flash',
  // Ox Alpha reached CLI and Desktop on 2026-08-24. The WEB map above has
  // pointed at the same root id since 2026-08-20; both surfaces share it, which
  // is the arrangement described in docs/freebuff-base3-harness.md.
  [FREEBUFF_OX_ALPHA_MODEL_ID]: 'base3-free-ox-alpha',
  [FREEBUFF_SOLAR_PRO_4_MODEL_ID]: 'base3-free-solar-pro4',
  [FREEBUFF_SOLAR_MINI_4_MODEL_ID]: 'base3-free-solar-mini4',
  [FREEBUFF_SPACE_BUNNY_ALPHA_MODEL_ID]: 'base3-free-space-bunny-alpha',
  // Gemini 3.8 Flash reached every surface on 2026-09-03, sharing its root id
  // with the Web map above like every other model both surfaces offer.
  [FREEBUFF_GEMINI_38_FLASH_MODEL_ID]: 'base3-free-gemini-3-8-flash',
  // Muse Spark 1.3 did the same on 2026-09-04.
  [FREEBUFF_MUSE_SPARK_12_CONTRIBUTOR_MODEL_ID]: 'base3-free-muse-spark',
  [FREEBUFF_MUSE_SPARK_13_CONTRIBUTOR_MODEL_ID]: 'base3-free-muse-spark-1-3',
}

/**
 * The CLI's catalog root: the one base3 root a catalog-aware CLI runs for
 * EVERY model, whose definition it builds at runtime from the server catalog
 * row (createBase3CliRoot with the row's handle as the model). Its request
 * `model` is always a catalog handle, which the server resolves; it admits no
 * plain model id at all (FREE_MODE_AGENT_MODELS lists none for it).
 */
export const FREEBUFF_CLI_CATALOG_ROOT_AGENT_ID = 'base3-free-catalog'

/** Every base3 root id, whichever surface registered it. */
export const FREEBUFF_BASE3_AGENT_IDS: ReadonlySet<string> = new Set([
  ...Object.values(FREEBUFF_WEB_BASE3_AGENT_ID_BY_MODEL),
  ...Object.values(FREEBUFF_CLI_BASE3_AGENT_ID_BY_MODEL),
  FREEBUFF_CLI_CATALOG_ROOT_AGENT_ID,
])

/**
 * The Freebuff Cloud custom-stack planner roots, and the models they are pinned
 * to. There is one variant per model because a bundled agent's model comes from
 * its definition, not from the request.
 *
 * BOTH TIERS PLAN ON THE UNLIMITED MODEL, and they converged again on
 * 2026-08-18. The planner followed DeepSeek V4 Flash onto the premium pool for
 * a few hours and was moved straight off it, because being OUT of that pool is
 * the property this agent is designed around: a planner turn never touches a
 * sandbox, so a premium-pooled planner would let an ordinary user spend their
 * day's sessions without building anything. It tracked FALLBACK_FREEBUFF_MODEL_ID
 * until 2026-11-08 and is pinned now (CLOUD_MODEL_ID above).
 *
 * With the two variants sharing a model there is nothing to route on, so
 * cloudPlannerAgentIdForModel returns the primary for both — see the guard
 * there, which exists because the naive comparison sends every full-access turn
 * to the LIMITED root the moment the models agree.
 *
 * Exported so the agent definitions, the planner UI's forced model, and the
 * "Start building" hand-off all read one set of values. They must agree: the
 * planner admits a free session bound to its model, and a turn resolved to a
 * different model is rejected with session_model_mismatch.
 */
// Pinned to MiMo v2.6 Flash's id since 2026-11-08 (product, Victor), when
// FALLBACK_FREEBUFF_MODEL_ID moved to DeepSeek V4.1 Flash: following it would
// have moved Cloud onto Flash's price (15 vs 10) and onto its AI-training data
// use. Moving Cloud is a separate decision. MiMo is unlisted but still
// admitted, and its requests are answered by DeepSeek V4.1 Flash without a
// training trace (mimo-on-deepseek.ts), so Cloud is unchanged.
const CLOUD_MODEL_ID = FREEBUFF_MIMO_V25_MODEL_ID
export const CLOUD_PLANNER_AGENT_ID = 'base2-free-cloud-planner'
export const CLOUD_PLANNER_MODEL_ID = CLOUD_MODEL_ID
export const CLOUD_PLANNER_LIMITED_AGENT_ID = 'base2-free-cloud-planner-limited'
/** The unlimited model, not LIMITED_FREEBUFF_MODEL_ID: the planner and build
 *  are the token-heavy paths and want the cheapest row (see
 *  CLOUD_BUILD_MODEL_ID). Must be in LIMITED_FREEBUFF_MODEL_IDS, or limited
 *  planner turns fail admission — a test pins that. */
export const CLOUD_PLANNER_LIMITED_MODEL_ID = CLOUD_MODEL_ID

/**
 * The model the build runs on after "Start building".
 *
 * The unlimited model (FALLBACK_FREEBUFF_MODEL_ID) since 2026-08-18, when V4
 * Flash became premium; V4 Flash held this from 2026-08-01, and V4 Pro before
 * that. The build is where the tokens are — one build outweighs its whole
 * planning conversation by orders of magnitude — so keeping builds OUT of the
 * premium session pool matters more here than anywhere else. Following the
 * fallback rather than naming a model is what makes that survive a re-tiering:
 * this constant would otherwise have quietly put every Cloud build on the
 * premium pool the hour Flash moved.
 *
 * Now the same model as the planner. That does NOT let the hand-off reuse the
 * planner's session: "Start building" still admits its own
 * (BlankCloudPlanControls.beginBuild), which is what a model-locked session
 * requires and remains correct whether or not the two models agree.
 */
export const CLOUD_BUILD_MODEL_ID = CLOUD_MODEL_ID

/** The planner model a given access tier is permitted to run. */
export function cloudPlannerModelForAccessTier(
  accessTier: string | null | undefined,
): string {
  return accessTier === 'limited'
    ? CLOUD_PLANNER_LIMITED_MODEL_ID
    : CLOUD_PLANNER_MODEL_ID
}

/** The build model a given access tier is permitted to run. Limited regions
 *  build on the same model they plan on — it is the only one they may use. */
export function cloudBuildModelForAccessTier(
  accessTier: string | null | undefined,
): string {
  return accessTier === 'limited'
    ? CLOUD_PLANNER_LIMITED_MODEL_ID
    : CLOUD_BUILD_MODEL_ID
}

/**
 * Models "Start building" may run on.
 *
 * The client picks which of these the build session is admitted on, because
 * only the client learns that the premium pool is spent — so the id arrives
 * from the browser and must be validated rather than trusted. Anything outside
 * this set falls back to CLOUD_BUILD_MODEL_ID, so a forged request cannot steer
 * a free build onto an arbitrary model.
 *
 * Three entries: the recommended build model, the always-available unlimited
 * fallback a user may choose when the premium pool is exhausted, and the
 * limited tier's build model — read from the tier helper, and redundant until
 * that tier stopped building on Flash. Without it this rejected the very model
 * cloudBuildModelForAccessTier('limited') hands the client.
 */
const CLOUD_BUILD_MODEL_IDS: ReadonlySet<string> = new Set([
  CLOUD_BUILD_MODEL_ID,
  FALLBACK_FREEBUFF_MODEL_ID,
  cloudBuildModelForAccessTier('limited'),
])

export function isCloudBuildModelId(model: string | null | undefined): boolean {
  return !!model && CLOUD_BUILD_MODEL_IDS.has(model)
}

/** The build model to run for a request, after validating the client's choice.
 *  Bounds only the ids a browser may name: runTriggerGates still coerces
 *  whatever survives down to the one model the caller's tier permits. */
export function resolveCloudBuildModel(
  requested: string | null | undefined,
): string {
  return isCloudBuildModelId(requested)
    ? (requested as string)
    : CLOUD_BUILD_MODEL_ID
}

/**
 * The planner variant to run, chosen by the model the caller resolved.
 *
 * Matches the LIMITED model rather than the primary one, so an unknown or
 * absent model falls to the primary root. That direction is deliberate: a
 * limited caller who somehow reached the primary is corrected by
 * runTriggerGates, while the reverse would put every full-access planner turn
 * on the agent labelled "(limited)".
 */
export function cloudPlannerAgentIdForModel(
  model: string | null | undefined,
): string {
  // When the two variants share a model there is nothing to route on, and the
  // comparison below would send EVERY turn — full access included — to the
  // limited root. Both roots accept the shared model, so this is a routing and
  // attribution question rather than an admission one, and the primary is the
  // right answer. The tiers converged again on 2026-08-18 when the planner
  // followed the unlimited model onto MiMo 2.5.
  if (CLOUD_PLANNER_MODEL_ID === CLOUD_PLANNER_LIMITED_MODEL_ID) {
    return CLOUD_PLANNER_AGENT_ID
  }
  return model === CLOUD_PLANNER_LIMITED_MODEL_ID
    ? CLOUD_PLANNER_LIMITED_AGENT_ID
    : CLOUD_PLANNER_AGENT_ID
}

/**
 * Root-orchestrator agent IDs counted as "a freebuff session" for abuse
 * detection and usage auditing. Subagents (file-picker, basher, etc.) are
 * excluded — they're spawned by the root, so counting them would inflate
 * every user's apparent activity.
 */
export const FREEBUFF_ROOT_AGENT_IDS = [
  'base2-free',
  'base2-free-deepseek',
  'base2-free-deepseek-flash',
  'base2-free-deepseek-flash-fast',
  'base2-free-mimo',
  // MiMo 2.6 Pro (2026-09-21). NEW ids rather than the retired
  // `base2-free-mimo-pro`: released builds from before 2026-08-04 still bundle
  // that id pinned to MiMo 2.5 Pro, and reusing it would make those requests
  // look like this model's traffic in every per-agent query.
  'base2-free-mimo-2-6-pro',
  'base2-free-minimax-m3',
  'base2-free-luna',
  // GPT-6 Luna (2026-09-22). Its own ids rather than reusing 5.6's: spend and
  // run counts split by agent_id, and 5.6's roots stay bundled while its
  // sessions drain.
  'base2-free-luna-6',
  'base2-free-gpt-6-1-sol',
  'base2-free-gpt-6-1-terra',
  'base2-free-gemini-4-argon',
  'base2-free-solar-pro4',
  'base2-free-solar-mini4',
  'base2-free-space-bunny-alpha',
  'base2-free-glm',
  'base2-free-glm-5-3-flash',
  'base2-free-kimi-k3-eco',
  'base2-free-luna-es',
  // Provisioned-tier roots. Listed here for the same
  // reason every other root is: a root absent from this list is treated as a
  // subagent, so a top-level request on one fails the hierarchy check with
  // free_mode_invalid_agent_hierarchy instead of running.
  //
  // base2 only. None of these is picked from a catalog, so none has a base3
  // twin to list.
  'base2-free-deepseek-v4-1-flash',
  'base2-free-glm-5-3',
  'base2-free-gpt-6-sol',
  'base2-free-gpt-6-sol-pro',
  'base2-free-gpt-6-luna-pro',
  'base2-free-gpt-6-astra',
  'base2-free-gpt-6-astra-pro',
  'base2-free-gpt-5-6-sol',
  'base2-free-gpt-5-6-sol-pro',
  'base2-free-gpt-5-6-terra',
  'base2-free-gpt-5-6-terra-pro',
  'base2-free-gpt-5-6-luna-pro',
  'base2-free-gpt-5-5',
  'base2-free-gpt-5-5-pro',
  'base2-free-gpt-5-4-pro',
  'base2-free-o3-pro',
  'base2-free-claude-opus-5-5',
  'base2-free-claude-opus-5',
  'base2-free-claude-sonnet-5',
  'base2-free-claude-opus-4-8',
  'base2-free-claude-sonnet-4-6',
  'base2-free-qwen3-8-max-prime',
  'base2-free-qwen3-8-max-0902',
  'base2-free-qwen3-8-flash',
  'base2-free-qwen3-8-27b',
  'base2-free-qwen3-7-max',
  'base2-free-qwen3-7-plus',
  'base2-free-qwen3-6-max-preview',
  'base2-free-qwen3-6-plus',
  'base2-free-grok-4-7',
  'base2-free-grok-4-6',
  'base2-free-grok-4-5',
  'base2-free-grok-4-20',
  'base2-free-gemini-3-7-flash',
  'base2-free-gemini-3-6-flash',
  'base2-free-gemini-3-5-flash',
  'base2-free-kimi-k3',
  'base2-free-glm-5-3-prime',
  'base2-free-glm-5-3-flashx',
  'base2-free-glm-5-turbo',
  'base2-free-mistral-large',
  'base2-free-codestral-2508',
  'base2-free-llama-4-maverick',
  // Muse Spark roots, on every surface. 1.3's is the live one; 1.2's stays
  // because released CLI and Desktop binaries still send it (the model left
  // every picker on 2026-09-28 and is paid-only). Listed here like every other
  // root so their subagents pass the hierarchy gate.
  'base2-free-muse-spark',
  'base2-free-muse-spark-1-3',
  'base2-free-gemini-3-8-flash',
  // Ox Alpha's root. The model was WITHDRAWN on 2026-08-27 (see
  // FREEBUFF_PAUSED_FREE_MODEL_IDS) and this entry stays on purpose, exactly
  // like the Fable note below it: withdrawal is enforced at ADMISSION, so a
  // session admitted before the deploy runs its full hour afterwards and its
  // subagents keep passing through this hierarchy gate. Dropping the root would
  // 403 them mid-run.
  'base2-free-ox-alpha',
  // Capacity-limited trial orchestrator (Claude Fable 5.1). Reachable only while
  // the server is still advertising the offer, but it must be listed here
  // unconditionally: a session admitted while the pool was open runs its full
  // hour after the pool empties, and dropping the root would 403 its subagents
  // mid-run.
  'base2-free-fable',
  // Freebuff Cloud custom-stack planner variants. They spawn context-pruner, so
  // omitting them here 403s that subagent with
  // free_mode_invalid_agent_hierarchy (2026-07-09 incident: trial runs failed
  // at spawn_agent_inline). EVERY root in FREE_MODE_AGENT_MODELS that can spawn
  // subagents MUST also be listed here. Their shared system prompt carries the
  // "You are Buffy" marker so they also pass requestHasFreebuffSystemMarker.
  'base2-free-cloud-planner',
  'base2-free-cloud-planner-limited',
  // Freebuff Web and Cloud base3 roots (single-loop harness). Listed
  // individually rather than spread from
  // FREEBUFF_WEB_BASE3_AGENT_ID_BY_MODEL so the ids stay greppable; a test in
  // free-agents.test.ts fails if the two ever disagree. They spawn nothing —
  // that is the point of the harness — but the hierarchy gate reads this list
  // for the ROOT too, so an omission 403s the root itself.
  'base3-free-deepseek',
  'base3-free-deepseek-flash',
  FREEBUFF_BASE3_FAST_AGENT_ID,
  'base3-free-mimo',
  'base3-free-mimo-2-6-pro',
  'base3-free-minimax-m3',
  'base3-free-luna',
  'base3-free-luna-6',
  'base3-free-gpt-6-1-sol',
  'base3-free-gpt-6-1-terra',
  'base3-free-gemini-4-argon',
  'base3-free-solar-pro4',
  'base3-free-solar-mini4',
  'base3-free-space-bunny-alpha',
  'base3-free-glm',
  'base3-free-glm-5-3-flash',
  'base3-free-kimi-k3-eco',
  'base3-free-luna-es',
  'base3-free-muse-spark',
  'base3-free-muse-spark-1-3',
  'base3-free-ox-alpha',
  'base3-free-gemini-3-8-flash',
  // The CLI's catalog root (FREEBUFF_CLI_CATALOG_ROOT_AGENT_ID): ONE root for
  // every model the server catalog offers, built at runtime from the catalog
  // row, so a new model needs no new root and no release.
  'base3-free-catalog',
  ...FREEBUFF_DESKTOP_THREAD_AGENT_IDS,
  // The Desktop auto-run decider. Spawns nothing, but the hierarchy gate reads
  // this list for the ROOT itself, and a decision has no parent run to hang off.
  FREEBUFF_DESKTOP_AUTORUN_AGENT_ID,
  // The project-understanding agent. Spawns nothing, and like the decider it runs
  // beside a turn with no parent run to hang off.
  FREEBUFF_PROJECT_UNDERSTANDING_AGENT_ID,
] as const
const FREEBUFF_ROOT_AGENT_ID_SET: ReadonlySet<string> = new Set(
  FREEBUFF_ROOT_AGENT_IDS,
)

export const FREEBUFF_ROOT_AGENT_ID_BY_MODEL: Record<string, string> = {
  [FREEBUFF_MIMO_V25_MODEL_ID]: 'base2-free-mimo',
  [FREEBUFF_MIMO_V26_PRO_MODEL_ID]: 'base2-free-mimo-2-6-pro',
  [FREEBUFF_MINIMAX_M3_MODEL_ID]: 'base2-free-minimax-m3',
  [FREEBUFF_GPT_5_6_LUNA_MODEL_ID]: 'base2-free-luna',
  [FREEBUFF_GPT_6_LUNA_MODEL_ID]: 'base2-free-luna-6',
  [FREEBUFF_GPT_61_SOL_MODEL_ID]: 'base2-free-gpt-6-1-sol',
  [FREEBUFF_GPT_61_TERRA_MODEL_ID]: 'base2-free-gpt-6-1-terra',
  [FREEBUFF_GEMINI_4_ARGON_MODEL_ID]: 'base2-free-gemini-4-argon',
  [FREEBUFF_SOLAR_PRO_4_MODEL_ID]: 'base2-free-solar-pro4',
  [FREEBUFF_SOLAR_MINI_4_MODEL_ID]: 'base2-free-solar-mini4',
  [FREEBUFF_SPACE_BUNNY_ALPHA_MODEL_ID]: 'base2-free-space-bunny-alpha',
  [FREEBUFF_DEEPSEEK_V4_PRO_MODEL_ID]: 'base2-free-deepseek',
  [FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID]: 'base2-free-deepseek-flash',
  // Fast mode's base2 twin exists for the base3 kill switch and the
  // base2-first CLI fallback, like every other model's; nothing routes here
  // while base3 is on.
  [FREEBUFF_DEEPSEEK_V4_FLASH_FAST_MODEL_ID]: 'base2-free-deepseek-flash-fast',
  [FREEBUFF_GLM_V52_MODEL_ID]: 'base2-free-glm',
  [FREEBUFF_GLM_V53_FLASH_MODEL_ID]: 'base2-free-glm-5-3-flash',
  [FREEBUFF_KIMI_K3_ECO_MODEL_ID]: 'base2-free-kimi-k3-eco',
  [FREEBUFF_GPT_5_6_LUNA_ES_MODEL_ID]: 'base2-free-luna-es',
  [FREEBUFF_FABLE_5_1_MODEL_ID]: 'base2-free-fable',
  [FREEBUFF_MUSE_SPARK_12_CONTRIBUTOR_MODEL_ID]: 'base2-free-muse-spark',
  [FREEBUFF_MUSE_SPARK_13_CONTRIBUTOR_MODEL_ID]: 'base2-free-muse-spark-1-3',
  [FREEBUFF_OX_ALPHA_MODEL_ID]: 'base2-free-ox-alpha',
  [FREEBUFF_GEMINI_38_FLASH_MODEL_ID]: 'base2-free-gemini-3-8-flash',
  // Provisioned tiers. Resolved here so an account holding the grant starts on
  // the tier's own root; no picker offers them (see FREEBUFF_PROVISIONED_MODELS).
  [FREEBUFF_DEEPSEEK_V41_FLASH_MODEL_ID]: 'base2-free-deepseek-v4-1-flash',
  [FREEBUFF_GLM_V53_MODEL_ID]: 'base2-free-glm-5-3',
  [FREEBUFF_GPT_6_SOL_MODEL_ID]: 'base2-free-gpt-6-sol',
  [FREEBUFF_GPT_6_SOL_PRO_MODEL_ID]: 'base2-free-gpt-6-sol-pro',
  [FREEBUFF_GPT_6_LUNA_PRO_MODEL_ID]: 'base2-free-gpt-6-luna-pro',
  [FREEBUFF_GPT_6_ASTRA_MODEL_ID]: 'base2-free-gpt-6-astra',
  [FREEBUFF_GPT_6_ASTRA_PRO_MODEL_ID]: 'base2-free-gpt-6-astra-pro',
  [FREEBUFF_GPT_5_6_SOL_MODEL_ID]: 'base2-free-gpt-5-6-sol',
  [FREEBUFF_GPT_5_6_SOL_PRO_MODEL_ID]: 'base2-free-gpt-5-6-sol-pro',
  [FREEBUFF_GPT_5_6_TERRA_MODEL_ID]: 'base2-free-gpt-5-6-terra',
  [FREEBUFF_GPT_5_6_TERRA_PRO_MODEL_ID]: 'base2-free-gpt-5-6-terra-pro',
  [FREEBUFF_GPT_5_6_LUNA_PRO_MODEL_ID]: 'base2-free-gpt-5-6-luna-pro',
  [FREEBUFF_GPT_5_5_MODEL_ID]: 'base2-free-gpt-5-5',
  [FREEBUFF_GPT_5_5_PRO_MODEL_ID]: 'base2-free-gpt-5-5-pro',
  [FREEBUFF_GPT_5_4_PRO_MODEL_ID]: 'base2-free-gpt-5-4-pro',
  [FREEBUFF_O3_PRO_MODEL_ID]: 'base2-free-o3-pro',
  [FREEBUFF_CLAUDE_OPUS_5_5_MODEL_ID]: 'base2-free-claude-opus-5-5',
  [FREEBUFF_CLAUDE_OPUS_5_MODEL_ID]: 'base2-free-claude-opus-5',
  [FREEBUFF_CLAUDE_SONNET_5_MODEL_ID]: 'base2-free-claude-sonnet-5',
  [FREEBUFF_CLAUDE_OPUS_4_8_MODEL_ID]: 'base2-free-claude-opus-4-8',
  [FREEBUFF_CLAUDE_SONNET_4_6_MODEL_ID]: 'base2-free-claude-sonnet-4-6',
  [FREEBUFF_QWEN3_8_MAX_PRIME_MODEL_ID]: 'base2-free-qwen3-8-max-prime',
  [FREEBUFF_QWEN3_8_MAX_0902_MODEL_ID]: 'base2-free-qwen3-8-max-0902',
  [FREEBUFF_QWEN3_8_FLASH_MODEL_ID]: 'base2-free-qwen3-8-flash',
  [FREEBUFF_QWEN3_8_27B_MODEL_ID]: 'base2-free-qwen3-8-27b',
  [FREEBUFF_QWEN3_7_MAX_MODEL_ID]: 'base2-free-qwen3-7-max',
  [FREEBUFF_QWEN3_7_PLUS_MODEL_ID]: 'base2-free-qwen3-7-plus',
  [FREEBUFF_QWEN3_6_MAX_PREVIEW_MODEL_ID]: 'base2-free-qwen3-6-max-preview',
  [FREEBUFF_QWEN3_6_PLUS_MODEL_ID]: 'base2-free-qwen3-6-plus',
  [FREEBUFF_GROK_4_7_MODEL_ID]: 'base2-free-grok-4-7',
  [FREEBUFF_GROK_4_6_MODEL_ID]: 'base2-free-grok-4-6',
  [FREEBUFF_GROK_4_5_MODEL_ID]: 'base2-free-grok-4-5',
  [FREEBUFF_GROK_4_20_MODEL_ID]: 'base2-free-grok-4-20',
  [FREEBUFF_GEMINI_3_7_FLASH_MODEL_ID]: 'base2-free-gemini-3-7-flash',
  [FREEBUFF_GEMINI_3_6_FLASH_MODEL_ID]: 'base2-free-gemini-3-6-flash',
  [FREEBUFF_GEMINI_3_5_FLASH_MODEL_ID]: 'base2-free-gemini-3-5-flash',
  [FREEBUFF_KIMI_K3_MODEL_ID]: 'base2-free-kimi-k3',
  [FREEBUFF_GLM_5_3_PRIME_MODEL_ID]: 'base2-free-glm-5-3-prime',
  [FREEBUFF_GLM_5_3_FLASHX_MODEL_ID]: 'base2-free-glm-5-3-flashx',
  [FREEBUFF_GLM_5_TURBO_MODEL_ID]: 'base2-free-glm-5-turbo',
  [FREEBUFF_MISTRAL_LARGE_MODEL_ID]: 'base2-free-mistral-large',
  [FREEBUFF_CODESTRAL_2508_MODEL_ID]: 'base2-free-codestral-2508',
  [FREEBUFF_LLAMA_4_MAVERICK_MODEL_ID]: 'base2-free-llama-4-maverick',
}

/**
 * The reviewer each freebuff root spawns, keyed by the root's model.
 *
 * EVERY entry must name a reviewer that runs THE SAME model as its key, and
 * that is load-bearing rather than stylistic. The chat-completions session gate
 * rejects any request whose model differs from the one the session was admitted
 * on (`session_model_mismatch`), so a cross-model reviewer 403s mid-session.
 *
 * Omitting a model is the same trap: base2 falls back to a DeepSeek Flash
 * reviewer, which is itself a freebuff session model, so the fallback 403s for
 * every root that is not DeepSeek Flash. Fable shipped without an entry and
 * silently lost code review in every session until it got one. Two tests in
 * free-agents.test.ts enforce both halves.
 */
export const FREEBUFF_REVIEWER_AGENT_ID_BY_MODEL: Record<string, string> = {
  [FREEBUFF_MIMO_V25_MODEL_ID]: 'code-reviewer-mimo',
  [FREEBUFF_MIMO_V26_PRO_MODEL_ID]: 'code-reviewer-mimo-2-6-pro',
  [FREEBUFF_MINIMAX_M3_MODEL_ID]: 'code-reviewer-minimax-m3',
  [FREEBUFF_GPT_5_6_LUNA_MODEL_ID]: 'code-reviewer-luna',
  [FREEBUFF_GPT_6_LUNA_MODEL_ID]: 'code-reviewer-luna-6',
  [FREEBUFF_GPT_61_SOL_MODEL_ID]: 'code-reviewer-gpt-6-1-sol',
  [FREEBUFF_GPT_61_TERRA_MODEL_ID]: 'code-reviewer-gpt-6-1-terra',
  [FREEBUFF_GEMINI_4_ARGON_MODEL_ID]: 'code-reviewer-gemini-4-argon',
  [FREEBUFF_SOLAR_PRO_4_MODEL_ID]: 'code-reviewer-solar-pro4',
  [FREEBUFF_SOLAR_MINI_4_MODEL_ID]: 'code-reviewer-solar-mini4',
  [FREEBUFF_SPACE_BUNNY_ALPHA_MODEL_ID]: 'code-reviewer-space-bunny-alpha',
  [FREEBUFF_DEEPSEEK_V4_PRO_MODEL_ID]: 'code-reviewer-deepseek',
  [FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID]: 'code-reviewer-deepseek-flash',
  // Fast mode's base2 twin sets `noReview`, so nothing spawns this today; the
  // entry is what stops a base2 rollback falling through to the Flash reviewer
  // and 403ing (a Flash-pinned reviewer cannot run the fast model's session).
  [FREEBUFF_DEEPSEEK_V4_FLASH_FAST_MODEL_ID]:
    'code-reviewer-deepseek-flash-fast',
  [FREEBUFF_GLM_V52_MODEL_ID]: 'code-reviewer-glm',
  [FREEBUFF_GLM_V53_FLASH_MODEL_ID]: 'code-reviewer-glm-5-3-flash',
  [FREEBUFF_FABLE_5_1_MODEL_ID]: 'code-reviewer-fable',
  // Required the moment Ox Alpha became CLI-selectable: without its own entry
  // a base2 session falls back to the DeepSeek Flash reviewer, which that
  // session's allowlist does not permit, so the subagent is rejected mid-run.
  [FREEBUFF_OX_ALPHA_MODEL_ID]: 'code-reviewer-ox-alpha',
  // Required the moment Gemini 3.8 Flash became CLI-selectable: without its own
  // entry a base2 session falls back to the DeepSeek Flash reviewer, which that
  // session's allowlist does not permit, so the subagent is rejected mid-run.
  [FREEBUFF_GEMINI_38_FLASH_MODEL_ID]: 'code-reviewer-gemini-3-8-flash',
  // Required the moment Muse Spark became CLI-selectable, for the same reason.
  // Both of its roots set `noReview`, so nothing spawns this today — it is what
  // stops a base2 rollback falling through to the Flash reviewer and 403ing.
  [FREEBUFF_MUSE_SPARK_12_CONTRIBUTOR_MODEL_ID]: 'code-reviewer-muse-spark',
  [FREEBUFF_MUSE_SPARK_13_CONTRIBUTOR_MODEL_ID]: 'code-reviewer-muse-spark-1-3',
}

const FREEBUFF_DESKTOP_MODELS = new Set([
  FREEBUFF_MINIMAX_M3_MODEL_ID,
  FREEBUFF_GPT_5_6_LUNA_MODEL_ID,
  FREEBUFF_GPT_6_LUNA_MODEL_ID,
  FREEBUFF_GPT_61_SOL_MODEL_ID,
  FREEBUFF_GPT_61_TERRA_MODEL_ID,
  FREEBUFF_GEMINI_4_ARGON_MODEL_ID,
  FREEBUFF_SOLAR_PRO_4_MODEL_ID,
  FREEBUFF_SOLAR_MINI_4_MODEL_ID,
  FREEBUFF_SPACE_BUNNY_ALPHA_MODEL_ID,
  FREEBUFF_DEEPSEEK_V4_PRO_MODEL_ID,
  FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID,
  FREEBUFF_DEEPSEEK_V4_FLASH_FAST_MODEL_ID,
  FREEBUFF_MIMO_V25_MODEL_ID,
  FREEBUFF_MIMO_V26_PRO_MODEL_ID,
  FREEBUFF_GLM_V52_MODEL_ID,
  FREEBUFF_GLM_V53_FLASH_MODEL_ID,
  FREEBUFF_OX_ALPHA_MODEL_ID,
  FREEBUFF_GEMINI_38_FLASH_MODEL_ID,
  FREEBUFF_MUSE_SPARK_12_CONTRIBUTOR_MODEL_ID,
  FREEBUFF_MUSE_SPARK_13_CONTRIBUTOR_MODEL_ID,
])

/**
 * Accepted models for the Gemini helper subagents, which moved from 3.1 to 3.5
 * flash-lite in 2026-07. Both are listed because released CLI/Desktop builds
 * ship their own bundled agent definitions: an installed client keeps
 * requesting the old model until the user upgrades, and dropping it here 403s
 * those clients mid-session ("free_mode_invalid_agent_model"). Drop 3.1 once
 * the pinned versions are out of circulation.
 */
const GEMINI_HELPER_MODELS = new Set([
  GEMINI_3_5_FLASH_LITE_MODEL_ID,
  GEMINI_3_1_FLASH_LITE_MODEL_ID,
])

/**
 * Helper subagents that run on GPT-6 Luna: file-picker and file-lister with
 * reasoning off since 2026-10-05, and researcher-web (the Desktop and
 * Web/Cloud binding, agents/researcher/researcher-web-luna.ts) at medium
 * effort. Luna is also a pickable session model, so a request from one of
 * these on Luna is helper traffic inside whatever session spawned it, not a
 * Luna session: see isFreebuffHelperOnSessionModel.
 */
const FREEBUFF_LUNA_HELPER_AGENT_IDS: ReadonlySet<string> = new Set([
  'file-picker',
  'file-lister',
  'researcher-web',
])

/**
 * Whether a free-mode request is a helper subagent running a model that is
 * also a session model. The session gate binds every session-model request to
 * the session's own model, the limited tier refuses premium models, and
 * premium models draw on the premium rate budget; none of that is meant for a
 * file-picker (or the project-understanding agent) on GPT-6 Luna beside, say,
 * a DeepSeek Flash session. Such a request is treated like the Gemini helpers
 * always were: it needs a live session, but not a session on its model.
 */
export function isFreebuffHelperOnSessionModel(
  fullAgentId: string,
  model: string,
): boolean {
  const { publisherId, agentId } = parseAgentId(fullAgentId)
  if (!agentId || (publisherId && publisherId !== 'codebuff')) return false
  return (
    (FREEBUFF_LUNA_HELPER_AGENT_IDS.has(agentId) &&
      model === FREEBUFF_GPT_6_LUNA_MODEL_ID) ||
    // The project-understanding agent is a root, but it is the same kind of
    // traffic: background work beside a session on whatever model that session
    // runs, pinned to its own model (GPT-6 Luna, like the file helpers above).
    (agentId === FREEBUFF_PROJECT_UNDERSTANDING_AGENT_ID &&
      model === FREEBUFF_PROJECT_UNDERSTANDING_MODEL_ID)
  )
}

export function getFreebuffRootAgentIdForModel(model: string): string {
  return FREEBUFF_ROOT_AGENT_ID_BY_MODEL[model] ?? 'base2-free'
}

/**
 * The base3 root the Freebuff CLI runs for a selected model.
 *
 * Falls back to the model's own base2 root, not to some other model's base3
 * root, for the reason resolveFreebuffAgentId does the same on Web: running the
 * requested model on the older harness is a cost regression, running a
 * different model is a `session_model_mismatch` 403. Every model the picker can
 * select normally has a base3 twin. Fable 5.1 deliberately uses this fallback
 * to collect base2 orchestration traces with subagents.
 */
export function getFreebuffBase3RootAgentIdForModel(model: string): string {
  return (
    FREEBUFF_CLI_BASE3_AGENT_ID_BY_MODEL[model] ??
    getFreebuffRootAgentIdForModel(model)
  )
}

/**
 * Agents that are allowed to run in FREE mode.
 * Only these specific agents (and their expected models) get 0 credits in FREE mode.
 * This prevents abuse by users trying to use arbitrary agents for free.
 *
 * The mapping also specifies which models each agent is allowed to use in free mode.
 * If an agent uses a different model, it will be charged full credits.
 */
export const FREE_MODE_AGENT_MODELS: Record<string, Set<string>> = {
  // Root orchestrator
  'base2-free': new Set([
    FREEBUFF_MINIMAX_M3_MODEL_ID,
    FREEBUFF_GPT_5_6_LUNA_MODEL_ID,
    FREEBUFF_DEEPSEEK_V4_PRO_MODEL_ID,
    FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID,
    FREEBUFF_MIMO_V25_MODEL_ID,
  ]),
  // Kimi K2.7 Code was removed from free mode entirely on 2026-07-31. It had
  // been hidden from every client picker in 75fb0ade6 (2026-07-30) while
  // deliberately staying valid here and in session admission, so released
  // clients weren't broken mid-session. That tail persisted because CLI
  // builds older than 75fb0ade6 never drop a saved Kimi preference. Every
  // remaining free-mode Kimi request now 403s with
  // 'free_mode_invalid_agent_model'. Paid/BYOK Kimi is unaffected: the
  // base2-kimi-2-7-code agent and llm-api provider routing never consult this
  // gate.
  //
  // MiMo 2.5 Pro ('base2-free-mimo-pro', 'code-reviewer-mimo-pro') was removed
  // the same way on 2026-08-04, after its 2026-07-31 picker retirement decayed
  // the tail. Paid/BYOK MiMo Pro and its llm-api
  // routing are untouched.
  //
  // HY3 ('base2-free-hy3', 'base2-free-hy3-atlas') went on 2026-08-04 as well.
  // It had been picker-retired since the initial web rollout. Its paid/BYOK `tencent/hy3` routing
  // outlived that removal and was itself deleted on 2026-08-07, together with
  // the Atlas Cloud adapter that served as its paid lane — HY3 was the only
  // model Atlas Cloud carried, so the provider went with it.
  //
  // Ling 3.0 Flash ('base2-free-ling-3-flash') and Greg 2 Ultra/Super
  // ('base2-free-greg-2-ultra', 'base2-free-greg-2-super') were removed on
  // 2026-08-07. No shipped client offered them, so there was no user-facing
  // tail to decay and nothing to stage.
  //
  // The CrofAI GLM 5.2 route ('base2-free-glm-crof') was removed on 2026-08-04
  // too: it reached the same upstream as 'base2-free-glm' but was metered by a
  // different pool. Keep GLM to exactly one agent and one model id.
  'base2-free-deepseek': new Set([FREEBUFF_DEEPSEEK_V4_PRO_MODEL_ID]),
  'base2-free-deepseek-flash': new Set([FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID]),
  // Fast mode's base2 twin and its worker, each pinned to the fast row alone.
  // The worker is the one free-mode subagent that EDITS: it inherits the fast
  // root's prompt and history, so its allowlist entry is what lets the fan-out
  // bill as the session it belongs to instead of metering as a stray request.
  // No surface spawns it since 2026-10-30; released CLI and Desktop builds do.
  'base2-free-deepseek-flash-fast': new Set([
    FREEBUFF_DEEPSEEK_V4_FLASH_FAST_MODEL_ID,
  ]),
  [FREEBUFF_BASE3_FAST_WORKER_AGENT_ID]: new Set([
    FREEBUFF_DEEPSEEK_V4_FLASH_FAST_MODEL_ID,
  ]),
  'base2-free-mimo': new Set([FREEBUFF_MIMO_V25_MODEL_ID]),
  // Pinned to its one model like every root: a root that allowed both MiMo
  // ids would sell the 30-Freebuck Pro through the 10-Freebuck Flash session.
  'base2-free-mimo-2-6-pro': new Set([FREEBUFF_MIMO_V26_PRO_MODEL_ID]),
  // M3 was WITHDRAWN on 2026-08-20 (see FREEBUFF_PAUSED_FREE_MODEL_IDS), and
  // this entry stays on purpose. Withdrawal is enforced at ADMISSION: no new
  // session can be opened for the model. Sessions admitted before the deploy
  // are still live, and they reach this allowlist on every turn — deleting the
  // row would fail them mid-turn with free_mode_invalid_agent_model, which is
  // the same client wedge the withdrawal was shaped to avoid (#1801). Let them
  // drain; the door is already shut in front of them.
  'base2-free-minimax-m3': new Set([FREEBUFF_MINIMAX_M3_MODEL_ID]),
  'base2-free-luna': new Set([FREEBUFF_GPT_5_6_LUNA_MODEL_ID]),
  'base2-free-luna-6': new Set([FREEBUFF_GPT_6_LUNA_MODEL_ID]),
  'base2-free-gpt-6-1-sol': new Set([FREEBUFF_GPT_61_SOL_MODEL_ID]),
  'base2-free-gpt-6-1-terra': new Set([FREEBUFF_GPT_61_TERRA_MODEL_ID]),
  'base2-free-gemini-4-argon': new Set([FREEBUFF_GEMINI_4_ARGON_MODEL_ID]),
  'base2-free-solar-pro4': new Set([FREEBUFF_SOLAR_PRO_4_MODEL_ID]),
  'base2-free-solar-mini4': new Set([FREEBUFF_SOLAR_MINI_4_MODEL_ID]),
  'base2-free-space-bunny-alpha': new Set([
    FREEBUFF_SPACE_BUNNY_ALPHA_MODEL_ID,
  ]),
  'base2-free-glm': new Set([FREEBUFF_GLM_V52_MODEL_ID]),
  // GLM 5.3 Flash's root, pinned to its one model like every other. Kept
  // strictly separate from 'base2-free-glm' next door even though the models
  // share a name: 5.2 is metered by the earned referral pool and 5.3 Flash by
  // the daily premium pool, so a root that allowed both would be a way to spend
  // one entitlement and receive the other. That is precisely what
  // 'base2-free-glm-crof' turned out to be.
  'base2-free-glm-5-3-flash': new Set([FREEBUFF_GLM_V53_FLASH_MODEL_ID]),
  'base2-free-kimi-k3-eco': new Set([FREEBUFF_KIMI_K3_ECO_MODEL_ID]),
  // The `-es` route. Pinned to the one model like every other root, and
  // deliberately NOT reachable from `base2-free-luna`: the two are separate
  // entitlements and must never share a root.
  'base2-free-luna-es': new Set([FREEBUFF_GPT_5_6_LUNA_ES_MODEL_ID]),
  'base3-free-luna-es': new Set([FREEBUFF_GPT_5_6_LUNA_ES_MODEL_ID]),
  // Provisioned-tier roots, pinned one model each like every
  // other root, and not in any client catalog: these are provisioned per
  // account rather than rendered from a picker.
  'base2-free-deepseek-v4-1-flash': new Set([
    FREEBUFF_DEEPSEEK_V41_FLASH_MODEL_ID,
  ]),
  'base2-free-glm-5-3': new Set([FREEBUFF_GLM_V53_MODEL_ID]),
  'base2-free-gpt-6-sol': new Set([FREEBUFF_GPT_6_SOL_MODEL_ID]),
  'base2-free-gpt-6-sol-pro': new Set([FREEBUFF_GPT_6_SOL_PRO_MODEL_ID]),
  'base2-free-gpt-6-luna-pro': new Set([FREEBUFF_GPT_6_LUNA_PRO_MODEL_ID]),
  'base2-free-gpt-6-astra': new Set([FREEBUFF_GPT_6_ASTRA_MODEL_ID]),
  'base2-free-gpt-6-astra-pro': new Set([FREEBUFF_GPT_6_ASTRA_PRO_MODEL_ID]),
  'base2-free-gpt-5-6-sol': new Set([FREEBUFF_GPT_5_6_SOL_MODEL_ID]),
  'base2-free-gpt-5-6-sol-pro': new Set([FREEBUFF_GPT_5_6_SOL_PRO_MODEL_ID]),
  'base2-free-gpt-5-6-terra': new Set([FREEBUFF_GPT_5_6_TERRA_MODEL_ID]),
  'base2-free-gpt-5-6-terra-pro': new Set([
    FREEBUFF_GPT_5_6_TERRA_PRO_MODEL_ID,
  ]),
  'base2-free-gpt-5-6-luna-pro': new Set([FREEBUFF_GPT_5_6_LUNA_PRO_MODEL_ID]),
  'base2-free-gpt-5-5': new Set([FREEBUFF_GPT_5_5_MODEL_ID]),
  'base2-free-gpt-5-5-pro': new Set([FREEBUFF_GPT_5_5_PRO_MODEL_ID]),
  'base2-free-gpt-5-4-pro': new Set([FREEBUFF_GPT_5_4_PRO_MODEL_ID]),
  'base2-free-o3-pro': new Set([FREEBUFF_O3_PRO_MODEL_ID]),
  'base2-free-claude-opus-5-5': new Set([FREEBUFF_CLAUDE_OPUS_5_5_MODEL_ID]),
  'base2-free-claude-opus-5': new Set([FREEBUFF_CLAUDE_OPUS_5_MODEL_ID]),
  'base2-free-claude-sonnet-5': new Set([FREEBUFF_CLAUDE_SONNET_5_MODEL_ID]),
  'base2-free-claude-opus-4-8': new Set([FREEBUFF_CLAUDE_OPUS_4_8_MODEL_ID]),
  'base2-free-claude-sonnet-4-6': new Set([
    FREEBUFF_CLAUDE_SONNET_4_6_MODEL_ID,
  ]),
  'base2-free-qwen3-8-max-prime': new Set([
    FREEBUFF_QWEN3_8_MAX_PRIME_MODEL_ID,
  ]),
  'base2-free-qwen3-8-max-0902': new Set([FREEBUFF_QWEN3_8_MAX_0902_MODEL_ID]),
  'base2-free-qwen3-8-flash': new Set([FREEBUFF_QWEN3_8_FLASH_MODEL_ID]),
  'base2-free-qwen3-8-27b': new Set([FREEBUFF_QWEN3_8_27B_MODEL_ID]),
  'base2-free-qwen3-7-max': new Set([FREEBUFF_QWEN3_7_MAX_MODEL_ID]),
  'base2-free-qwen3-7-plus': new Set([FREEBUFF_QWEN3_7_PLUS_MODEL_ID]),
  'base2-free-qwen3-6-max-preview': new Set([
    FREEBUFF_QWEN3_6_MAX_PREVIEW_MODEL_ID,
  ]),
  'base2-free-qwen3-6-plus': new Set([FREEBUFF_QWEN3_6_PLUS_MODEL_ID]),
  'base2-free-grok-4-7': new Set([FREEBUFF_GROK_4_7_MODEL_ID]),
  'base2-free-grok-4-6': new Set([FREEBUFF_GROK_4_6_MODEL_ID]),
  'base2-free-grok-4-5': new Set([FREEBUFF_GROK_4_5_MODEL_ID]),
  'base2-free-grok-4-20': new Set([FREEBUFF_GROK_4_20_MODEL_ID]),
  'base2-free-gemini-3-7-flash': new Set([FREEBUFF_GEMINI_3_7_FLASH_MODEL_ID]),
  'base2-free-gemini-3-6-flash': new Set([FREEBUFF_GEMINI_3_6_FLASH_MODEL_ID]),
  'base2-free-gemini-3-5-flash': new Set([FREEBUFF_GEMINI_3_5_FLASH_MODEL_ID]),
  'base2-free-kimi-k3': new Set([FREEBUFF_KIMI_K3_MODEL_ID]),
  'base2-free-glm-5-3-prime': new Set([FREEBUFF_GLM_5_3_PRIME_MODEL_ID]),
  'base2-free-glm-5-3-flashx': new Set([FREEBUFF_GLM_5_3_FLASHX_MODEL_ID]),
  'base2-free-glm-5-turbo': new Set([FREEBUFF_GLM_5_TURBO_MODEL_ID]),
  'base2-free-mistral-large': new Set([FREEBUFF_MISTRAL_LARGE_MODEL_ID]),
  'base2-free-codestral-2508': new Set([FREEBUFF_CODESTRAL_2508_MODEL_ID]),
  'base2-free-llama-4-maverick': new Set([FREEBUFF_LLAMA_4_MAVERICK_MODEL_ID]),
  // Muse Spark 1.2's root — on every surface since 2026-09-07, when 1.3 was
  // withdrawn and 1.2 took its place; out of every picker again since
  // 2026-09-28, kept for released binaries. Exactly one model, like every
  // other pinned root:
  // the rate-limit queue accounts by model, so a root that could also run
  // something else would let a turn escape the queue's bookkeeping.
  'base2-free-muse-spark': new Set([
    FREEBUFF_MUSE_SPARK_12_CONTRIBUTOR_MODEL_ID,
  ]),
  // 1.3's root, pinned to its one model for the same reason. NOT a superset
  // of 1.2's: the two draw on one rate-limit bucket but are different models,
  // and a root allowed both would let a request on the retired id escape the
  // retirement one turn at a time.
  'base2-free-muse-spark-1-3': new Set([
    FREEBUFF_MUSE_SPARK_13_CONTRIBUTOR_MODEL_ID,
  ]),
  // Gemini 3.8 Flash's root, pinned to its one model like every other. The
  // pinning matters more than usual here: `google/gemini-3.1-pro-preview` is a
  // premium route bound to the gemini-thinker subagents, and a root that
  // allowed both `google/` models would be a door onto Pro from an ordinary
  // picker session.
  'base2-free-gemini-3-8-flash': new Set([FREEBUFF_GEMINI_38_FLASH_MODEL_ID]),
  // Ox Alpha's root, pinned to its one model like every other. The pinning
  // matters even now that the model is withdrawn: a root allowed more than one
  // model grants everything it allows.
  //
  // WITHDRAWN 2026-08-27 (FREEBUFF_PAUSED_FREE_MODEL_IDS), and this entry stays
  // for the same reason M3's above does. Withdrawal is enforced at ADMISSION;
  // live sessions reach this allowlist on every turn, and deleting the row
  // would fail them mid-turn with free_mode_invalid_agent_model — the client
  // wedge the withdrawal was shaped to avoid (#1801). Let them drain; the door
  // is already shut in front of them.
  'base2-free-ox-alpha': new Set([FREEBUFF_OX_ALPHA_MODEL_ID]),
  // Limited-offer trial root. Only this agent may run Fable for free, and only
  // on Fable — the pool accounting keys off the model, so a root that could
  // also run something else would let a session escape it.
  'base2-free-fable': new Set([FREEBUFF_FABLE_5_1_MODEL_ID]),
  // Freebuff Cloud custom-stack planner (freebuff_bundled_agents.ts). One
  // variant per model, each allowed exactly the model its definition pins.
  'base2-free-cloud-planner': new Set([CLOUD_PLANNER_MODEL_ID]),
  'base2-free-cloud-planner-limited': new Set([CLOUD_PLANNER_LIMITED_MODEL_ID]),

  // base3 roots: exactly the one model each is pinned to, like every other
  // per-model root. Derived from the maps rather than written out, so a model
  // added to either cannot ship with a root the allowlist rejects. The two
  // maps agree on every id they share, so the merge order does not matter.
  ...Object.fromEntries(
    [
      ...Object.entries(FREEBUFF_WEB_BASE3_AGENT_ID_BY_MODEL),
      ...Object.entries(FREEBUFF_CLI_BASE3_AGENT_ID_BY_MODEL),
    ].map(([model, agentId]) => [agentId, new Set([model])]),
  ),

  // Every Freebuff Desktop hosted root variant allows the full desktop picker
  // set (the user picks the model per tab). The free-session admission gate still
  // caps premium-bucket models (incl. MiniMax M3) to one active
  // session per user (premium_slot_taken), so "one premium model at a time" in
  // full access holds regardless of this allowlist.
  // No plain id is admissible on the catalog root: its requests carry a
  // catalog handle, which the completions route resolves and admits there.
  [FREEBUFF_CLI_CATALOG_ROOT_AGENT_ID]: new Set<string>(),
  [FREEBUFF_DESKTOP_THREAD_AGENT_ID]: FREEBUFF_DESKTOP_MODELS,
  [getFreebuffDesktopThreadAgentId('local')]: FREEBUFF_DESKTOP_MODELS,
  [getFreebuffDesktopThreadAgentId('worktree')]: FREEBUFF_DESKTOP_MODELS,
  [getFreebuffDesktopThreadAgentId('local', 'base3')]: FREEBUFF_DESKTOP_MODELS,
  [getFreebuffDesktopThreadAgentId('worktree', 'base3')]:
    FREEBUFF_DESKTOP_MODELS,
  // The auto-run decider reads the same set for the same reason: it decides on
  // the tab's own model, which is the one that tab's session was admitted with.
  // Pinning it to a single model instead would 403 every tab on any other one.
  [FREEBUFF_DESKTOP_AUTORUN_AGENT_ID]: FREEBUFF_DESKTOP_MODELS,
  // The project-understanding agent runs one model on every surface (GPT-6
  // Luna). Its requests must also look like the project-understanding agent
  // (the completions route's helper check), so the id is not a free route onto
  // Luna, a premium model, for any other prompt.
  [FREEBUFF_PROJECT_UNDERSTANDING_AGENT_ID]: new Set([
    FREEBUFF_PROJECT_UNDERSTANDING_MODEL_ID,
  ]),
  // A Projects thread's subagent runs its root's model, so it allows the
  // root's set. This entry only lets it bill as the session it belongs to;
  // who may run it at all is the completions route's Projects check.
  [FREEBUFF_PROJECTS_SUBAGENT_ID]: FREEBUFF_DESKTOP_MODELS,
  // The auditor runs its root's model too, as the session it belongs to.
  [FREEBUFF_AUDITOR_AGENT_ID]: FREEBUFF_DESKTOP_MODELS,

  // File exploration agents. file-picker and file-lister run GPT-6 Luna since
  // 2026-10-05; their Gemini models stay for released clients, which ship
  // their own agent definitions.
  'file-picker': new Set([
    'google/gemini-2.5-flash-lite',
    FREEBUFF_GPT_6_LUNA_MODEL_ID,
  ]),
  'file-lister': new Set([
    ...GEMINI_HELPER_MODELS,
    FREEBUFF_GPT_6_LUNA_MODEL_ID,
  ]),

  // Research agents. researcher-web runs GPT-6 Luna from Desktop and
  // Web/Cloud (agents/researcher/researcher-web-luna.ts); the CLI's shared
  // definition stays on Gemini.
  'researcher-web': new Set([
    ...GEMINI_HELPER_MODELS,
    FREEBUFF_GPT_6_LUNA_MODEL_ID,
  ]),
  'researcher-docs': GEMINI_HELPER_MODELS,

  // Browser automation
  'browser-use': GEMINI_HELPER_MODELS,

  // Command execution
  basher: GEMINI_HELPER_MODELS,
  'tmux-cli': new Set([FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID]),
  'tmux-cli-fable': new Set([FREEBUFF_FABLE_5_1_MODEL_ID]),

  // Code reviewer for free mode
  'code-reviewer-minimax-m3': new Set([FREEBUFF_MINIMAX_M3_MODEL_ID]),
  'code-reviewer-luna': new Set([FREEBUFF_GPT_5_6_LUNA_MODEL_ID]),
  'code-reviewer-luna-6': new Set([FREEBUFF_GPT_6_LUNA_MODEL_ID]),
  'code-reviewer-gpt-6-1-sol': new Set([FREEBUFF_GPT_61_SOL_MODEL_ID]),
  'code-reviewer-gpt-6-1-terra': new Set([FREEBUFF_GPT_61_TERRA_MODEL_ID]),
  'code-reviewer-gemini-4-argon': new Set([FREEBUFF_GEMINI_4_ARGON_MODEL_ID]),
  'code-reviewer-solar-pro4': new Set([FREEBUFF_SOLAR_PRO_4_MODEL_ID]),
  'code-reviewer-solar-mini4': new Set([FREEBUFF_SOLAR_MINI_4_MODEL_ID]),
  'code-reviewer-space-bunny-alpha': new Set([
    FREEBUFF_SPACE_BUNNY_ALPHA_MODEL_ID,
  ]),
  'code-reviewer-ox-alpha': new Set([FREEBUFF_OX_ALPHA_MODEL_ID]),
  'code-reviewer-deepseek': new Set([FREEBUFF_DEEPSEEK_V4_PRO_MODEL_ID]),
  'code-reviewer-deepseek-flash': new Set([
    FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID,
  ]),
  'code-reviewer-deepseek-flash-fast': new Set([
    FREEBUFF_DEEPSEEK_V4_FLASH_FAST_MODEL_ID,
  ]),
  'code-reviewer-mimo': new Set([FREEBUFF_MIMO_V25_MODEL_ID]),
  'code-reviewer-mimo-2-6-pro': new Set([FREEBUFF_MIMO_V26_PRO_MODEL_ID]),
  'code-reviewer-glm': new Set([FREEBUFF_GLM_V52_MODEL_ID]),
  'code-reviewer-glm-5-3-flash': new Set([FREEBUFF_GLM_V53_FLASH_MODEL_ID]),
  'code-reviewer-fable': new Set([FREEBUFF_FABLE_5_1_MODEL_ID]),
  'code-reviewer-gemini-3-8-flash': new Set([
    FREEBUFF_GEMINI_38_FLASH_MODEL_ID,
  ]),
  'code-reviewer-muse-spark': new Set([
    FREEBUFF_MUSE_SPARK_12_CONTRIBUTOR_MODEL_ID,
  ]),
  'code-reviewer-muse-spark-1-3': new Set([
    FREEBUFF_MUSE_SPARK_13_CONTRIBUTOR_MODEL_ID,
  ]),
  // Wire compatibility only — NOT a freebuff agent. `code-reviewer-lite` was
  // Codebuff's paid lite reviewer and is spawned by no freebuff root and
  // shipped in no freebuff bundle. Released clients from before the
  // provider-specific reviewer IDs existed still spawn the id with one of the
  // free models below pinned in their own definitions, and this entry is what
  // keeps those sessions working.
  //
  // Never add GPT-5.6 Luna here: Freebuff reaches it through its OWN agents —
  // base2-free-luna and code-reviewer-luna — which carry Freebuff's pinned
  // OpenAI routing and effort. This entry exists only for
  // pre-provider-reviewer clients.
  'code-reviewer-lite': new Set([
    FREEBUFF_DEEPSEEK_V4_PRO_MODEL_ID,
    FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID,
    FREEBUFF_MIMO_V25_MODEL_ID,
  ]),

  // Legacy: kept for the standalone gemini thinker agent if invoked directly.
  [FREEBUFF_GEMINI_THINKER_AGENT_ID]: new Set([FREEBUFF_GEMINI_PRO_MODEL_ID]),
}

const LUNA_AND_GEMINI_HELPER_MODELS: ReadonlySet<string> = new Set([
  FREEBUFF_GPT_6_LUNA_MODEL_ID,
  ...GEMINI_HELPER_MODELS,
])

/**
 * Agents that don't charge credits when credits would be very small (<5),
 * each mapped to the models its own definition runs (current and the ones
 * released clients still ship).
 *
 * These are typically lightweight utility agents that:
 * - Use cheap models (e.g., Gemini Flash)
 * - Have limited, programmatic capabilities
 * - Are frequently spawned as subagents
 *
 * Making them free avoids user confusion when they connect their own
 * Claude subscription (BYOK) but still see credit charges for non-Claude models.
 * The model is part of the key because a run's agent id is the client's
 * choice; the id alone would make any model free under 5 credits.
 *
 * NOTE: This is separate from FREE_MODE_ALLOWED_AGENTS which is for the
 * explicit "free" cost mode. These agents get free credits only when
 * the cost would be trivial (<5 credits).
 */
export const FREE_TIER_AGENT_MODELS: Record<string, ReadonlySet<string>> = {
  'file-picker': new Set([
    ...LUNA_AND_GEMINI_HELPER_MODELS,
    'google/gemini-2.5-flash-lite',
  ]),
  'file-lister': LUNA_AND_GEMINI_HELPER_MODELS,
  'researcher-web': GEMINI_HELPER_MODELS,
  'researcher-docs': GEMINI_HELPER_MODELS,
}

/**
 * Check if the current cost mode is FREE mode.
 * In FREE mode, agents using allowed models cost 0 credits.
 */
export function isFreeMode(costMode: CostMode | string | undefined): boolean {
  return costMode === FREE_COST_MODE
}

export function isFreebuffRootAgent(fullAgentId: string): boolean {
  const { publisherId, agentId } = parseAgentId(fullAgentId)
  if (!agentId) return false
  if (publisherId && publisherId !== 'codebuff') return false
  return FREEBUFF_ROOT_AGENT_ID_SET.has(agentId)
}

/**
 * The opening sentence of every first-party freebuff root system prompt, one
 * per prompt family. A free-mode root request must open with one of these
 * verbatim (see hasFreebuffRootSystemPromptOpening).
 *
 * These are copies, not imports: the definitions live in three packages the web
 * API cannot pull in (agents/base2/base2.ts,
 * freebuff/web/convex/.../freebuff_bundled_agents.ts,
 * freebuff-desktop/.../thread-agent.ts). `free-agents.test.ts` reads those
 * sources and fails if any of them stops opening with the string below, so a
 * prompt edit breaks CI rather than 403ing every free user in prod. If that
 * test fails, update BOTH the prompt and this list in the same change.
 */
/** base3's old first sentence. No root sends it now, but released clients
 *  bundle it, so every gate still accepts it. */
export const BASE3_CODEBUFF_OPENING =
  'You are Buffy, the coding agent behind Codebuff.'
/** base3's first sentence, on every root. */
export const BASE3_FREEBUFF_OPENING =
  'You are Buffy, the coding agent behind Freebuff.'
/** Every base3 opening. Released clients still send the Codebuff one, so
 *  every gate accepts both. */
export const BASE3_OPENINGS = [
  BASE3_FREEBUFF_OPENING,
  BASE3_CODEBUFF_OPENING,
] as const

/** The base3 opening `text` starts with, if any. */
export function base3OpeningOf(text: string): string | undefined {
  return BASE3_OPENINGS.find((opening) => text.startsWith(opening))
}

export const FREEBUFF_ROOT_SYSTEM_PROMPT_OPENINGS = [
  // agents/base2/base2.ts createBase2('free', …) — every `base2-free-*` CLI
  // root.
  'You are Buffy, the strategic coding assistant.',
  // agents/base3.ts createBase3(…) — the desktop thread agents and the
  // `base3-free-*` Web/Cloud roots both compose their prompt onto it, so it
  // stays at position 0 for all of them.
  // Freebuff's roots open with the Freebuff wording; Codebuff's roots and
  // released Freebuff clients still send the Codebuff one.
  BASE3_FREEBUFF_OPENING,
  BASE3_CODEBUFF_OPENING,
  // freebuff_bundled_agents.ts CLOUD_PLANNER_SYSTEM_PROMPT — planner roots.
  'You are Buffy, the Freebuff Cloud project planner.',
  // freebuff-desktop/.../services/mission.ts — the Desktop mission decider.
  // Its own opening rather than base3's: that prompt tells the model it is the
  // coding agent, and this one spends its length establishing the opposite
  // ("you never edit files or run commands"). Position 0 is the worst place to
  // say the wrong thing about who is reading.
  'You are Buffy, the auto-run agent behind Freebuff Desktop.',
  // common/src/project-understanding/agent.ts — the project-understanding agent.
  'You are Buffy, the project-understanding agent behind Freebuff.',
  // LEGACY — base2's opening before 92371caa8 (2026-07-07), for installs that
  // have not updated since.
  'You are Buffy, a strategic assistant that orchestrates complex coding tasks through specialized sub-agents.',
] as const

/**
 * True when `text` opens with one of the canonical freebuff root prompts.
 *
 * A byte-exact prefix test rather than a substring search.
 *
 * Leading whitespace is tolerated because template literals in the agent
 * definitions are `.trim()`ed at slightly different points; nothing else is.
 */
export function hasFreebuffRootSystemPromptOpening(text: string): boolean {
  const trimmed = text.trimStart()
  return FREEBUFF_ROOT_SYSTEM_PROMPT_OPENINGS.some((opening) =>
    trimmed.startsWith(opening),
  )
}

export function isFreebuffGeminiThinkerAgent(fullAgentId: string): boolean {
  const { publisherId, agentId } = parseAgentId(fullAgentId)
  if (!agentId) return false
  if (publisherId && publisherId !== 'codebuff') return false
  return agentId === FREEBUFF_GEMINI_THINKER_AGENT_ID
}

/**
 * True if this agent is permitted to call the premium Gemini Pro model — i.e.
 * one of the two gemini-thinker subagents (CLI `thinker-with-files-gemini` or
 * chat `thinker-gemini`). Publisher-spoof-safe like the other gates: a
 * non-codebuff publisher never matches.
 */
export function isFreebuffGeminiProAgent(fullAgentId: string): boolean {
  const { publisherId, agentId } = parseAgentId(fullAgentId)
  if (!agentId) return false
  if (publisherId && publisherId !== 'codebuff') return false
  return FREEBUFF_GEMINI_PRO_AGENT_IDS.has(agentId)
}

/**
 * Check if a specific agent is allowed to use a specific model in FREE mode.
 * This is the strictest check - validates both the agent AND model combination.
 *
 * Returns true only if:
 * 1. The agent has a valid agent ID
 * 2. The agent is in the allowed free-mode agents list
 * 3. The agent is either internal or published by 'codebuff' (prevents spoofing)
 * 4. The model is in that agent's allowed model set
 */
export function isFreeModeAllowedAgentModel(
  fullAgentId: string,
  model: string,
): boolean {
  const { publisherId, agentId } = parseAgentId(fullAgentId)

  // Must have a valid agent ID
  if (!agentId) return false

  // Must be either internal (no publisher) or from codebuff
  if (publisherId && publisherId !== 'codebuff') return false

  // Get the allowed models for this agent
  const allowedModels = FREE_MODE_AGENT_MODELS[agentId]
  if (!allowedModels) return false

  // Empty set means programmatic agent (no LLM calls expected)
  // For these, any model check should fail (they shouldn't be making LLM calls)
  if (allowedModels.size === 0) return false

  return matchesAllowedModel(allowedModels, model)
}

function matchesAllowedModel(
  allowedModels: ReadonlySet<string>,
  model: string,
): boolean {
  // Exact match first
  if (allowedModels.has(model)) return true

  // OpenRouter may return dated variants (e.g. "minimax/minimax-m3-20260211")
  // so also accept a date suffix, and nothing after it. Do not accept
  // arbitrary suffixes: "mimo-v2.5-pro" must not match the non-pro "mimo-v2.5"
  // allowlist entry, and an OpenRouter variant after the date
  // ("-20260211:nitro", ":floor", ":online") changes routing or adds billed
  // features on our key.
  for (const allowed of allowedModels) {
    const prefix = allowed + '-'
    if (model.startsWith(prefix)) {
      const suffix = model.slice(prefix.length)
      if (/^\d{6,8}$/.test(suffix)) return true
    }
  }

  return false
}

/**
 * A model the SERVER substituted, running on an agent free mode already knows.
 *
 * Most free-mode roots are pinned to exactly one model — `base3-free-deepseek-
 * flash` allows Flash and nothing else — which assumes the model a request
 * carries is the one its client picked. That stops being true whenever the
 * server overrides the pick, which now happens two ways: a model LEAVES A TIER
 * (Flash left the limited tier on 2026-08-18) or a model is PAUSED for free
 * mode entirely (V4 Pro, later the same day). Admission and
 * `checkSessionAdmissible` both substitute, and the request reaches a pinned
 * root carrying the model WE chose.
 *
 * Both halves of the free-mode decision must admit that request — the gate in
 * chat/completions and the billing check in llm-api/helpers.ts. If they
 * disagree it falls into the METERED path: credit ledger writes for an account
 * with no balance.
 *
 * Cannot be an escalation, which is what the allowlist exists to prevent. Both
 * accepted targets are models the server picks for users it is stepping DOWN,
 * never up: the limited tier's default (DeepSeek V4 Flash since 2026-09-02),
 * and the always-available fallback every surface lands on when a premium pool
 * is spent (MiMo 2.5). They named the same model from 2026-08-18 to 09-02 and
 * are checked separately because that was a coincidence of the catalog rather
 * than a rule; both are unmetered, so admitting either meters nothing.
 */
export function isLimitedTierSubstitutedModel(
  fullAgentId: string,
  model: string,
): boolean {
  if (
    model !== LIMITED_FREEBUFF_MODEL_ID &&
    model !== FALLBACK_FREEBUFF_MODEL_ID
  ) {
    return false
  }

  const { publisherId, agentId } = parseAgentId(fullAgentId)
  if (!agentId) return false
  if (publisherId && publisherId !== 'codebuff') return false

  // Known free-mode agent, and not a programmatic one (empty set) — the same
  // two conditions isFreeModeAllowedAgentModel checks before the model itself.
  const allowedModels = FREE_MODE_AGENT_MODELS[agentId]
  return !!allowedModels && allowedModels.size > 0
}

/**
 * Check if an agent is a free tier agent (see FREE_TIER_AGENT_MODELS). Billing
 * also requires one of its models: see isFreeAgentModel.
 *
 * Handles all agent ID formats:
 * - 'file-picker'
 * - 'file-picker@1.0.0'
 * - 'codebuff/file-picker@0.0.2'
 */
export function isFreeAgent(fullAgentId: string): boolean {
  const { publisherId, agentId } = parseAgentId(fullAgentId)

  // Must have a valid agent ID
  if (!agentId) return false

  // Must be in the free tier agents list
  if (!Object.hasOwn(FREE_TIER_AGENT_MODELS, agentId)) return false

  // Must be either internal (no publisher) or from codebuff
  // This prevents publisher spoofing attacks
  if (publisherId && publisherId !== 'codebuff') return false

  return true
}

/**
 * Check if a free tier agent running this model should be free (no credit
 * charge) for small requests. This is separate from FREE mode - these agents
 * get free credits only when the cost would be trivial (<5 credits).
 */
export function isFreeAgentModel(fullAgentId: string, model: string): boolean {
  if (!isFreeAgent(fullAgentId)) return false
  const { agentId } = parseAgentId(fullAgentId)
  return matchesAllowedModel(FREE_TIER_AGENT_MODELS[agentId!]!, model)
}
