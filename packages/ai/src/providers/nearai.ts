import { OpenAIChat } from "../protocols/openai-chat.js"
import { Provider } from "../provider.js"
import { RequestExecutor } from "../route/executor.js"

const DEFAULT_BASE_URL = "https://cloud-api.near.ai/v1"
const VERIFICATION_HEARTBEAT = new TextEncoder().encode(": nearai-verification-pending\n\n")
const HEARTBEAT_INTERVAL_MS = 10_000

type InferenceClient = import("@nearai/inference-sdk/node").InferenceClient

export type NearAIOptions = {
  /** Encrypt Chat Completions payloads to a verified model. Disabled by default. */
  readonly e2ee?: boolean
  /** Use Oblivious HTTP for Gateway exchanges that support it. Disabled by default. */
  readonly ohttp?: boolean
  /** Select the Chat E2EE wire version. The SDK currently defaults to v4. */
  readonly e2eeVersion?: 3 | 4
}

type TransportSettings = {
  readonly baseURL: string
  readonly headers?: Readonly<Record<string, string>>
  readonly e2ee: boolean
  readonly ohttp: boolean
  readonly e2eeVersion?: 3 | 4
}

const responseID = (value: unknown): string | undefined => {
  if (typeof value !== "object" || value === null || !("id" in value)) return undefined
  const id = value.id
  return typeof id === "string" && id.length > 0 ? id : undefined
}

/** Extract the signed completion ID from a Chat Completions SSE stream. */
export function completionID(body: Uint8Array): string {
  const text = new TextDecoder().decode(body)
  let completion: string | undefined
  for (const record of text.split(/\r?\n\r?\n/)) {
    const data = record
      .split(/\r?\n/)
      .filter((line) => line.startsWith("data:"))
      .map((line) => line.slice("data:".length).trim())
      .join("\n")

    if (!data || data === "[DONE]") continue

    let value: unknown
    try {
      value = JSON.parse(data)
    } catch {
      continue
    }

    const id = responseID(value)
    if (!id) continue
    if (completion !== undefined && completion !== id) {
      throw new Error("NEAR AI changed the completion ID within one stream; refusing unverified output.")
    }
    completion = id
  }

  if (completion === undefined) {
    throw new Error("NEAR AI returned a completion without an ID; refusing to process unverified output.")
  }
  return completion
}

/**
 * Hold SSE events until NEAR verifies the completion receipt. Comment heartbeats keep
 * OpenCode's response-chunk timeout alive without exposing provisional text or tool calls.
 */
function verifiedBody(response: Response, verify: (id: string) => Promise<unknown>): ReadableStream<Uint8Array> {
  if (!response.body) {
    throw new Error("NEAR AI returned an empty completion; refusing to process unverified output.")
  }

  const reader = response.body.getReader()
  let cancelled = false
  let heartbeat: ReturnType<typeof setInterval> | undefined

  return new ReadableStream<Uint8Array>({
    start(controller) {
      const chunks: Uint8Array[] = []
      let length = 0

      heartbeat = setInterval(() => {
        if (cancelled) return
        try {
          controller.enqueue(VERIFICATION_HEARTBEAT.slice())
        } catch {
          cancelled = true
          if (heartbeat) clearInterval(heartbeat)
          void reader.cancel()
        }
      }, HEARTBEAT_INTERVAL_MS)

      void (async () => {
        try {
          while (true) {
            const item = await reader.read()
            if (item.done) break
            chunks.push(item.value)
            length += item.value.byteLength
          }

          if (cancelled) return

          const body = new Uint8Array(length)
          let offset = 0
          for (const chunk of chunks) {
            body.set(chunk, offset)
            offset += chunk.byteLength
          }
          chunks.length = 0

          await verify(completionID(body))
          if (cancelled) return

          controller.enqueue(body)
          controller.close()
        } catch (error) {
          if (!cancelled) controller.error(error)
        } finally {
          if (heartbeat) clearInterval(heartbeat)
        }
      })()
    },
    async cancel(reason) {
      cancelled = true
      if (heartbeat) clearInterval(heartbeat)
      await reader.cancel(reason)
    },
  })
}

function nearAIFetch(settings: TransportSettings): typeof globalThis.fetch {
  // Reuse a client for the same key so verified Gateway/model attestations can be cached.
  // Requests already in flight retain their client if the configured credential changes.
  let credential: string | undefined
  let client: Promise<InferenceClient> | undefined

  const getClient = (apiKey: string) => {
    if (client && credential === apiKey) return client

    credential = apiKey
    const pending = import("@nearai/inference-sdk/node").then(
      ({ InferenceClient: Client }) =>
        new Client({
          apiKey,
          baseUrl: settings.baseURL,
          headers: settings.headers,
          e2ee: settings.e2ee,
          e2eeVersion: settings.e2eeVersion,
          ohttp: settings.ohttp,
          // OHTTP currently requires Ed25519 signatures.
          signingAlgo: "ed25519",
        }),
    )
    client = pending
    void pending.catch(() => {
      if (client === pending) {
        client = undefined
        credential = undefined
      }
    })
    return pending
  }

  return async (input, init) => {
    const request = input instanceof Request && init === undefined ? input : new Request(input, init)
    const apiKey = /^Bearer\s+(.+)$/i.exec(request.headers.get("authorization") ?? "")?.[1]?.trim()
    if (!apiKey) {
      throw new Error("NEAR AI requires a Bearer API key. Set NEARAI_API_KEY or configure provider.apiKey.")
    }

    const inference = await getClient(apiKey)
    const response = await inference.fetch(request)
    if (!response.ok) return response

    // The SDK retains the original response bytes and exposes the receipt after body consumption.
    // Return the headers immediately, then release the response only after signature verification.
    const headers = new Headers(response.headers)
    headers.delete("content-length")
    headers.delete("content-encoding")

    return new Response(verifiedBody(response, (id) => inference.verifyResponse(id)), {
      status: response.status,
      statusText: response.statusText,
      headers,
    })
  }
}

function verifiedTransport(settings: TransportSettings): typeof OpenAIChat.httpTransport {
  const fetch = nearAIFetch(settings)

  return {
    ...OpenAIChat.httpTransport,
    execute(prepared, request, runtime, options) {
      // Preserve OpenCode's executor middleware, timeout and error classification. The NEAR SDK
      // owns the underlying attested Gateway transport and TLS pinning for its internal calls.
      const execute: typeof runtime.http.execute = (httpRequest, middleware) =>
        runtime.http.execute(httpRequest, RequestExecutor.withFetch(fetch, middleware))

      return OpenAIChat.httpTransport.execute(
        prepared,
        request,
        { ...runtime, http: { ...runtime.http, execute } },
        options,
      )
    },
  }
}

export const nearai = (settings: Provider.Settings<NearAIOptions> = {}) => {
  const { e2ee = false, ohttp = false, e2eeVersion, ...connection } = settings

  return Provider.make({
    id: "nearai",
    name: "NEAR AI Cloud",
    baseURL: DEFAULT_BASE_URL,
    auth: Provider.apiKey("NEARAI_API_KEY"),
    apis: {
      language: [
        {
          ...OpenAIChat.api,
          transport: verifiedTransport({
            baseURL: connection.baseURL ?? DEFAULT_BASE_URL,
            headers: connection.headers,
            e2ee,
            ohttp,
            e2eeVersion,
          }),
        },
      ],
    },
  })(connection)
}

export type Settings = Provider.SettingsOf<typeof nearai>
export const model = Provider.entrypoint(nearai)

// The provider-package generator uses this declaration instead of probing a network-bound transport.
export const authKind = "api-key" as const
