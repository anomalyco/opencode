import { z } from 'zod/v4'
import type { ReasoningEffort } from '../constants/reasoning-effort'

/**
 * Claude Code and Codex running inside a Cloud chat's VM (docs/freebuff-desktop-cloud.md,
 * "Claude Code and Codex in Cloud"). A run request names one with `agent`; without it the
 * run is the Freebuff agent, as before.
 *
 * The CLI runs in the VM, but no credential does: it calls the Cloud API's agent proxy with
 * a token that is valid only while its run is running, and the proxy adds the account's own
 * credential. Codex uses the account's Sign in with ChatGPT; Claude Code uses a key saved
 * for it here (an Anthropic API key or a `claude setup-token` token).
 */
export const CLOUD_CLI_AGENTS = ['claude-code', 'codex'] as const
export type CloudCliAgent = (typeof CLOUD_CLI_AGENTS)[number]
export const cloudCliAgentSchema = z.enum(CLOUD_CLI_AGENTS)

export const CLOUD_CLI_AGENT_LABELS: Record<CloudCliAgent, string> = {
  'claude-code': 'Claude Code',
  codex: 'Codex',
}

/**
 * The CLI agents a chat can run on the user's own computer (device execution): the Cloud agents,
 * plus Antigravity (`agy`), Google's CLI driven over the Agent Client Protocol. Antigravity is
 * native-only: it signs in with the user's own Google account inside its own runtime, which Cloud
 * must never hold (its terms forbid using that sign-in outside the official runtime), so it is
 * never a Cloud VM agent and never in CLOUD_CLI_AGENTS.
 */
export const NATIVE_CLI_AGENTS = [...CLOUD_CLI_AGENTS, 'antigravity'] as const
export type NativeCliAgent = (typeof NATIVE_CLI_AGENTS)[number]
export const nativeCliAgentSchema = z.enum(NATIVE_CLI_AGENTS)

export const NATIVE_CLI_AGENT_LABELS: Record<NativeCliAgent, string> = {
  ...CLOUD_CLI_AGENT_LABELS,
  antigravity: 'Antigravity',
}

export function isCloudCliAgent(agent: string | null | undefined): agent is CloudCliAgent {
  return (CLOUD_CLI_AGENTS as readonly string[]).includes(agent ?? '')
}

export function isNativeCliAgent(agent: string | null | undefined): agent is NativeCliAgent {
  return (NATIVE_CLI_AGENTS as readonly string[]).includes(agent ?? '')
}

/**
 * Non-default Codex inference speed tiers (`serviceTier` on `app-server` / `service_tier` on
 * Responses API). Omitted or null means Standard (Codex's default). Codex maps `"fast"` to
 * `"priority"` internally and accepts `"ultrafast"` on supported models/plans.
 */
export const CODEX_SERVICE_TIERS = ['fast', 'ultrafast'] as const
export type CodexServiceTier = (typeof CODEX_SERVICE_TIERS)[number]
export const codexServiceTierSchema = z.enum(CODEX_SERVICE_TIERS)

export const CODEX_SERVICE_TIER_LABELS: Record<CodexServiceTier, string> = {
  fast: 'Fast',
  ultrafast: 'Ultrafast',
}

export const CODEX_SERVICE_TIER_DESCRIPTIONS: Record<CodexServiceTier, string> = {
  fast: '2x speed, increased usage',
  ultrafast: 'Fastest available responses',
}

export function isCodexServiceTier(value: unknown): value is CodexServiceTier {
  return (CODEX_SERVICE_TIERS as readonly string[]).includes(value as string)
}

/** Normalizes a Codex catalog or API tier id (`"priority"` and `"fast"` both mean Fast). */
export function normalizeCodexServiceTier(value: unknown): CodexServiceTier | null {
  if (value === 'fast' || value === 'priority') return 'fast'
  if (value === 'ultrafast') return 'ultrafast'
  return null
}

const CLOUD_CLAUDE_THROUGH_XHIGH = ['low', 'medium', 'high', 'xhigh', 'max'] as const
const CLOUD_CLAUDE_NO_XHIGH = ['low', 'medium', 'high', 'max'] as const
const CLOUD_CODEX_THROUGH_ULTRA = ['low', 'medium', 'high', 'xhigh', 'max', 'ultra'] as const
const CLOUD_CODEX_THROUGH_XHIGH = ['low', 'medium', 'high', 'xhigh', 'max'] as const
const CLOUD_CODEX_FAST_AND_ULTRAFAST = ['fast', 'ultrafast'] as const
const CLOUD_CODEX_FAST_ONLY = ['fast'] as const

