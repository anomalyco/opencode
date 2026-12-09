export function estimateTokens(text: string): number {
  // Heuristic: ~4 chars per token for English, ~2 for CJK/Indonesian-ish dense text.
  // Good enough for routing thresholds; not for billing.
  return Math.ceil(text.length / 3.5)
}

export function estimateMessageTokens(messages: ReadonlyArray<{ readonly content?: string }>): number {
  let total = 0
  for (const message of messages) {
    if (typeof message.content === "string") total += estimateTokens(message.content)
  }
  return total
}
