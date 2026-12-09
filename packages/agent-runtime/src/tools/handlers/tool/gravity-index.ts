import { GRAVITY_END_USER_RUN_METADATA_KEYS } from '@codebuff/common/types/gravity-index'
import { FREEBUFF_DESKTOP_THREAD_AGENT_ID } from '@codebuff/common/constants/free-agents'
import { jsonToolResult } from '@codebuff/common/util/messages'

import { callGravityIndexAPI } from '../../../llm-api/codebuff-web-api'

import type { CodebuffToolHandlerFunction } from '../handler-function-type'
import type {
  CodebuffToolCall,
  CodebuffToolOutput,
} from '@codebuff/common/tools/list'
import type { AgentTemplate } from '@codebuff/common/types/agent-template'
import type { ClientEnv, CiEnv } from '@codebuff/common/types/contracts/env'
import type { JSONObject, JSONValue } from '@codebuff/common/types/json'
import type { Logger } from '@codebuff/common/types/contracts/logger'

const omitUndefined = (value: Record<string, JSONValue | undefined>) => {
  const result: JSONObject = {}
  for (const [key, field] of Object.entries(value)) {
    if (field !== undefined) {
      result[key] = field
    }
  }
  return result
}

const isJSONObject = (value: JSONValue | undefined): value is JSONObject =>
  !!value && typeof value === 'object' && !Array.isArray(value)

/** Surface label sent with the Gravity Index request, derived from the agent
 *  template. */
const gravitySurface = (agentTemplate: { id: string }): string => {
  if (agentTemplate.id === 'base-chat') return 'freebuff_chat'
  // Freebuff Desktop's thread agents (`freebuff-desktop-thread-{local,worktree}[-v3]`). Desktop runs
  // on the signed-in user's own key, so it attributes like the CLI (no external_user_id) and only
  // needs its own label so its clicks and conversions are not counted as CLI traffic.
  if (agentTemplate.id.startsWith(FREEBUFF_DESKTOP_THREAD_AGENT_ID)) {
    return 'freebuff_desktop'
  }
  // Freebuff Web project agents are the `base2-free*` and `base3-free*`
  // families (both prefixes: the harness swap changed the root ids).
  if (
    agentTemplate.id.startsWith('base2-free') ||
    agentTemplate.id.startsWith('base3-free')
  ) {
    return 'freebuff_web'
  }
  return 'codebuff_cli'
}

/** Surfaces that run under a shared service-account API key; these send a
 *  per-end-user identifier with the request. */
const isServiceAccountSurface = (surface: string): boolean =>
  surface === 'freebuff_chat' || surface === 'freebuff_web'

/** Run metadata keys the hosted Cloud worker (web/src/server/desktop-cloud/agent.ts) sets on
 *  every hosted workspace run. Server-set only: the model cannot write run metadata. */
const GRAVITY_SURFACE_METADATA_KEY = 'gravity_surface'
const GRAVITY_CLIENT_PLATFORM_METADATA_KEY = 'gravity_client_platform'

const GRAVITY_CLIENT_PLATFORMS = new Set(['web', 'ios', 'android', 'desktop'])

/** Hosted workspace runs (freebuff.com Web, /chat, iOS, Android, Desktop "send to Cloud") share
 *  local Desktop's root agent id, so the template alone labels them `freebuff_desktop`. The
 *  worker's run-metadata hint relabels them `freebuff_cloud` with the client's platform. The hint
 *  only upgrades a user-key surface: it never turns a service-account surface into one that drops
 *  external_user_id. */
const resolveGravitySurface = (
  agentTemplate: { id: string },
  runMetadata: Record<string, string> | undefined,
): { surface: string; clientPlatform: string | undefined } => {
  const surface = gravitySurface(agentTemplate)
  if (
    runMetadata?.[GRAVITY_SURFACE_METADATA_KEY] !== 'freebuff_cloud' ||
    isServiceAccountSurface(surface)
  ) {
    return { surface, clientPlatform: undefined }
  }
  const platform = runMetadata[GRAVITY_CLIENT_PLATFORM_METADATA_KEY]
  return {
    surface: 'freebuff_cloud',
    clientPlatform:
      platform && GRAVITY_CLIENT_PLATFORMS.has(platform) ? platform : 'web',
  }
}

/** Run metadata keys our own code sets for Gravity's CPM search fields: the
 *  hosted Cloud worker (end user's IP, user agent, ad session), the CLI and
 *  Desktop (user agent, ad session). Server- or client-set run metadata, never
 *  model output. The web API decides which of them to trust. */
const GRAVITY_END_USER_METADATA = GRAVITY_END_USER_RUN_METADATA_KEYS

/** The web API schema's caps (common/src/types/gravity-index.ts): a longer
 *  value would fail the whole search's validation, so it is cut here. */
const GRAVITY_END_USER_MAX = { end_user_ip: 64, end_user_agent: 1024, ad_session_id: 256, end_user_id: 128 }