export type CloudCliModel = {
  id: string
  label: string
  tagline: string
  efforts?: readonly ReasoningEffort[]
  serviceTiers?: readonly CodexServiceTier[]
}

/**
 * The Claude models Cloud offers, its default (Opus 5.5) first: the newest of each family, with the
 * ids and descriptions Claude Code gives them on Desktop (freebuff-desktop/src/shared/models.ts).
 * A new chat, a fresh pick and a newly saved API key's provider rows get these.
 */
export const CLOUD_CLAUDE_MODELS: readonly CloudCliModel[] = [
  {
    id: 'claude-opus-5-5',
    label: 'Opus 5.5',
    tagline: 'Best for everyday, complex tasks',
    efforts: CLOUD_CLAUDE_THROUGH_XHIGH,
  },
  {
    id: 'claude-fable-5-2',
    label: 'Fable 5.2',
    tagline: 'Most capable for your hardest and longest-running tasks',
    efforts: CLOUD_CLAUDE_THROUGH_XHIGH,
  },
  {
    id: 'claude-sonnet-5-5',
    label: 'Sonnet 5.5',
    tagline: 'Efficient for routine tasks',
    efforts: CLOUD_CLAUDE_THROUGH_XHIGH,
  },
  {
    id: 'claude-haiku-5-5',
    label: 'Haiku 5.5',
    tagline: 'Fastest for quick answers',
    efforts: CLOUD_CLAUDE_THROUGH_XHIGH,
  },
]

/**
 * Models Cloud offered before, which chats and saved picks may still name. The API still serves
 * them, so a chat on one keeps running it and lists it beside its family's newest, but nothing
 * offers one afresh: a new chat, a harness switch and a new key's rows get the offered list.
 */
const CLOUD_CLI_KEPT_MODELS: Record<CloudCliAgent, readonly CloudCliModel[]> = {
  'claude-code': [
    {
      id: 'claude-fable-5-1',
      label: 'Fable 5.1',
      tagline: 'Most capable for your hardest and longest-running tasks',
      efforts: CLOUD_CLAUDE_THROUGH_XHIGH,
    },
    {
      id: 'claude-sonnet-5',
      label: 'Sonnet 5',
      tagline: 'Efficient for routine tasks',
      efforts: CLOUD_CLAUDE_NO_XHIGH,
    },
  ],
  codex: [],
}

/** Same ids as Desktop's Codex fallback list; the ChatGPT plan decides what it may run. */
export const CLOUD_CODEX_MODELS: readonly CloudCliModel[] = [
  {
    id: 'gpt-6-sol',
    label: 'GPT-6-Sol',
    tagline: 'Reliable agentic workhorse for everyday tasks',
    efforts: CLOUD_CODEX_THROUGH_ULTRA,
    serviceTiers: CLOUD_CODEX_FAST_ONLY,
  },
  {
    id: 'gpt-6.1-sol',
    label: 'GPT-6.1-Sol',
    tagline: 'Previous agentic workhorse for everyday tasks',
    efforts: CLOUD_CODEX_THROUGH_ULTRA,
    serviceTiers: CLOUD_CODEX_FAST_AND_ULTRAFAST,
  },
  {
    id: 'gpt-6.2-sol',
    label: 'GPT-6.2-Sol',
    tagline: 'Fast, go-to model for coding and everyday work',
    efforts: CLOUD_CODEX_THROUGH_ULTRA,
    serviceTiers: CLOUD_CODEX_FAST_AND_ULTRAFAST,
  },
  {
    id: 'gpt-6.2-astra',
    label: 'GPT-6.2-Astra',
    tagline: 'Most capable model for complex coding and professional work',
    efforts: CLOUD_CODEX_THROUGH_ULTRA,
    serviceTiers: CLOUD_CODEX_FAST_AND_ULTRAFAST,
  },
  {
    id: 'gpt-6-astra',
    label: 'GPT-6-Astra',
    tagline: 'Most capable model for complex, demanding work',
    efforts: CLOUD_CODEX_THROUGH_ULTRA,
    serviceTiers: CLOUD_CODEX_FAST_AND_ULTRAFAST,
  },
  {
    id: 'gpt-6-luna',
    label: 'GPT-6-Luna',
    tagline: 'Fast and affordable agentic coding model',
    efforts: CLOUD_CODEX_THROUGH_XHIGH,
    serviceTiers: CLOUD_CODEX_FAST_ONLY,
  },
]

