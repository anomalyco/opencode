import type { SessionMessageInfo } from "@opencode/client"

export function sessionMetrics(sessionID: string, messages: readonly SessionMessageInfo[]) {
  return {
    version: 1,
    sessionID,
    operations: messages.flatMap((message) => {
      if (message.type !== "assistant") return []
      return [
        {
          operationID: message.id,
          model: {
            providerID: message.model.providerID,
            id: message.model.id,
            variant: message.model.variant ?? null,
          },
          startedAt: message.time.created,
          completedAt: message.time.completed ?? null,
          durationMs:
            message.time.completed === undefined || message.time.completed < message.time.created
              ? null
              : message.time.completed - message.time.created,
          responseDurationMs:
            message.time.streamed === undefined || message.time.streamed < message.time.created
              ? null
              : message.time.streamed - message.time.created,
          status:
            message.error?.type === "aborted"
              ? "cancelled"
              : message.error
                ? "failed"
                : message.time.completed === undefined
                  ? "unfinished"
                  : "completed",
          errorType: message.error?.type ?? null,
          tokens: message.tokens
            ? {
                input: message.tokens.input,
                output: message.tokens.output,
                reasoning: message.tokens.reasoning,
                cache: { read: message.tokens.cache.read, write: message.tokens.cache.write },
              }
            : null,
          storedCostUSD: message.cost ?? null,
          costBasis: message.cost === undefined ? null : "stored-accounting",
        },
      ]
    }),
  }
}
