import { describe, expect, test } from "bun:test"
import { AIError, HttpContext, isContextOverflow, isRetryable, ProviderID, withContext } from "../src/schema/index.js"
import { classifyProviderFailure, isContextOverflowMessage, providerErrorMessage } from "../src/provider-error.js"

describe("provider error classification", () => {
  test("classifies provider token limit messages as context overflow", () => {
    const messages = [
      "tokens in request more than max tokens allowed",
      "Requested token count exceeds the model's maximum context length of 131072 tokens.",
      "Requested input length 600010 exceeds maximum input length 131071",
      "Input length (265330) exceeds model's maximum context length (262144).",
      "Input length 131393 exceeds the maximum allowed input length of 131040 tokens.",
      "The input (516368 tokens) is longer than the model's context length (262144 tokens).",
      "The input is longer than the model's context length trace_id: 39d8c3a5c6c91dbc8dd9055f0b37e084",
      "Prompt has 5,958,968 tokens, but the configured context size is 256,000 tokens",
      "Range of input length should be [1, 129024]",
      "Too many tokens",
      "Input validation error: `inputs` tokens + `max_new_tokens` must be <= 131073. Given: 600035 `inputs` tokens and 16 `max_new_tokens`",
      "Token limit exceeded",
      "Prompt exceeds max length",
      "The input is too long for the selected model.",
      "This text request is too large for the model's configured input limit.",
      "[400003] Input tokens exceed the model context limit.",
      "The number of input tokens exceeds the model's context limit.",
      // LiteLLM's own check, before it calls the model.
      "litellm.ContextWindowExceededError: litellm.BadRequestError: litellm._pre_call_checks: Context Window exceeded for given call. No models have context window large enough for this call.",
    ]

    expect(messages.every(isContextOverflowMessage)).toBe(true)
  })

  test("classifies Tencent's 400003 passed through OpenCode Go as context overflow", () => {
    const go = {
      error: {
        type: "server_error",
        message: "Upstream request failed: [400003] Input tokens exceed the model context limit.",
      },
    }

    expect(
      classifyProviderFailure({ message: go.error.message, status: 400, rawBody: JSON.stringify(go) }),
    ).toMatchObject({ _tag: "ContextOverflow" })
  })

  test("classifies Anthropic request_too_large as payload-too-large", () => {
    expect(
      classifyProviderFailure({
        message: '{"error":{"type":"request_too_large","message":"Request exceeds the maximum size"}}',
        status: 400,
      }),
    ).toMatchObject({ _tag: "PayloadTooLarge" })
    expect(isContextOverflowMessage("413 status code (no body)")).toBe(true)
  })

  test("classifies generic request size failures separately from context overflow", () => {
    const failures = [
      classifyProviderFailure({ message: "request too large", status: 413 }),
      classifyProviderFailure({ message: "upstream request entity too large", status: 502 }),
    ]

    expect(failures).toEqual(failures.map(() => expect.objectContaining({ _tag: "PayloadTooLarge" })))
  })

  test("classifies HTTP 400 request byte limits and oversized 413 TPM requests as payload-too-large", () => {
    const byteFailures = [
      classifyProviderFailure({
        message: "Upstream request failed: [invalid_request_error] decoded body exceeds 50331648 bytes",
        status: 400,
      }),
      classifyProviderFailure({
        message: "The message size (30037042 bytes) exceeds 30.000MB limit.",
        status: 400,
      }),
      classifyProviderFailure({
        message: "request body too large, must be less than 20MB",
        status: 400,
      }),
      classifyProviderFailure({
        message: "Request size exceeds the limit of 20MB",
        status: 400,
      }),
      classifyProviderFailure({
        message: "Request bodies must be at most 64 MiB. Please reduce the length of the messages or attachments.",
        rawBody: JSON.stringify({
          error: {
            type: "invalid_request_error",
            code: "context_length_exceeded",
            message: "Request bodies must be at most 64 MiB. Please reduce the length of the messages or attachments.",
          },
        }),
        status: 413,
      }),
      classifyProviderFailure({ message: "Request exceeds the maximum size", status: 400 }),
    ]
    expect(byteFailures).toEqual(byteFailures.map(() => expect.objectContaining({ _tag: "PayloadTooLarge" })))

    // Single-request Groq 413 TPM ("Requested > Limit") cannot succeed by waiting; keep as payload-too-large so compaction recovers.
    expect(
      classifyProviderFailure({
        message:
          "Request too large for model `qwen/qwen3.8-27b` on input tokens per minute (ITPM): Limit 7000, Requested 7362, please reduce your message size and try again.",
        status: 413,
      }),
    ).toMatchObject({ _tag: "PayloadTooLarge" })
  })

  test("classifies Copilot's 408 user_request_timeout as payload-too-large but keeps plain 408s retryable", () => {
    const message = "Timed out reading request body. Try again, or use a smaller request size."
    const rawBody = JSON.stringify({ error: { message, code: "user_request_timeout" } })
    const failures = [
      classifyProviderFailure({ message, rawBody, status: 408 }),
      classifyProviderFailure({
        message: "Request Timeout",
        rawBody: JSON.stringify({ error: { message: "Request Timeout", code: "user_request_timeout" } }),
        status: 408,
      }),
      classifyProviderFailure({ message, status: 408 }),
    ]
    expect(failures).toEqual(failures.map(() => expect.objectContaining({ _tag: "PayloadTooLarge" })))
    expect(classifyProviderFailure({ message: "Request Timeout", status: 408 })).toBeInstanceOf(AIError.Provider)
  })

  test("classifies media count limit rejections without matching single-file or generation limits", () => {
    const mediaFailures = [
      "Invalid data for image - reason too many images in request (max 32)",
      "Too many images in request: 35 > 30",
      "Upstream request failed: [invalid_request_error] request contains 52 images, exceeding the maximum of 50 allowed per request",
      "Total number of images exceeds the maximum allowed of 20.",
      "At most 8 image(s) may be provided in one prompt.",
      "Upstream request failed: [invalid_parameter] Image count exceeds limit: 101 (max: 100)",
      "Exceeded maximum number of images (50) allowed in the request.",
      "Upstream request failed: [invalid_request_error] .messages[24]: Too many images: max 600 images per request, got 601",
      "The request failed because the number of the input image (54) exceeds the limit (50).",
      "Upstream request failed: [bad_request] This turn adds 111 images; this model takes at most 4 new images per turn.",
      "Upstream request failed: [invalid_request_error] Too many PDFs in request: 6 > 3",
      "Upstream request failed: [too_many_videos] A request may include one video, earlier messages included.",
      "Too much media: 0 document pages + 102 images > 100",
      "too many images and documents: 104 + 1 > 100",
      "too much media",
    ]
    for (const message of mediaFailures) {
      expect(classifyProviderFailure({ message, status: 400 })).toMatchObject({
        _tag: "MediaLimit",
      })
    }

    const nonMediaCount = [
      "PDF has 501 pages, which exceeds the 100-page limit.",
      "Image total pixels exceeds maximum allowed size (5242880px), actual: 5529600px",
      "The image you provided requires 47628 patches after processing, exceeding the limit of 30000.",
      "messages.12.content.1.image.source.base64: image exceeds 10 MB maximum",
      "Image exceeds the maximum image size of 5MB",
      "image exceeds the maximum allowed image dimensions of 8000x8000 pixels",
      "The number of image tokens (9000) exceeds the maximum allowed",
      "too many PDF pages: max 100",
      "You've reached your image generation limit.",
      "You have reached your daily limit of 10 images.",
      "Model supports at most 8192 output tokens",
    ]
    for (const message of nonMediaCount) {
      const reason = classifyProviderFailure({ message, status: 400 })
      expect(reason._tag).not.toBe("MediaLimit")
    }
  })

  test("does not classify rate limits as context overflow", () => {
    const messages = [
      "Throttling error: Too many tokens, please wait before trying again.",
      "Rate limit exceeded, please retry after 30 seconds.",
      "Too many requests. Please slow down.",
    ]

    expect(messages.some(isContextOverflowMessage)).toBe(false)
  })

  test("classifies V1 plain-text rate limit fallbacks", () => {
    expect(
      [
        "Request rate increased too quickly",
        "Rate limit exceeded, please try again later",
        "Too many requests, please slow down",
      ].map((message) => classifyProviderFailure({ message })._tag),
    ).toEqual(["RateLimit", "RateLimit", "RateLimit"])
  })

  test("classifies V1 JSON rate limit fallbacks", () => {
    expect(
      [
        '{"type":"error","error":{"type":"too_many_requests"}}',
        '{"type":"error","error":{"code":"rate_limit_exceeded"}}',
        '{"code":"bad_request","error":{"code":"rate_limit_exceeded"}}',
        '{"type":"error","error":{"code":"unknown","type":"too_many_requests"}}',
      ].map((message) => classifyProviderFailure({ message })._tag),
    ).toEqual(["RateLimit", "RateLimit", "RateLimit", "RateLimit"])
  })

  test("classifies V1 overloaded provider codes", () => {
    expect(
      ['{"code":"resource_exhausted"}', '{"code":"service_unavailable"}', '{"code":"slow_down"}'].map(
        (message) => classifyProviderFailure({ message })._tag,
      ),
    ).toEqual(["Provider", "Provider", "Provider"])
  })

  test("classifies retryable server messages as provider internal", () => {
    const message =
      "The model is currently at capacity due to high demand. Please try again in a few minutes, or use a higher service tier for priority processing."

    expect(
      [
        message,
        "Try again",
        "Please retry your request shortly.",
        "You can retry the request.",
        "Try your request again.",
        "The service is temporarily at capacity.",
        "The model is overloaded.",
        "Service unavailable",
        "Internal server error",
        "The server is busy.",
        "Provider returned error",
        "Provider returned an error",
        "ResourceExhausted",
        "Upstream connection failed",
        "Exceeded request buffer limit while retrying upstream",
      ].map((message) => classifyProviderFailure({ message })._tag),
    ).toEqual(Array(15).fill("Provider"))
    expect(
      classifyProviderFailure({ message: "Provider request failed", rawBody: "Please try again later." })._tag,
    ).toBe("Provider")
  })

  test("prioritizes specific failures over retryable server text", () => {
    expect(
      [
        classifyProviderFailure({ message: "Invalid credentials, try again", status: 401 }),
        classifyProviderFailure({ message: "Quota exceeded, try again", status: 429 }),
        classifyProviderFailure({ message: "Rate limit exceeded, try again" }),
        classifyProviderFailure({ message: "Upstream request failed: validation failed", status: 400 }),
        classifyProviderFailure({ message: "Try again", status: 200 }),
      ].map((failure) => failure._tag),
    ).toEqual(["Authentication", "QuotaExceeded", "RateLimit", "InvalidRequest", "Provider"])
  })

  test("classifies Azure content filter rejections by their structured codes", () => {
    const message = "The response was filtered"
    const azure = {
      error: {
        message,
        type: null,
        param: "prompt",
        code: "content_filter",
        status: 400,
        innererror: { code: "ResponsibleAIPolicyViolation", content_filter_result: {} },
      },
    }
    const innerOnly = { error: { message, code: null, innererror: { code: "ResponsibleAIPolicyViolation" } } }

    expect(classifyProviderFailure({ message, status: 400, rawBody: JSON.stringify(azure) })._tag).toBe("ContentFilter")
    expect(classifyProviderFailure({ message, status: 400, rawBody: JSON.stringify(innerOnly) })._tag).toBe(
      "ContentFilter",
    )
  })

  test("classifies policy rejections that reuse generic request codes by the provider explanation", () => {
    const openai = {
      error: {
        message:
          "Invalid prompt: your prompt was flagged as potentially violating our usage policy. Please try again with a different prompt.",
        type: "invalid_request_error",
        param: null,
        code: "invalid_prompt",
      },
    }
    const anthropic = {
      type: "error",
      error: { type: "invalid_request_error", message: "Output blocked by content filtering policy" },
    }

    expect(
      [openai, anthropic].map(
        (body) =>
          classifyProviderFailure({ message: body.error.message, status: 400, rawBody: JSON.stringify(body) })._tag,
      ),
    ).toEqual(["ContentFilter", "ContentFilter"])
  })

  test("classifies OpenRouter typed policy errors across its API skins", () => {
    const chat = {
      id: "gen-abc123",
      object: "chat.completion.chunk",
      error: {
        code: 403,
        message: "Your input was flagged",
        metadata: { error_type: "content_policy_violation", reasons: ["violence"], flagged_input: "..." },
      },
      choices: [{ index: 0, delta: { content: "" }, finish_reason: "error" }],
    }
    const responses = {
      type: "response.failed",
      response: {
        id: "resp_abc123",
        status: "failed",
        error: { code: "image_content_policy_violation", message: "Your input was flagged" },
        error_type: "content_policy_violation",
      },
    }
    const messages = {
      type: "error",
      error: { type: "invalid_request_error", message: "Claude refused to respond", error_type: "refusal" },
    }

    expect(
      [
        classifyProviderFailure({ message: chat.error.message, status: 403, rawBody: JSON.stringify(chat) }),
        classifyProviderFailure({ message: responses.response.error.message, rawBody: JSON.stringify(responses) }),
        classifyProviderFailure({ message: messages.error.message, rawBody: JSON.stringify(messages) }),
      ].map((failure) => failure._tag),
    ).toEqual(["ContentFilter", "ContentFilter", "ContentFilter"])
  })

  test("classifies OpenAI cyber policy refusals before and during a stream", () => {
    const message =
      "This content was flagged for possible cybersecurity risk. If this seems wrong, try rephrasing your request."
    const http = { error: { message, type: "invalid_request_error", param: null, code: "cyber_policy" } }
    const frame = { type: "error", sequence_number: 1, code: "cyber_policy", message, param: null }

    expect(
      [
        classifyProviderFailure({ message, status: 400, rawBody: JSON.stringify(http) }),
        classifyProviderFailure({ message: `cyber_policy: ${message}`, rawBody: JSON.stringify(frame) }),
      ].map((failure) => failure._tag),
    ).toEqual(["ContentFilter", "ContentFilter"])
  })

  test("classifies Alibaba Model Studio data inspection failures and xAI Imagine and MiniMax video moderation", () => {
    const alibaba = {
      request_id: "1537ecc9-6873-93f7-9865-6fe4eb1d7851",
      code: "DataInspectionFailed",
      message: "Green net check failed for text (input): Input data may contain inappropriate content.",
    }
    // What xAI answers a poll of a video job its moderation rejected.
    const xai = {
      code: "imagine:content-moderated",
      error: "Generated video rejected by content moderation.",
      usage: { cost_in_usd_ticks: 400000000 },
    }
    // What MiniMax's V2 video API answers a refused prompt with: an HTTP 422 naming the code only in the message.
    const minimax = {
      type: "error",
      error: {
        type: "unprocessable_entity_error",
        message: "video description contains sensitive content (1026)",
        http_code: "422",
      },
    }

    expect(
      [
        classifyProviderFailure({ message: alibaba.message, status: 400, rawBody: JSON.stringify(alibaba) }),
        classifyProviderFailure({ message: xai.error, status: 400, rawBody: JSON.stringify(xai) }),
        classifyProviderFailure({ message: minimax.error.message, status: 422, rawBody: JSON.stringify(minimax) }),
      ].map((failure) => failure._tag),
    ).toEqual(["ContentFilter", "ContentFilter", "ContentFilter"])
  })

  test("classifies NewAPI word-filter rejections reported as HTTP 500", () => {
    const message = "Internal server error. Please try again later. (request id: 2026120116251656541766aDkhDqmh)"
    const newapi = {
      error: { message, type: "api_error", param: "", code: "sensitive_words_detected" },
      id: 33712,
      org_id: "",
      role: 1,
    }

    const failure = classifyProviderFailure({ message, status: 500, rawBody: JSON.stringify(newapi) })
    expect(failure._tag).toBe("ContentFilter")
    expect(new AIError({ reason: failure }).isRetryable).toBe(false)
  })

  test("classifies deterministic Jinja and chat-template errors as non-retryable invalid requests", () => {
    const multilineTrace = [
      "",
      "------------",
      "While executing CallExpression at line 106, column 28 in source:",
      "...== 'off' -%}↵        {{- raise_exception('Conflicting thinking settings: enable_...",
      "                                           ^",
      "Error: Jinja Exception: Conflicting thinking settings: enable_thinking=true with reasoning_effort=off.",
    ].join("\n")

    const deterministicCases = [
      {
        status: 500,
        body: {
          error: {
            code: 500,
            message:
              "Error: Jinja Exception: Unexpected reasoning effort high. Supported types are xhigh (default), medium, and low.",
            type: "server_error",
          },
        },
      },
      {
        status: 500,
        body: { error: { code: 500, message: multilineTrace, type: "server_error" } },
      },
      {
        status: 400,
        body: {
          error: {
            code: 400,
            message:
              'reasoning_effort "medium" is not supported by the chat template, supported levels: low, high, xhigh',
            type: "invalid_request_error",
          },
        },
      },
      {
        status: 500,
        body: {
          error: {
            message:
              'reasoning_effort "medium" is not supported by the chat template, supported levels: low, high, xhigh',
            type: "server_error",
          },
        },
      },
      {
        status: 500,
        body: {
          error: {
            message: "jinja2.exceptions.TemplateError: Conversation roles must alternate user/assistant/user/assistant",
            type: "server_error",
          },
        },
      },
      {
        status: 500,
        body: {
          error: {
            message: "Error rendering prompt with jinja template: unexpected token",
            type: "server_error",
          },
        },
      },
      {
        status: 500,
        body: {
          error: {
            message: "Failed to apply chat template: invalid message role",
            type: "server_error",
          },
        },
      },
      {
        status: 500,
        body: {
          error: {
            message: "This model's chat template does not support tool calls",
            type: "server_error",
          },
        },
      },
      {
        status: 500,
        body: {
          error: {
            message: "Unexpected reasoning effort high. Supported types are xhigh (default), medium, and low.",
            type: "server_error",
          },
        },
      },
      {
        status: 500,
        body: {
          error: {
            message: "Conflicting thinking settings: enable_thinking=true with reasoning_effort=off.",
            type: "server_error",
          },
        },
      },
      {
        status: undefined,
        body: {
          error: {
            message: "Error: Jinja Exception: System message must be at the beginning.",
            type: "server_error",
          },
        },
      },
      {
        status: 422,
        body: {
          error: {
            message: "Failed to parse chat template: unclosed block tag",
            type: "unprocessable_entity_error",
          },
        },
      },
      {
        // ASCII word boundary parity with Rust `(?i-u)`: non-ASCII letters adjacent to `Jinja` still match.
        status: 500,
        body: {
          error: {
            message: "模板Jinja Exception: invalid role",
            type: "server_error",
          },
        },
      },
    ]

    for (const item of deterministicCases) {
      const rawBody = JSON.stringify(item.body)
      const message = providerErrorMessage(rawBody) ?? item.body.error.message
      const error = new AIError({
        reason: classifyProviderFailure({
          message,
          status: item.status,
          rawBody,
          http:
            item.status === undefined
              ? undefined
              : new HttpContext({
                  url: "https://api.test/v1/chat/completions",
                  status: item.status,
                  headers: {},
                }),
        }),
      })
      expect(error.reason._tag).toBe("InvalidRequest")
      expect(error.isRetryable).toBe(false)
      expect(error.status).toBe(item.status)
    }

    const issue53202Body = JSON.stringify(deterministicCases[0].body)
    const issue53202 = new AIError({
      reason: classifyProviderFailure({
        message: providerErrorMessage(issue53202Body) ?? "",
        status: 500,
        rawBody: issue53202Body,
        http: new HttpContext({ url: "https://api.test/v1/chat/completions", status: 500, headers: {} }),
      }),
    })
    expect(issue53202.code).toBe("server_error")

    // More-specific statuses still take precedence over chat-template text.
    expect(
      classifyProviderFailure({
        message: "Error: Jinja Exception: throttled",
        status: 429,
      })._tag,
    ).toBe("RateLimit")
    expect(
      classifyProviderFailure({
        message: "Error: Jinja Exception: unauthorized",
        status: 401,
      })._tag,
    ).toBe("Authentication")
  })

  test("keeps generic HTTP 5xx server failures retryable", () => {
    const transientCases = [
      { status: 500, message: "Internal server error", type: "server_error" },
      { status: 500, message: "CUDA out of memory", type: "server_error" },
      { status: 503, message: "Loading model", type: "unavailable_error" },
      { status: 500, message: "Template service temporarily unavailable", type: "server_error" },
      { status: 500, message: "Jinja service unavailable", type: "server_error" },
      { status: 500, message: "myJinja Exception: internal failure", type: "server_error" },
      { status: 502, message: "Bad Gateway", type: "server_error" },
      // Gateway / unavailable 5xx statuses never classify as InvalidRequest even if template text appears.
      { status: 502, message: "Error: Jinja Exception: upstream bad gateway", type: "server_error" },
      { status: 503, message: "Error: Jinja Exception: service unavailable", type: "unavailable_error" },
      { status: 504, message: "Failed to render chat template: gateway timeout", type: "server_error" },
    ]

    for (const item of transientCases) {
      const rawBody = JSON.stringify({ error: { code: item.status, message: item.message, type: item.type } })
      const error = new AIError({
        reason: classifyProviderFailure({
          message: item.message,
          status: item.status,
          rawBody,
          http: new HttpContext({
            url: "https://api.test/v1/chat/completions",
            status: item.status,
            headers: {},
          }),
        }),
      })
      expect(error.reason).toMatchObject({ _tag: "Provider", problem: "internal" })
      expect(error.isRetryable).toBe(true)
    }

    // Echoed prompt or extra rawBody fields must not turn a generic 500 into InvalidRequest.
    const echoedBody = JSON.stringify({
      error: { code: 500, message: "Internal server error", type: "server_error" },
      request: { prompt: "Why did llama.cpp print Error: Jinja Exception: Unexpected reasoning effort high?" },
    })
    const echoedError = new AIError({
      reason: classifyProviderFailure({
        message: providerErrorMessage(echoedBody) ?? "Internal server error",
        status: 500,
        rawBody: echoedBody,
        http: new HttpContext({ url: "https://api.test/v1/chat/completions", status: 500, headers: {} }),
      }),
    })
    expect(echoedError.reason).toMatchObject({ _tag: "Provider", problem: "internal" })
    expect(echoedError.isRetryable).toBe(true)
  })

  test("classifies OpenAI image moderation blocks directly and through the Vercel AI Gateway", () => {
    const message =
      "Your request was rejected by the safety system. If you believe this is an error, contact us at help.openai.com and include the request ID req_123."
    const openai = {
      error: {
        message,
        type: "image_generation_user_error",
        param: null,
        code: "moderation_blocked",
        moderation_details: { moderation_stage: "input", categories: ["other"] },
      },
    }
    // The gateway keeps OpenAI's message but replaces its type and drops the code.
    const vercel = {
      error: {
        message,
        type: "AI_APICallError",
        param: { error: message, statusCode: 400, name: "AI_APICallError", message, isRetryable: false },
      },
    }

    expect(
      [openai, vercel].map(
        (body) =>
          classifyProviderFailure({ message: body.error.message, status: 400, rawBody: JSON.stringify(body) })._tag,
      ),
    ).toEqual(["ContentFilter", "ContentFilter"])
  })

  test("recovers policy codes that OpenCode Zen preserves only in its message label", () => {
    // Zen drops upstream codes outside its allow-list and replaces the type, but
    // `Protocol.errorMessage` keeps the original code as a `[code]` prefix.
    const zen = {
      error: {
        type: "server_error",
        message: "Upstream request failed: [content_filter] The response was filtered",
      },
    }

    expect(
      classifyProviderFailure({ message: zen.error.message, status: 400, rawBody: JSON.stringify(zen) })._tag,
    ).toBe("ContentFilter")
  })

  test("classifies Gemini terms-of-use refusals as policy rejections, not authentication failures", () => {
    const message = "Request rejected in accordance with our terms of use and policies."
    const gemini = { error: { code: 403, message, status: "PERMISSION_DENIED" } }
    const zen = { error: { type: "server_error", message: `Upstream request failed: [403] ${message}` } }

    expect(
      [gemini, zen].map(
        (body) =>
          classifyProviderFailure({ message: body.error.message, status: 403, rawBody: JSON.stringify(body) })._tag,
      ),
    ).toEqual(["ContentFilter", "ContentFilter"])
  })

  test("keeps invalid_prompt schema validation failures as invalid requests", () => {
    // Bedrock Mantle reports request validation failures under `invalid_prompt`
    // with a pydantic dump that lists every input union member's fields.
    const message = [
      "SubmitRequestFailure: code=-32602, msg=219 validation errors for ResponsesRequest",
      "input.list[union[EasyInputMessageParam,ResponseComputerToolCallParam]].2.ResponseComputerToolCallParam.pending_safety_checks",
      "  Field required [type=missing, input_value={'content': [...], 'role': 'assistant', 'type': 'message'}, input_type=dict]",
    ].join("\n")
    const failure = classifyProviderFailure({
      message,
      status: 200,
      rawBody: JSON.stringify({ response: { status: "failed", error: { code: "invalid_prompt", message } } }),
    })

    expect(failure._tag).toBe("InvalidRequest")
  })

  test("does not infer content policy from policy phrases outside the provider explanation", () => {
    const failure = classifyProviderFailure({
      message: "Provider request failed with HTTP 400",
      status: 400,
      rawBody: JSON.stringify({ error: { message: "Unknown parameter: content_policy_id" } }),
    })

    expect(failure._tag).toBe("InvalidRequest")
  })

  test("classifies transient client statuses as provider internal", () => {
    expect([408, 409].map((status) => classifyProviderFailure({ message: `HTTP ${status}`, status })._tag)).toEqual([
      "Provider",
      "Provider",
    ])
  })

  test("classifies any remaining 4xx status as an invalid request", () => {
    expect(
      [400, 404, 418, 422, 451].map((status) => classifyProviderFailure({ message: `HTTP ${status}`, status })._tag),
    ).toEqual(Array(5).fill("InvalidRequest"))
  })

  test("classifies 402 as exhausted quota", () => {
    expect(classifyProviderFailure({ message: "Payment Required", status: 402 })._tag).toBe("QuotaExceeded")
  })

  test("classifies OpenCode Zen account limits as quota rather than throttling", () => {
    const typed = (type: string, message: string) => ({ type: "error", error: { type, message } })
    const substituted = (message: string) => ({
      error: { type: "server_error", message: `Upstream request failed: ${message}` },
    })
    const cases: ReadonlyArray<[number, { error: { message: string } }]> = [
      [429, typed("GoUsageLimitError", "Go usage limit exceeded")],
      [429, typed("BudgetLimitError", "A budget policy for this model has been reached.")],
      // Google clients get Google's envelope, naming the refusal in its ErrorInfo.
      [
        429,
        {
          error: {
            code: 429,
            status: "RESOURCE_EXHAUSTED",
            message: "A budget policy for this model has been reached.",
            details: [
              {
                "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                reason: "BudgetLimitError",
                domain: "opencode.ai",
                metadata: { coverage: "models", resetsAt: "2026-11-01T00:00:00.000Z" },
              },
            ],
          },
        },
      ],
      [429, typed("FreeUsageLimitError", "Rate limit exceeded. Please try again later.")],
      [402, typed("CreditLimitExceeded", "Credit limit exceeded.")],
      [402, substituted("Insufficient account funds")],
      [402, substituted("Account invoice is overdue")],
      [429, substituted("Account budget exceeded")],
    ]
    expect(
      cases.map(
        ([status, body]) =>
          classifyProviderFailure({ message: body.error.message, status, rawBody: JSON.stringify(body) })._tag,
      ),
    ).toEqual(Array(8).fill("QuotaExceeded"))
  })

  test("classifies Z.ai plan and balance limits as quota rather than throttling", () => {
    const zai = (code: string, message: string) => ({ error: { code, message } })
    const cases = [
      zai("1113", "Insufficient balance or no resource package. Please recharge."),
      zai("1308", "Usage limit reached for 5 hours. Your limit will reset at 2026-10-01 00:00:00"),
      zai(
        "1309",
        "Your GLM Coding Plan package has expired and is temporarily unavailable. You can resume using it after renewing the subscription on the official website.",
      ),
      zai("1310", "Weekly/Monthly Limit Exhausted. Your limit will reset at 2026-10-01 00:00:00"),
      zai("1311", "Your current subscription plan does not yet include access to glm-5"),
      zai("1314", "Your enterprise package has expired. Please contact your enterprise administrator."),
      // Z.ai's Anthropic-compatible endpoint wraps the code and request ID into the message.
      {
        type: "error",
        error: {
          type: "rate_limit_error",
          code: "1309",
          message:
            "[1309][Your GLM Coding Plan package has expired and is temporarily unavailable. You can resume using it after renewing the subscription on the official website.][20260929132151e73af01340d54b58]",
        },
      },
    ]
    expect(
      cases.map(
        (body) =>
          classifyProviderFailure({ message: body.error.message, status: 429, rawBody: JSON.stringify(body) })._tag,
      ),
    ).toEqual(Array(cases.length).fill("QuotaExceeded"))
  })

  test("classifies Z.ai prompt length rejections as context overflow", () => {
    const cases = [
      { error: { code: "1261", message: "Prompt 超长" } },
      { error: { code: "1261", message: "Prompt too long" } },
      {
        type: "error",
        error: { type: "invalid_request_error", code: "1261", message: "[1261][Prompt too long][2026092913]" },
      },
    ]
    expect(
      cases.map((body) => {
        const reason = classifyProviderFailure({
          message: body.error.message,
          status: 400,
          rawBody: JSON.stringify(body),
        })
        return reason._tag
      }),
    ).toEqual(["ContextOverflow", "ContextOverflow", "ContextOverflow"])
  })

  test("classifies Z.ai sensitive content rejections as content policy", () => {
    const message =
      "System detected potentially unsafe or sensitive content in input or generation. Please avoid using prompts that may generate sensitive content. Thank you for your cooperation."
    expect(
      classifyProviderFailure({
        message,
        status: 400,
        rawBody: JSON.stringify({ error: { code: "1301", message } }),
      })._tag,
    ).toBe("ContentFilter")
  })

  test("keeps Z.ai throttling and overload retryable", () => {
    expect(
      [
        { error: { code: "1302", message: "Rate limit reached for requests" } },
        { error: { code: "1305", message: "The service may be temporarily overloaded, please try again later" } },
      ].map(
        (body) =>
          classifyProviderFailure({ message: body.error.message, status: 429, rawBody: JSON.stringify(body) })._tag,
      ),
    ).toEqual(["RateLimit", "RateLimit"])
  })

  test("classifies Bedrock throttling as a retryable rate limit, not context overflow", () => {
    // Bedrock throttles with 429 ThrottlingException and a "Too many tokens" message; the token
    // phrasing used to classify it as overflow and compact the session instead of retrying.
    const bodies = [
      '{"message":"Too many tokens, please wait before trying again."}',
      '{"message":"Too many tokens per day, please wait before trying again."}',
    ]
    for (const body of bodies) {
      const error = new AIError({
        reason: classifyProviderFailure({
          message: providerErrorMessage(body),
          status: 429,
          rawBody: body,
        }),
      })
      expect(error.reason._tag).toBe("RateLimit")
      expect(error.reason._tag === "ContextOverflow").toBe(false)
      expect(error.isRetryable).toBe(true)
    }
    expect(isContextOverflowMessage("Too many tokens, please wait before trying again.")).toBe(false)
    expect(isContextOverflowMessage("Too many tokens per day, please wait before trying again.")).toBe(false)
    // Plain overflow phrasing without the throttle cue still compacts.
    expect(isContextOverflowMessage("Too many tokens")).toBe(true)
  })

  test("classifies 429 throttles as retryable rate limits, not context overflow", () => {
    const bodies = [
      // Cerebras, captured live
      '{"message":"Tokens per minute limit exceeded - too many tokens processed.","type":"too_many_tokens_error","param":"quota","code":"token_quota_exceeded"}',
      '{"message":"Token limit reached: too many tokens per minute for this model."}',
      '{"error":{"message":"User 10s request rate limit exhausted (3 of 3).","type":"rate_limit_exceeded","code":null}}',
    ]
    for (const body of bodies) {
      const error = new AIError({
        reason: classifyProviderFailure({
          message: providerErrorMessage(body),
          status: 429,
          rawBody: body,
          retryAfterMs: 4000,
        }),
      })
      expect(error.reason).toMatchObject({ _tag: "RateLimit", retryAfterMs: 4000 })
      expect(error.isRetryable).toBe(true)
    }
  })

  test("does not infer context overflow from known throttling exceptions", () => {
    const cases = [
      { status: 429, data: { code: "ThrottlingException" } },
      { status: 429, rawBody: '{"__type":"com.amazonaws.bedrock#ThrottlingException"}' },
      { rawBody: '{"exception":{"type":"throttlingException"}}' },
      {
        status: 429,
        http: new HttpContext({
          url: "https://bedrock.test/model/example/converse-stream",
          status: 429,
          headers: { "x-amzn-errortype": "ThrottlingException:http://internal.amazon.com/coral/" },
        }),
      },
    ]
    for (const input of cases) {
      for (const message of ["Token limit exceeded", "Too many tokens, please try again later"]) {
        const error = new AIError({ reason: classifyProviderFailure({ ...input, message }) })
        expect(error.reason._tag).toBe("RateLimit")
        expect(error.reason._tag === "ContextOverflow").toBe(false)
        expect(error.isRetryable).toBe(true)
      }
    }
    expect(
      classifyProviderFailure({
        message: "prompt is too long",
        status: 400,
        data: { code: "ValidationException" },
      }),
    ).toMatchObject({ _tag: "ContextOverflow" })
  })

  test("does not let substituted server codes make a 4xx retryable", () => {
    const openai = { error: { type: "server_error", message: "Upstream request failed: Model is unavailable." } }
    const anthropic = {
      type: "error",
      error: { type: "api_error", message: "Upstream request failed: Model is unavailable." },
    }
    expect(
      [openai, anthropic].map(
        (body) =>
          classifyProviderFailure({ message: body.error.message, status: 400, rawBody: JSON.stringify(body) })._tag,
      ),
    ).toEqual(["InvalidRequest", "InvalidRequest"])
    // Without a contradicting status the same codes still mark provider trouble.
    expect(classifyProviderFailure({ message: openai.error.message, rawBody: JSON.stringify(openai) })._tag).toBe(
      "Provider",
    )
    expect(
      classifyProviderFailure({ message: openai.error.message, status: 200, rawBody: JSON.stringify(openai) })._tag,
    ).toBe("Provider")
  })

  test("classifies nested provider codes when a top-level code is also present", () => {
    expect(
      [
        '{"code":"bad_request","error":{"code":"usage_not_included"}}',
        '{"code":"bad_request","error":{"code":"server_error"}}',
        '{"code":"bad_request","error":{"type":"invalid_request_error"}}',
      ].map((message) => classifyProviderFailure({ message })._tag),
    ).toEqual(["QuotaExceeded", "Provider", "InvalidRequest"])
  })

  test("leaves unrecognized failures unclassified for the retry default", () => {
    expect(classifyProviderFailure({ message: '{"error":{"message":"no_kv_space"}}' })._tag).toBe("Provider")
    expect(classifyProviderFailure({ message: '{"type":"error","error":{"code":123}}' })._tag).toBe("Provider")
    expect(classifyProviderFailure({ message: "not-json" })._tag).toBe("Provider")
    expect(classifyProviderFailure({ message: "network error" })._tag).toBe("Provider")
  })
})