/** The models a Cloud chat may be started on or switched to, the default first. */
export function cloudCliModels(agent: CloudCliAgent): readonly CloudCliModel[] {
  return agent === 'claude-code' ? CLOUD_CLAUDE_MODELS : CLOUD_CODEX_MODELS
}

/** What a chat on `keep` lists: the offered models, then `keep` when it is an older one Cloud still runs. */
export function cloudCliModelsKeeping(
  agent: CloudCliAgent,
  keep: string | null | undefined,
): readonly CloudCliModel[] {
  const kept = keep ? CLOUD_CLI_KEPT_MODELS[agent].find((entry) => entry.id === keep) : undefined
  return kept ? [...cloudCliModels(agent), kept] : cloudCliModels(agent)
}

/** Claude's model families, most capable first. */
const CLAUDE_FAMILIES = ['fable', 'opus', 'sonnet', 'haiku'] as const
type ClaudeFamily = (typeof CLAUDE_FAMILIES)[number]
/** `claude-opus-5-5`, `claude-sonnet-5`, `claude-haiku-4-5-20251001`: family, major, minor, date. */
const CLAUDE_MODEL_ID = /^claude-(fable|opus|sonnet|haiku)-(\d+)(?:-(\d{1,2}))?(?:-\d{8})?$/

function claudeModelVersion(id: string) {
  const match = id.match(CLAUDE_MODEL_ID)
  if (!match) return null
  const family = match[1] as ClaudeFamily
  const major = Number(match[2])
  const minor = match[3] === undefined ? 0 : Number(match[3])
  const name = family[0]!.toUpperCase() + family.slice(1)
  return {
    family,
    rank: major * 100 + minor,
    label: `${name} ${major}${match[3] === undefined ? '' : `.${minor}`}`,
  }
}

/** A Claude model's name with its version (`claude-opus-5-5` is "Opus 5.5"); null for another id. */
export function claudeModelName(id: string): string | null {
  return claudeModelVersion(id)?.label ?? null
}

/**
 * The model a fresh pick of `id` starts on: the offered newest of its family when `id` is an older
 * version of it (`claude-opus-4-5` starts on `claude-opus-5-5`), else `id` as it is. Null when `id`
 * is not a versioned Claude id, which names no model a pick can be checked against.
 */
export function currentClaudeModel(id: string): string | null {
  const asked = claudeModelVersion(id)
  if (!asked) return null
  const newest = CLOUD_CLAUDE_MODELS.find((entry) => claudeModelVersion(entry.id)?.family === asked.family)
  const offered = newest ? claudeModelVersion(newest.id) : null
  return newest && offered && offered.rank > asked.rank ? newest.id : id
}

/**
 * Claude Code's models as a picker lists them: the newest of each family, most capable first,
 * each named with its version. Claude Code names its own rows by family alone ("Opus"), and
 * Desktop lists every version until the CLI has answered, so showing either list as it came made
 * the picker change under the reader. `keep` (the model a chat is on) stays listed after its
 * family's newest. A row that is not a versioned Claude id keeps its name and comes last.
 */
export function claudePickerModels<T extends { id: string; label: string }>(
  models: readonly T[],
  keep?: string | null,
): T[] {
  const newest = new Map<ClaudeFamily, { row: T; rank: number }>()
  const others: T[] = []
  for (const row of models) {
    const version = claudeModelVersion(row.id)
    if (!version) {
      others.push(row)
      continue
    }
    const named = { ...row, label: version.label }
    const current = newest.get(version.family)
    if (!current || version.rank > current.rank)
      newest.set(version.family, { row: named, rank: version.rank })
  }
  const kept = keep ? models.find((row) => row.id === keep) : undefined
  const keptVersion = kept ? claudeModelVersion(kept.id) : null
  return [
    ...CLAUDE_FAMILIES.flatMap((family) => {
      const head = newest.get(family)?.row
      if (!head) return []
      return kept && keptVersion?.family === family && head.id !== kept.id
        ? [head, { ...kept, label: keptVersion.label }]
        : [head]
    }),
    ...others,
  ]
}

/** A model Cloud runs: one it offers, or an older one a chat or saved pick still names. */
export function isCloudCliModel(agent: CloudCliAgent, model: string): boolean {
  return cloudCliModelsKeeping(agent, model).some((entry) => entry.id === model)
}