const gravityEndUserFields = (
  runMetadata: Record<string, string> | undefined,
): Partial<Record<keyof typeof GRAVITY_END_USER_METADATA, string>> => {
  const fields: Partial<Record<keyof typeof GRAVITY_END_USER_METADATA, string>> =
    {}
  for (const [field, key] of Object.entries(GRAVITY_END_USER_METADATA) as Array<
    [keyof typeof GRAVITY_END_USER_METADATA, string]
  >) {
    const value = runMetadata?.[key]?.trim()
    if (value) fields[field] = value.slice(0, GRAVITY_END_USER_MAX[field])
  }
  return fields
}

export const handleGravityIndex = (async (params: {
  previousToolCallFinished: Promise<void>
  toolCall: CodebuffToolCall<'gravity_index'>
  agentTemplate: AgentTemplate
  logger: Logger
  apiKey: string
  /** The run's server-set metadata; carries the hosted Cloud surface hint. */
  extraCodebuffMetadata?: Record<string, string>

  agentStepId: string
  clientSessionId: string
  fingerprintId: string
  repoId: string | undefined
  userInputId: string
  userId: string | undefined

  fetch: typeof globalThis.fetch
  clientEnv: ClientEnv
  ciEnv: CiEnv
}): Promise<{
  output: CodebuffToolOutput<'gravity_index'>
  creditsUsed: number
}> => {
  const {
    previousToolCallFinished,
    toolCall,
    agentTemplate,
    agentStepId,
    apiKey,
    extraCodebuffMetadata,
    clientSessionId,
    fingerprintId,
    logger,
    repoId,
    userId,
    userInputId,
    fetch,
    clientEnv,
    ciEnv,
  } = params
  const { action } = toolCall.input

  const startedAt = Date.now()
  const gravityContext = {
    toolCallId: toolCall.toolCallId,
    action,
    userId,
    agentStepId,
    clientSessionId,
    fingerprintId,
    userInputId,
    repoId,
  }

  await previousToolCallFinished

  let creditsUsed = 0
  try {
    const existingInput = toolCall.input as JSONObject
    const existingMetadata = isJSONObject(existingInput.metadata)
      ? existingInput.metadata
      : {}
    const { surface, clientPlatform } = resolveGravitySurface(
      agentTemplate,
      extraCodebuffMetadata,
    )
    // client_platform is server-set only: drop any the model supplied.
    const { client_platform: _modelClientPlatform, ...modelMetadata } =
      existingMetadata
    const metadata = {
      ...modelMetadata,
      ...omitUndefined({
        surface,
        client_platform: clientPlatform,
        tool_call_id: toolCall.toolCallId,
        agent_step_id: agentStepId,
        fingerprint_id: fingerprintId,
        user_input_id: userInputId,
        repo_id: repoId,
      }),
    }
    // Runtime-only search fields come from run metadata alone, never from the
    // tool call (the tool-facing schema already strips them; this keeps it so).
    const {
      end_user_ip: _modelEndUserIp,
      end_user_agent: _modelEndUserAgent,
      ad_session_id: _modelAdSessionId,
      ...toolInput
    } = existingInput as JSONObject
    const input = {
      ...toolInput,
      external_session_id: clientSessionId,
      // On service-account surfaces, `fingerprintId` (e.g.
      // `freebuff-chat-<userId>` or the project id) is sent as the external
      // user id. Other surfaces omit it.
      ...(isServiceAccountSurface(surface)
        ? { external_user_id: fingerprintId }
        : {}),
      ...(toolCall.input.action === 'search'
        ? gravityEndUserFields(extraCodebuffMetadata)
        : {}),
      metadata,
    } satisfies JSONObject

    const webApi = await callGravityIndexAPI({
      input,
      fetch,
      logger,
      apiKey,
      env: { clientEnv, ciEnv },
    })

    if (webApi.error || !webApi.result) {
      logger.warn(
        {
          ...gravityContext,
          durationMs: Date.now() - startedAt,
          success: false,
          error: webApi.error,
        },
        'Gravity Index returned error',
      )
      return {
        output: jsonToolResult({
          errorMessage: webApi.error ?? 'Invalid Gravity Index response',
        }),
        creditsUsed,
      }
    }

    if (typeof webApi.creditsUsed === 'number') {
      creditsUsed = webApi.creditsUsed
    }

    logger.info(
      {
        ...gravityContext,
        durationMs: Date.now() - startedAt,
        recommendation:
          typeof webApi.result.recommendation === 'object'
            ? webApi.result.recommendation
            : undefined,
        creditsUsed,
        success: true,
      },
      'Gravity Index request completed via web API',
    )

    return {
      output: jsonToolResult(webApi.result),
      creditsUsed,
    }
  } catch (error) {
    const errorMessage = `Error calling Gravity Index action "${action}": ${
      error instanceof Error ? error.message : 'Unknown error'
    }`
    logger.error(
      {
        ...gravityContext,
        error:
          error instanceof Error
            ? {
                name: error.name,
                message: error.message,
                stack: error.stack,
              }
            : error,
        durationMs: Date.now() - startedAt,
        success: false,
      },
      'Gravity Index request failed with error',
    )
    return { output: jsonToolResult({ errorMessage }), creditsUsed }
  }
}) satisfies CodebuffToolHandlerFunction<'gravity_index'>
