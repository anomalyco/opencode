import { createHash } from 'node:crypto'

import { validateAgents } from '@codebuff/sdk'
import { useCallback, useState } from 'react'

import { getAuthToken } from '../utils/auth'
import {
  getUserAgentDefinitions,
  loadAgentDefinitions,
} from '../utils/local-agent-registry'
import { hasSelectedByokConnection } from '../utils/byok'
import { logger } from '../utils/logger'

import type { AgentDefinition } from '@codebuff/sdk'

export type ValidationError = {
  id: string
  message: string
}

export type ValidationCheckResult = {
  success: boolean
  errors: ValidationError[]
}

/** BYOK runs validate local agent definitions without sending them to Freebuff. */
export const shouldValidateAgentsRemotely = (): boolean =>
  !hasSelectedByokConnection()

type AgentValidationResult = Awaited<ReturnType<typeof validateAgents>>

/** Verdicts by content hash, for this process. Transport failures are never kept. */
const verdictCache = new Map<string, AgentValidationResult>()
const VERDICT_CACHE_MAX = 32

/** Functions (handleSteps) count by their source; JSON alone would drop them. */
const contentHash = (value: unknown): string =>
  createHash('sha256')
    .update(
      JSON.stringify(value, (_key, v) =>
        typeof v === 'function' ? `fn:${String(v)}` : v,
      ),
    )
    .digest('hex')

const cachedValidation = async (
  key: unknown,
  run: () => Promise<AgentValidationResult>,
): Promise<AgentValidationResult> => {
  const hash = contentHash(key)
  const cached = verdictCache.get(hash)
  if (cached) return cached
  const result = await run()
  if (!result.validationErrors.some((error) => error.id === 'network_error')) {
    if (verdictCache.size >= VERDICT_CACHE_MAX) {
      const oldest = verdictCache.keys().next().value
      if (oldest !== undefined) verdictCache.delete(oldest)
    }
    verdictCache.set(hash, result)
  }
  return result
}

export const __resetAgentValidationCacheForTests = (): void => {
  verdictCache.clear()
}

const mergeResults = (
  results: AgentValidationResult[],
): AgentValidationResult => {
  const validationErrors = results.flatMap((result) => result.validationErrors)
  return {
    success: validationErrors.length === 0,
    validationErrors,
    errorCount: validationErrors.length,
  }
}

/**
 * Validate the definitions a send will run, using the inference source
 * selected when the send starts.
 *
 * Bundled definitions (with the user's mcp.json servers and agent ids merged
 * into the base agents) are checked locally against the shared schemas: they
 * shipped with this CLI, so only the user's own `.agents` definitions need the
 * hosted check, which resolves registry agents they spawn. With no user
 * agents, a send makes no request at all. The hosted check gets every local
 * id so references to bundled agents resolve without their definitions.
 *
 * The auth token rides along so a logged-in CLI behind a shared NAT is
 * admitted on its own per-user budget once the endpoint's per-IP budget is
 * spent; the endpoint itself stays anonymous.
 */
export const validateSelectedAgentDefinitions = async (
  agentDefinitions: AgentDefinition[],
  options?: {
    userAgentDefinitions?: AgentDefinition[]
  },
): Promise<AgentValidationResult> => {
  const userAgentDefinitions =
    options?.userAgentDefinitions ?? getUserAgentDefinitions()
  const remote =
    userAgentDefinitions.length > 0 &&
    shouldValidateAgentsRemotely()

  if (!remote) {
    return cachedValidation({ local: agentDefinitions }, () =>
      validateAgents(agentDefinitions),
    )
  }

  const userAgentIds = new Set(userAgentDefinitions.map((def) => def.id))
  const userDefinitions = agentDefinitions.filter((def) =>
    userAgentIds.has(def.id),
  )
  const bundledDefinitions = agentDefinitions.filter(
    (def) => !userAgentIds.has(def.id),
  )
  const allLocalAgentIds = agentDefinitions.map((def) => def.id)

  return mergeResults(
    await Promise.all([
      cachedValidation({ local: bundledDefinitions }, () =>
        validateAgents(bundledDefinitions),
      ),
      cachedValidation(
        { remote: userDefinitions, allLocalAgentIds },
        () =>
          validateAgents(userDefinitions, {
            remote: true,
            apiKey: getAuthToken(),
            allLocalAgentIds,
          }),
      ),
    ]),
  )
}

type UseAgentValidationResult = {
  validationErrors: ValidationError[]
  isValidating: boolean
  validate: () => Promise<ValidationCheckResult>
}

/**
 * Hook that provides agent validation functionality.
 * Call validate() manually to trigger validation (e.g., on message send).
 */
export const useAgentValidation = (): UseAgentValidationResult => {
  const [validationErrors, setValidationErrors] = useState<ValidationError[]>(
    [],
  )
  const [isValidating, setIsValidating] = useState(false)

  // Validate agents and update state
  // Returns validation result with success status and any errors
  const validate = useCallback(async (): Promise<ValidationCheckResult> => {
    setIsValidating(true)

    try {
      const agentDefinitions = loadAgentDefinitions()

      // Read selection at send time so changing provider never leaves a stale
      // render using the hosted validation endpoint.
      const validationResult = await validateSelectedAgentDefinitions(
        agentDefinitions,
      )

      if (validationResult.success) {
        setValidationErrors([])
        return { success: true, errors: [] }
      } else {
        // Transport failures block the send too; retain the reason for the UI
        // and diagnostics instead of silently aborting with an empty error list.
        setValidationErrors(validationResult.validationErrors)
        return { success: false, errors: validationResult.validationErrors }
      }
    } catch (error) {
      logger.error({ error }, 'Agent validation failed with exception')
      const errors = [
        {
          id: 'validation_error',
          message: error instanceof Error ? error.message : String(error),
        },
      ]
      setValidationErrors(errors)
      return { success: false, errors }
    } finally {
      setIsValidating(false)
    }
  }, [])

  return {
    validationErrors,
    isValidating,
    validate,
  }
}
