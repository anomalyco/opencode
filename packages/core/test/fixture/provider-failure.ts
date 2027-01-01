import { AI, ai } from "@opencode/ai/effect"
import { openaiCompatible } from "@opencode/ai/providers/openai-compatible"
import { Effect, Layer } from "effect"
import { HttpClient, HttpClientResponse } from "effect/http"

/** The error a Chat Completions request to `baseURL` fails with when the host answers with this response. */
export const httpFailure = (input: {
  readonly baseURL: string
  readonly status: number
  readonly headers?: Record<string, string>
  readonly body: string
}) =>
  ai
    .generate(
      ai.request({ model: openaiCompatible({ baseURL: input.baseURL, apiKey: "test" }).model("test"), prompt: "Hi" }),
      { retry: false },
    )
    .pipe(
      Effect.flip,
      Effect.provide(
        AI.layer.pipe(
          Layer.provide(
            Layer.succeed(
              HttpClient.HttpClient,
              HttpClient.make((request) =>
                Effect.succeed(
                  HttpClientResponse.fromWeb(
                    request,
                    new Response(input.body, { status: input.status, headers: input.headers }),
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    )