describe("provider error rawBody classification", () => {
  test("classifies provider envelopes without separate code inputs", () => {
    const cases = [
      ['{"type":"error","error":{"type":"overloaded_error","message":"Try again"}}', "Provider"],
      ['{"error":{"code":"insufficient_quota","message":"Request failed"}}', "QuotaExceeded"],
      [
        '{"type":"response.failed","response":{"error":{"code":"authentication_error","message":"Denied"}}}',
        "Authentication",
      ],
      ['{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"Try again"}}', "Provider"],
      ['{"exception":{"type":"throttlingException","details":{"message":"Try again"}}}', "RateLimit"],
    ] as const
    for (const [rawBody, expected] of cases) {
      const reason = classifyProviderFailure({ message: "Request failed", rawBody })
      expect(reason._tag).toBe(expected)
      expect(reason.body).toBe(rawBody)
    }
  })

  test("classifies separately supplied SDK data without replacing the response body", () => {
    const data = { error: { code: "authentication_error" } }
    for (const value of [data, JSON.stringify(data)]) {
      const reason = classifyProviderFailure({
        message: "Request failed",
        status: 400,
        rawBody: '{"message":"Request failed"}',
        data: value,
      })
      expect(reason._tag).toBe("Authentication")
      expect(reason.body).toBe('{"message":"Request failed"}')
    }
  })

  test("classifies Workers AI context window rejections as context overflow despite HTTP 413", () => {
    const message =
      "AiError: Ai: The estimated number of input and maximum output tokens (900047) exceeded this model context window limit (32000). (17851589-f2e6-405d-b67c-5550e52ee1c1)"
    const reason = classifyProviderFailure({
      message,
      status: 413,
      rawBody: JSON.stringify({ errors: [{ message, code: 5021 }], success: false, result: {}, messages: [] }),
    })
    expect(reason._tag).toBe("ContextOverflow")
  })

  test("classifies Amazon Nova input token rejections as context overflow", () => {
    const message =
      "The model returned the following errors: Input Tokens Exceeded: Number of input tokens exceeds maximum length. Please update the input to try again."
    const reason = classifyProviderFailure({
      message,
      rawBody: JSON.stringify({
        headers: {
          ":exception-type": { type: "string", value: "validationException" },
          ":content-type": { type: "string", value: "application/json" },
          ":message-type": { type: "string", value: "exception" },
        },
        body: JSON.stringify({ message }),
      }),
    })
    expect(reason._tag).toBe("ContextOverflow")
  })

  test("separates Cohere prompt overflow from output limit rejections", () => {
    const classify = (message: string) => {
      const reason = classifyProviderFailure({
        message,
        status: 400,
        rawBody: JSON.stringify({ error_type: "TOO_MANY_TOKENS", message }),
      })
      return reason._tag
    }
    expect(
      classify(
        "too many tokens: size limit exceeded by 168512 tokens. Try using shorter or fewer inputs. The limit for this model is 132000 tokens.",
      ),
    ).toBe("ContextOverflow")
    expect(
      classify(
        "too many tokens: max tokens must be less than or equal to 4096, the maximum output length for this model - received 1000000.",
      ),
    ).toBe("InvalidRequest")
  })

  test("classifies invalid API keys reported as HTTP 400 as authentication failures", () => {
    const rawBody = JSON.stringify({
      error: {
        code: 400,
        message: "API key not valid. Please pass a valid API key.",
        status: "INVALID_ARGUMENT",
        details: [
          {
            "@type": "type.googleapis.com/google.rpc.ErrorInfo",
            reason: "API_KEY_INVALID",
            domain: "googleapis.com",
          },
          {
            "@type": "type.googleapis.com/google.rpc.LocalizedMessage",
            locale: "en-US",
            message: "API key not valid. Please pass a valid API key.",
          },
        ],
      },
    })
    expect(
      classifyProviderFailure({ message: "API key not valid. Please pass a valid API key.", status: 400, rawBody })
        ._tag,
    ).toBe("Authentication")
    // xAI
    expect(
      classifyProviderFailure({
        message: "Incorrect API key provided. You can obtain an API key from https://console.x.ai.",
        status: 400,
        rawBody: '{"code":"invalid-argument","error":"Incorrect API key provided."}',
      })._tag,
    ).toBe("Authentication")
  })

  test("classifies overflow signals buried in the raw payload when the summary is vague", () => {
    const reason = classifyProviderFailure({
      message: "Request failed",
      rawBody: '{"error":{"message":"This model\'s maximum context length is 40960 tokens"}}',
    })
    expect(reason._tag).toBe("ContextOverflow")
  })

  test("extracts nested codes from the raw payload", () => {
    expect(
      classifyProviderFailure({ message: "Request failed", rawBody: '{"error":{"code":"insufficient_quota"}}' })._tag,
    ).toBe("QuotaExceeded")
    // Z.ai Responses stream rejections
    expect(
      classifyProviderFailure({
        message: "Unknown Model, please check the model code.",
        rawBody: '{"type":"response.failed","response":{"error":{"code":"model_not_found"}}}',
      })._tag,
    ).toBe("InvalidRequest")
    expect(
      classifyProviderFailure({
        message: "Your GLM Coding Plan package has expired and is temporarily unavailable.",
        rawBody: '{"type":"response.failed","response":{"error":{"code":"permission_denied"}}}',
      })._tag,
    ).toBe("Authentication")
  })
})

