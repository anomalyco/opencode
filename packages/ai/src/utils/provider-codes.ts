import { Option, Schema } from "effect"
import { Json } from "./json.js"
import { isRecord } from "./record.js"

const decodeJson = Schema.decodeUnknownOption(Json)

// Google/Vertex streaming endpoints (e.g. `:streamRawPredict`) wrap `{ error }` in a one-element array.
const decodeWrappedError = Schema.decodeUnknownOption(
  Schema.Tuple([Schema.Struct({ error: Schema.Record(Schema.String, Schema.Unknown) })]),
)

/** Error codes a provider error body carries, in their original case. */
export function providerCodes(value: unknown) {
  const decoded = typeof value === "string" ? Option.getOrUndefined(decodeJson(value)) : value
  const root: Record<string, unknown> | undefined = isRecord(decoded)
    ? decoded
    : Option.getOrUndefined(decodeWrappedError(decoded))?.[0]
  if (!root) return []
  const error = isRecord(root.error) ? root.error : undefined
  const inner = error && isRecord(error.innererror) ? error.innererror : undefined
  const metadata = error && isRecord(error.metadata) ? error.metadata : undefined
  const response = isRecord(root.response) ? root.response : undefined
  const responseError = response && isRecord(response.error) ? response.error : undefined
  const exception = isRecord(root.exception) ? root.exception : undefined
  return [
    root.code,
    ...awsErrorType(root.__type),
    ...awsErrorType(root.code),
    root.error_type,
    error?.code,
    error?.type,
    error?.status,
    error?.error_type,
    // Google `google.rpc.ErrorInfo` details carry the specific reason; Anthropic carries `details.error_code`.
    ...(Array.isArray(error?.details)
      ? error.details.map((detail) => (isRecord(detail) ? detail.reason : undefined))
      : isRecord(error?.details)
        ? [error.details.error_code]
        : []),
    inner?.code,
    metadata?.error_type,
    responseError?.code,
    response?.error_type,
    exception?.type,
  ].filter((value): value is string => typeof value === "string")
}

// AWS restJson1 reports the modeled error in `X-Amzn-Errortype`, `__type` or `code`, possibly
// namespaced (`ns#Name`) or suffixed (`Name:uri`). Keep the shape name only.
// https://smithy.io/2.0/aws/protocols/aws-restjson1-protocol.html#operation-error-serialization
export function awsErrorType(value: unknown) {
  return typeof value === "string" ? [value.replace(/:.*/s, "").replace(/^[^#]*#/, "")] : []
}

/** The primary code a failed response or error event reports: its body's first code, else AWS's `x-amzn-errortype`. */
export const reportedCode = (
  body: string | undefined,
  http: { readonly headers: Record<string, string> } | undefined,
) => [...(body === undefined ? [] : providerCodes(body)), ...awsErrorType(http?.headers["x-amzn-errortype"])][0]