/**
 * A picker value for a CLI agent's model, kept apart from Freebuff catalog ids and
 * `byok:` provider ids: `agent:<agent>:<model>`.
 */
export function cloudCliModelValue(agent: CloudCliAgent, model: string) {
  return `agent:${agent}:${model}`
}

export function parseCloudCliModelValue(
  value: string | null | undefined,
): { agent: CloudCliAgent; model: string } | null {
  const match = value?.match(/^agent:(claude-code|codex):([a-z0-9][a-z0-9.-]{0,99})$/)
  if (!match) return null
  const agent = match[1] as CloudCliAgent
  return isCloudCliModel(agent, match[2]!) ? { agent, model: match[2]! } : null
}

/** What a Claude Code credential is; never its value. */
export const CLAUDE_CREDENTIAL_KINDS = ['api_key', 'oauth_token'] as const
export type ClaudeCredentialKind = (typeof CLAUDE_CREDENTIAL_KINDS)[number]

/**
 * `sk-ant-api…` is an Anthropic Console API key; `sk-ant-oat…` is the long-lived token
 * `claude setup-token` prints for a Claude subscription.
 */
export function claudeCredentialKind(value: string): ClaudeCredentialKind | null {
  if (!/^sk-ant-[A-Za-z0-9_-]{20,400}$/.test(value)) return null
  return value.startsWith('sk-ant-oat') ? 'oauth_token' : 'api_key'
}

/**
 * The code Claude's sign-in page shows to paste back into `claude setup-token`: `<code>#<state>`.
 * Claude Code refuses either half alone ("Invalid code. Please make sure the full code was
 * copied"), and double-clicking the code selects only one half.
 */
export function isSetupTokenCode(value: string): boolean {
  return /^[A-Za-z0-9_-]{8,512}#[A-Za-z0-9_-]{8,512}$/.test(value)
}

/** A pasted sign-in code without the spaces and line breaks a copy of a wrapped line brings. */
export function setupTokenCodeFrom(pasted: string): string {
  return pasted.replace(/\s+/g, '')
}

export const claudeCredentialInputSchema = z
  .object({ key: z.string().trim().min(1).max(512) })
  .strict()

export type CloudAgentCredentialStatus = {
  claudeCode: {
    kind: ClaudeCredentialKind
    /** The last four characters, to tell two keys apart. */
    hint: string
    updatedAt: string
  } | null
  /**
   * Codex runs on an OpenAI API key saved for it, or else the account's Sign in
   * with ChatGPT. `apiKey` is absent from servers that predate the key.
   */
  codex: {
    signedIn: boolean
    apiKey?: { hint: string; updatedAt: string } | null
  }
}

/** `sk-…` (including `sk-proj-…`): an OpenAI API key for Codex. */
export function isOpenAiApiKey(value: string): boolean {
  return /^sk-[A-Za-z0-9_-]{20,400}$/.test(value) && !value.startsWith('sk-ant-')
}

/**
 * A Freebuff connection's current credential, for Desktop's local runs of the
 * same agent (`POST /api/v1/cloud/agent-credentials/:agent/access`). One login,
 * owned and refreshed by the server, runs both Cloud and this computer; the
 * local CLI's own login is the fallback when there is no connection. Never
 * served to a browser.
 */
export type CloudAgentAccess =
  | { agent: 'claude-code'; kind: ClaudeCredentialKind; token: string }
  | {
      agent: 'codex'
      /** Codex's OpenAI API key. Codex runs on it, when present, instead of the sign-in. */
      apiKey?: string
      /** The ChatGPT sign-in, when there is one; its models need it even beside a key. */
      accessToken?: string
      accountId?: string | null
      /** Epoch milliseconds. */
      expiresAt?: number
    }

/** A picker value for a CLI agent's model on this computer; the same `agent:<agent>:<model>` shape. */
export function nativeCliModelValue(agent: NativeCliAgent, model: string) {
  return `agent:${agent}:${model}`
}

/** Device catalogs come from the installed CLI, independently of the VM allowlist. */
export function parseNativeCliModelValue(value: string | null | undefined): { agent: NativeCliAgent; model: string } | null {
  const match = value?.match(/^agent:(claude-code|codex|antigravity):([a-zA-Z0-9][a-zA-Z0-9._:/-]{0,199})$/)
  return match ? { agent: match[1] as NativeCliAgent, model: match[2]! } : null
}