describe("provider error messages", () => {
  test("reads messages from common error body layouts", () => {
    expect(
      [
        '{"error":{"message":"Invalid API Key","type":"invalid_request_error"}}',
        '{"code":"invalid-argument","error":"Incorrect API key provided."}',
        '{"message":"1 validation error detected"}',
        '{"Message":"Invalid API Key format: Must start with pre-defined prefix"}',
        '{"type":"about:blank","title":"Gone","status":410,"detail":"The model has reached its end of life"}',
        '{"result":null,"success":false,"errors":[{"code":10000,"message":"Authentication error"}]}',
      ].map(providerErrorMessage),
    ).toEqual([
      "Invalid API Key",
      "Incorrect API key provided.",
      "1 validation error detected",
      "Invalid API Key format: Must start with pre-defined prefix",
      "The model has reached its end of life",
      "Authentication error",
    ])
  })

  test("prefers the nested error message over a top-level message", () => {
    expect(providerErrorMessage('{"message":"Bad Request","error":{"message":"model not found"}}')).toBe(
      "model not found",
    )
  })

  test("unwraps array-wrapped Google/Vertex error envelopes for message and code", () => {
    const quotaMessage = "Quota exceeded for aiplatform.googleapis.com/global_online_prediction_requests_per_base_model"
    const quotaBody = JSON.stringify([
      {
        error: {
          code: 429,
          message: quotaMessage,
          status: "RESOURCE_EXHAUSTED",
        },
      },
    ])

    const extracted = providerErrorMessage(quotaBody)
    expect(extracted).toBe(quotaMessage)

    const quotaError = new AIError({
      reason: classifyProviderFailure({
        message: extracted ?? "",
        status: 429,
        rawBody: quotaBody,
      }),
    })
    expect(quotaError.reason._tag).toBe("QuotaExceeded")
    expect(quotaError.message).toBe(quotaMessage)
    expect(quotaError.code).toBe("RESOURCE_EXHAUSTED")

    const authBody = JSON.stringify([
      {
        error: {
          code: 400,
          message: "API key not valid.",
          status: "INVALID_ARGUMENT",
          details: [{ "@type": "type.googleapis.com/google.rpc.ErrorInfo", reason: "API_KEY_INVALID" }],
        },
      },
    ])
    const authError = new AIError({
      reason: classifyProviderFailure({
        message: providerErrorMessage(authBody) ?? "",
        status: 400,
        rawBody: authBody,
      }),
    })
    expect(authError.reason._tag).toBe("Authentication")
    expect(authError.message).toBe("API key not valid.")
    expect(authError.code).toBe("INVALID_ARGUMENT")
  })

  test("ignores blank, non-string, non-JSON, and non-singleton-error array messages", () => {
    const nonSingletonArrays = [
      "[]",
      '[{"message":"outer"}]',
      '[{"error":"plain"}]',
      '[{"error":{"message":"a"}},{"error":{"message":"b"}}]',
    ]
    expect(
      [
        '{"error":{"message":"  "}}',
        '{"message":{"detail":[{"msg":"too high"}]}}',
        '{"errors":[]}',
        "invalid parameter",
        ...nonSingletonArrays,
      ].map(providerErrorMessage),
    ).toEqual(Array(8).fill(undefined))
    for (const rawBody of nonSingletonArrays) {
      expect(new AIError({ reason: classifyProviderFailure({ message: "failed", rawBody }) }).code).toBeUndefined()
    }
  })
})

