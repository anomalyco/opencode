import { Effect, Schedule } from "effect"

export const options = {
  app: { version: "test" },
  database: { path: ":memory:" },
  config: { content: JSON.stringify({ permissions: [{ action: "shell", resource: "*", effect: "ask" }] }) },
  fs: { filewatcher: false },
  models: { fetch: false },
} as const

export interface RequestInput {
  readonly method?: string
  readonly body?: unknown
  readonly headers?: Record<string, string>
}

export interface InteractionResponse {
  readonly status: number
  readonly body: unknown
}

export type InteractionRequest = (path: string, input?: RequestInput) => Effect.Effect<InteractionResponse>

export const makeRequest = (handler: (request: Request) => Promise<Response>): InteractionRequest => {
  return (path, input = {}) =>
    Effect.promise(async () => {
      const response = await handler(
        new Request(`http://opencode.local${path}`, {
          method: input.method ?? (input.body === undefined ? "GET" : "POST"),
          headers: { "content-type": "application/json", ...input.headers },
          body: input.body === undefined ? undefined : JSON.stringify(input.body),
        }),
      )
      const text = await response.text()
      return { status: response.status, body: text ? (JSON.parse(text) as unknown) : undefined }
    })
}

// Plugin activation installs the config's agent permissions; asking before then auto-allows.
export const waitForAskPermission = (request: InteractionRequest, headers: Record<string, string>) =>
  request("/api/agent", { headers }).pipe(
    Effect.map((response) =>
      (
        response.body as {
          data: Array<{ id: string; permissions: Array<{ action: string; resource: string; effect: string }> }>
        }
      ).data.some(
        (agent) =>
          agent.id === "build" &&
          agent.permissions.some((rule) => rule.action === "shell" && rule.resource === "*" && rule.effect === "ask"),
      ),
    ),
    Effect.repeat({ schedule: Schedule.spaced("10 millis"), until: (ready) => ready }),
    Effect.timeout("5 seconds"),
  )

export const untilEmpty = (request: InteractionRequest, path: string, headers: Record<string, string>) =>
  request(path, { headers }).pipe(
    Effect.repeat({
      schedule: Schedule.spaced("20 millis"),
      until: (response) =>
        Array.isArray((response.body as { data?: unknown[] } | undefined)?.data) &&
        (response.body as { data: unknown[] }).data.length === 0,
    }),
    Effect.timeout("1 second"),
    Effect.catch(() => request(path, { headers })),
  )
