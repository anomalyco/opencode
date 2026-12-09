import type { ToolName } from '@codebuff/sdk'

/** Message shown when the user ends a freebuff session early. */
export const END_SESSION_MESSAGE =
  'Ending session. Your next message starts a new one; /model changes the model.'

// Agent IDs that should not be rendered in the CLI UI. Matched as substrings
// so both bundled ids ('context-pruner') and publisher-qualified ids
// ('codebuff/context-pruner@1.0.0') are covered.
export const HIDDEN_AGENT_IDS = ['context-pruner'] as const

// Tool names that should be collapsed by default when rendered
// Uses ToolName type to ensure only valid tool names are added
export const COLLAPSED_BY_DEFAULT_TOOL_NAMES: readonly ToolName[] = [
  'set_output',
] as const

/**
 * Check if a tool should be collapsed by default
 */
export const shouldCollapseToolByDefault = (toolName: string): boolean => {
  return COLLAPSED_BY_DEFAULT_TOOL_NAMES.includes(toolName as ToolName)
}

// Tools an agent may keep out of the transcript with `includeToolCall: false`.
// They only change the agent's own state. Any other hidden call, such as a
// file read or a terminal command, is still drawn (collapsed): the Privacy
// Policy says files an agent reads and commands it runs are shown.
export const AGENT_HIDEABLE_TOOL_NAMES: readonly ToolName[] = [
  'set_output',
  'set_messages',
  'add_message',
] as const

export const canAgentHideToolCall = (toolName: string): boolean => {
  return AGENT_HIDEABLE_TOOL_NAMES.includes(toolName as ToolName)
}

/**
 * Check if an agent ID should be hidden from rendering
 */
export const shouldHideAgent = (agentId: string): boolean => {
  return HIDDEN_AGENT_IDS.some((hiddenId) => agentId.includes(hiddenId))
}

// Agent IDs that should be collapsed by default when they start
export const COLLAPSED_BY_DEFAULT_AGENT_IDS = [
  'file-picker',
  'code-reviewer-selector',
  'thinker-selector',
  'best-of-n-selector',
  'basher',
  'code-searcher',
  'directory-lister',
  'glob-matcher',
  'researcher-web',
  'researcher-docs',
  // Fan-out workers: one message can hold many, and expanded each draws every
  // tool block it runs on each streamed frame. Pagination does not bound that.
  'fast-worker',
] as const

/**
 * Check if an agent should be collapsed by default
 */
export const shouldCollapseByDefault = (agentType: string): boolean => {
  return COLLAPSED_BY_DEFAULT_AGENT_IDS.some((collapsedId) =>
    agentType.includes(collapsedId),
  )
}

/**
 * Rules for collapsing child agents when spawned by specific parent agents.
 * Key: parent agent type pattern, Value: array of child agent type patterns to collapse
 */
export const PARENT_CHILD_COLLAPSE_RULES: Record<string, string[]> = {
  'code-reviewer-multi-prompt': ['code-reviewer'],
}

/**
 * Check if a child agent should be collapsed when spawned by a specific parent
 */
export const shouldCollapseForParent = (
  childAgentType: string,
  parentAgentType: string | undefined,
): boolean => {
  if (!parentAgentType) {
    return false
  }

  for (const [parentPattern, childPatterns] of Object.entries(
    PARENT_CHILD_COLLAPSE_RULES,
  )) {
    if (parentAgentType.includes(parentPattern)) {
      for (const childPattern of childPatterns) {
        if (childAgentType.includes(childPattern)) {
          return true
        }
      }
    }
  }

  return false
}

// Agent IDs that should render as simple text instead of full agent boxes
export const SIMPLE_TEXT_AGENT_IDS = [
  'best-of-n-selector',
  'best-of-n-selector-gemini',
  'best-of-n-selector2',
] as const

/**
 * Check if an agent should render as simple text instead of a full agent box
 */
export const shouldRenderAsSimpleText = (agentType: string): boolean => {
  return SIMPLE_TEXT_AGENT_IDS.some((simpleTextId) =>
    agentType.includes(simpleTextId),
  )
}

// Agent IDs that show progress-focused previews (multi-prompt editors)
export const MULTI_PROMPT_EDITOR_IDS = ['editor-multi-prompt'] as const

/**
 * Check if an agent should show progress-focused preview when collapsed
 */
export const isMultiPromptEditor = (agentType: string): boolean => {
  return MULTI_PROMPT_EDITOR_IDS.some((id) => agentType.includes(id))
}

/**
 * Which harness the Freebuff picker models run.
 *
 * Unlike Web and Cloud, the CLI has no server-side base3 kill switch: changing
 * this routing after release requires another CLI release. The earlier Flash
 * benchmark and rollback rationale remain documented in
 * docs/freebuff-base3-harness.md so future harness changes preserve that
 * context.
 */
export const CLI_HARNESS: 'base2' | 'base3' = 'base3'

/**
 * The CLI's one agent mode. Its root resolves through the selected freebuff
 * model at send time (getAgentIdForMode).
 */
export type AgentMode = 'LITE'

/**
 * Maps CLI agent mode to cost mode for billing: 'free' is the session gate,
 * rate limits, and 0 credits for allowlisted agent+model combos.
 */
export const AGENT_MODE_TO_COST_MODE = {
  LITE: 'free',
} as const satisfies Record<AgentMode, 'free'>