describe("AIError reason", () => {
  const rateLimit = new AIError({
    reason: new AIError.RateLimit({
      message: "Rate limit reached",
      http: new HttpContext({ url: "https://api.test/v1", status: 429, headers: { "retry-after": "2" } }),
      retryAfterMs: 2000,
    }),
  })
  const invalidBody = '{"error":{"message":"model not found","type":"invalid_request_error","code":"model_not_found"}}'
  const invalidRequest = new AIError({
    reason: classifyProviderFailure({
      message: providerErrorMessage(invalidBody),
      status: 404,
      rawBody: invalidBody,
      http: new HttpContext({ url: "https://api.test/v1", status: 404, headers: {} }),
    }),
  })
  const transport = new AIError({
    reason: new AIError.Network({ message: "socket hang up", transport: "http", operation: "request" }),
  })

  const message = "failed"
  const transportTimeout = (scope?: "headers" | "chunk" | "total") =>
    new AIError.Timeout({ message, operation: "read", scope })
  // One of each reason, and of each value of the fields its retryability reads.
  const cases = [
    [new AIError.ContextOverflow({ message }), false],
    [new AIError.PayloadTooLarge({ message }), false],
    [new AIError.MediaLimit({ message }), false],
    [new AIError.InvalidReasoning({ message }), false],
    [new AIError.InvalidRequest({ message }), false],
    [new AIError.Unsupported({ message, operation: "compact" }), false],
    [new AIError.ProviderConfiguration({ message, provider: ProviderID.make("azure") }), false],
    [new AIError.Authentication({ message }), false],
    [new AIError.RateLimit({ message }), true],
    [new AIError.QuotaExceeded({ message }), false],
    [new AIError.ContentFilter({ message }), false],
    [new AIError.Provider({ problem: "internal", message }), true],
    [new AIError.Provider({ problem: "incomplete-stream", message }), true],
    [new AIError.Provider({ problem: "unknown", message }), true],
    [new AIError.InvalidOutput({ message, route: "openai-chat" }), false],
    [transportTimeout("headers"), true],
    [transportTimeout("chunk"), true],
    [transportTimeout("total"), true],
    [transportTimeout(), true],
    [new AIError.Timeout({ scope: "poll", message, timeoutMs: 1000 }), false],
    [new AIError.Network({ message, transport: "websocket", operation: "read" }), true],
    [new AIError.Network({ message, transport: "websocket", operation: "write", delivery: "accepted" }), false],
    [new AIError.Network({ message, transport: "websocket", operation: "read", delivery: "rejected" }), false],
  ] as const
  const everyReason = cases.map(([reason]) => new AIError({ reason }))

  test("each reason says whether sending again may work, and the guards read any value", () => {
    expect(everyReason.map((error) => [error.reason._tag, error.isRetryable, isRetryable(error)])).toEqual(
      cases.map(([reason, retryable]) => [reason._tag, retryable, retryable]),
    )
    expect(everyReason.filter(isContextOverflow)).toEqual([everyReason[0]])
    expect([isRetryable(new Error("retry")), isContextOverflow("context-overflow")]).toEqual([false, false])
  })

  test("status", () => {
    expect([rateLimit.status, invalidRequest.status, transport.status]).toEqual([429, 404, undefined])
  })

  test("code", () => {
    expect([rateLimit.code, invalidRequest.code, transport.code]).toEqual([undefined, "model_not_found", undefined])
    expect(
      new AIError({
        reason: new AIError.Network({ message: "reset", transport: "http", operation: "read", code: "ECONNRESET" }),
      }).code,
    ).toBe("ECONNRESET")
  })

  test("isRetryable", () => {
    expect(invalidRequest.reason._tag).toBe("InvalidRequest")
    expect([rateLimit.isRetryable, invalidRequest.isRetryable, transport.isRetryable]).toEqual([true, false, true])
  })

  test("a Go-active free-limit refusal stays a non-retryable quota even with a retry hint", () => {
    const body = JSON.stringify({
      type: "error",
      error: { type: "FreeLimitGoActiveError", message: "Free usage limit reached." },
      metadata: { workspace: "wrk_go", reason: "go_active" },
    })
    const failure = classifyProviderFailure({ message: "Free usage limit reached.", status: 429, rawBody: body })
    expect(failure._tag).toBe("QuotaExceeded")
    expect(
      new AIError({
        reason: new AIError.QuotaExceeded({
          message: "Free usage limit reached.",
          body,
          http: new HttpContext({
            url: "https://opencode.ai/inference/openai/v1/chat/completions",
            status: 429,
            headers: { "x-should-retry": "true" },
          }),
        }),
      }).isRetryable,
    ).toBe(false)
  })

  test("x-should-retry applies to failed responses, not streams that drop after a successful one", () => {
    const failure = (status: number, hint: string) =>
      new AIError({
        reason: new AIError.Network({
          message: "Connection lost while reading the response: ECONNRESET",
          transport: "http",
          operation: "read",
          code: "ECONNRESET",
          http: new HttpContext({ url: "https://api.test/v1", status, headers: { "x-should-retry": hint } }),
        }),
      })

    expect([failure(500, "false").isRetryable, failure(500, "true").isRetryable]).toEqual([false, true])
    expect(failure(200, "false").isRetryable).toBe(true)
  })

  test("retryAfterMs", () => {
    expect([rateLimit.retryAfterMs, invalidRequest.retryAfterMs, transport.retryAfterMs]).toEqual([
      2000,
      undefined,
      undefined,
    ])
  })

  test("withContext extracts provider codes when code was omitted and ignores non-provider reasons", () => {
    const body = JSON.stringify({ error: { code: "model_not_found", message: "bad" } })
    const fromBody = withContext(new AIError.InvalidRequest({ message: "bad" }), { body })
    expect(fromBody._tag === "InvalidRequest" && fromBody.code).toBe("model_not_found")

    const http = new HttpContext({
      url: "https://bedrock-runtime.us-east-1.amazonaws.com/model/claude/converse-stream",
      status: 429,
      headers: { "x-amzn-errortype": "ThrottlingException:http://internal.amazon.com/coral/com.amazon.bedrock/" },
    })
    const fromHeader = withContext(new AIError.RateLimit({ message: "throttled" }), { http })
    expect(fromHeader._tag === "RateLimit" && fromHeader.code).toBe("ThrottlingException")

    const preserved = withContext(new AIError.InvalidRequest({ message: "bad", code: "already_set" }), { body })
    expect(preserved._tag === "InvalidRequest" && preserved.code).toBe("already_set")

    const network = withContext(
      new AIError.Network({ message: "reset", transport: "http", operation: "read" }),
      { body, http },
    )
    expect(network._tag === "Network" && network.code).toBeUndefined()

    const timeout = withContext(new AIError.Timeout({ message: "timed out" }), { body, http })
    expect("code" in timeout).toBe(false)
  })
})
