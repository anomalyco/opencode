# `ai` (Blood)

Streaming multi-provider AI package for Blood (`namespace ai`), built on Blood's standard `http.Client` service. It provides text generation, streaming, tool loops, compaction, images, video, speech, transcription, embeddings, decisions, experimental extraction, and a minimal `ai.codec` escape hatch for custom transports.

- **Single package, zero FFI, zero `provide`:** `ai` performs no `provide` and uses no `std.Unsafe` or FFI. Callers wire `http.Client` (and a TLS layer) plus `std.sys.Clock` at the application root.
- **Redacted, fail-closed credentials:** `ai.Auth` wraps secrets in `std.Redacted<str>` so `std.Show`, string interpolation, and `std.Json` emit `"<REDACTED>"`. Provider options default to `Auth.Unset`, so forgetting `.with_env()?` or `auth:` (or passing an empty key) fails with `ErrorKind.Authentication` before sending a request; pass `auth: .Keyless` for unauthenticated endpoints.
- **Shared parity:** Wire behavior, error classification, provider catalogs, and recorded cassettes stay aligned with `packages/ai` and `packages/ai-rs`.

See [INTERFACE.md](INTERFACE.md) for the public API reference and [AGENTS.md](AGENTS.md) for repository conventions and checks.

## Install

Add the transitive `grants` required by `http` to your `package.blood` (Blood requires one `Grant` per transitive target package), then install `http`, `tls.awslc`, and `ai` with `blood pkg add`:

```sh
blood pkg add http --caps=Clock,Fs,Net,Process,Random,Scheduler
blood pkg add tls.awslc --allow-ffi --caps=Fs,Random
blood pkg add https://github.com/anomalyco/opencode.git \
  --name=ai --path=packages/ai-blood --branch=dev \
  --caps=Clock,Env,Fs,Net,Process,Random,Scheduler
```

Resulting `package.blood` (run `blood pkg lock` to generate or refresh `package.lock`):

```blood
Package {
    name: "app"
    src: "src"
    entry: "app.main"
    deps: [
        Dep {
            name: "ai"
            source: .Git { url: "https://github.com/anomalyco/opencode.git", branch: "dev", path: "packages/ai-blood" }
            caps: [.Clock, .Env, .Fs, .Net, .Process, .Random, .Scheduler]
        }
        Dep { name: "http", source: .Blood, caps: [.Clock, .Fs, .Net, .Process, .Random, .Scheduler] }
        Dep { name: "tls.awslc", source: .Blood, allow_ffi: true, caps: [.Fs, .Random] }
    ]
    grants: [
        Grant { via: ["http", "schedule"], source: .Blood, caps: [.Clock] }
        Grant { via: ["http", "tls"], source: .Blood, caps: [.Fs] }
        Grant { via: ["http", "tls.io"], source: .Blood, caps: [.Fs, .Net] }
    ]
}
```

On Blood `0.0.30`, `ai` declares `http`'s capability set (until upstream `pkg/http` splits its contract root) plus `.Env` for `Provider.with_env` and `Provider.from_env`.

## TLS, Transport, and Crypto Notes

- **Real applications:** provide `http.Client.Host, tls.awslc.Sys, tls.awslc.Live` (AWS-LC, requires `allow_ffi: true` on `tls.awslc`). `http.Client.Host` includes `std.sys.Clock`, `std.sys.Env`, and `std.sys.Stdio`.
- **Tests:** provide `http.Client.Stub(move stub), std.sys.Clock.Fixed` for offline tests with zero sockets, TLS, or FFI, or `tls.Unaudited` when exercising TLS in tests (add `Dep { name: "tls", source: .Blood, caps: [.Fs] }` and remove the `["http", "tls"]` grant).
- **No TLS / local HTTP:** provide `std.sys.Host, std.tasks.PoolTasks, http.DnsLookup, http.Client.Reactor(http.ClientReactorConfig { allow_http: true, allow_private_ips: true }), tls.Disabled` (with `tls` added as a direct dep as above; swap `tls.Disabled` for `tls.awslc.Sys, tls.awslc.Live` if you also call HTTPS endpoints).
- **Bedrock SigV4:** `amazon_bedrock` request signing uses Blood's unaudited `std.crypto` (`std.crypto.sha256` and `std.crypto.hmac_sha256`) directly rather than requiring a `crypto.Crypto` service on every caller.
- **Streaming limits:** streaming calls send `Accept-Encoding: identity` by default (unless overridden in `headers`) to avoid gzip buffering latency. On Blood `0.0.30`, `http.SseParser` enforces a 1 MiB line limit and 4 MiB per-event data limit.

## Quickstart

```blood
namespace app

pub fn main() -> u8 {
    provide { http.Client.Host, tls.awslc.Sys, tls.awslc.Live } {
        try {
            let model = ai.openai().with_env()?.model("gpt-6-luna")
            let reply = ai.text(model, "Explain linear types in one sentence.")?
            std.sys.Stdio.write_out("${reply}\n")?
            0u8
        } catch {
            ai.Error { kind, message, .. } => {
                std.sys.Stdio.eprintln("error (${kind}): ${message}")
                1u8
            },
            std.sys.IoError { kind, .. } => {
                std.sys.Stdio.eprintln("io error: ${kind.message()}")
                1u8
            },
        }
    }
}
```

### Streaming

```blood
let model = ai.openai().with_env()?.model("gpt-6-luna")
let stream = ai.stream(model, [ai.Message.user("Count from 1 to 5.")])?
defer ai.TextStream.close(move stream)

loop {
    let .Some(event) = stream.next()? else { break }
    if event is .TextDelta { text, .. } {
        std.sys.Stdio.write_out(text)?
    }
}
```

### Tool Loop

```blood
let model = ai.openai().with_env()?.model("gpt-6-luna")
let tools: Vec<ai.Tool> = [
    ai.Tool {
        name: "weather",
        description: "Get the current weather for a city.",
        parameters_json: "{\"type\":\"object\",\"properties\":{\"city\":{\"type\":\"string\"}},\"required\":[\"city\"]}",
    },
]

let res = ai.agent_loop(
    model,
    [ai.Message.user("How warm is Paris?")],
    ai.LoopOptions { tools, max_steps: 4u64 },
    |call: ai.LoopToolCall| match call.name {
        "weather" => ai.ToolOutput.Ok { content: "18C and sunny" },
        _ => ai.ToolOutput.Error { message: "unknown tool: ${call.name}" },
    },
)?
std.sys.Stdio.write_out("${res.text()}\n")?
```

### Media, Embeddings, Decisions, and Extraction

```blood
// Image
let img_model = ai.openai().with_env()?.image("gpt-image-2.6-sunburst")?
let img = ai.image.generate(img_model, "A red lighthouse on a rock, flat illustration", aspect_ratio: .Some("1:1"))?

// Video
let vid_model = ai.xai().with_env()?.video("grok-imagine-video-1.5")?
let vid = ai.video.generate(vid_model, "A red balloon drifting up against a blue sky.", duration_sec: .Some(2u64))?

// Speech
let sp_model = ai.deepgram().with_env()?.speech("aura-2-thalia-en")?
let sp = ai.speech.generate(sp_model, "Hello from OpenCode.")?
std.sys.Fs.write("hello.mp3", sp.bytes)?

// Transcription
let tx_model = ai.openai().with_env()?.transcription("gpt-transcribe")?
let audio = std.sys.Fs.read("meeting.mp3")?
let tx = ai.transcription.generate(tx_model, audio, media_type: "audio/mpeg", language: .Some("en"))?

// Embeddings
let emb_model = ai.openai().with_env()?.embedding("text-embedding-3-small")?
let emb = ai.embed(emb_model, ["hello world"])?

// Decisions
let dec_model = ai.openai().with_env()?.decision("gpt-6-luna")?
let dec = ai.decide(
    dec_model,
    [.Text { text: "Refund my duplicate charge please." }],
    [
        .Choice {
            name: "intent",
            instructions: "Classify the request.",
            choices: [
                ai.DecisionChoice { value: .Str { value: "billing" }, description: .Some("Billing") },
                ai.DecisionChoice { value: .Str { value: "support" }, description: .Some("Support") },
            ],
        },
    ],
)?

// Experimental extraction (Cloudflare Workers AI)
let ext_model = ai.cloudflare_workers_ai(account_id: account_id.clone()).with_env()?.model("@cf/cloudflare/clairic")
let ext = ai.experimental.extract(
    ext_model,
    "Invoice #42 for Acme Corp is due on 2027-02-01.",
    [
        ai.ExtractionFieldSpec { name: "customer", kind: "string", description: "Customer name" },
        ai.ExtractionFieldSpec { name: "due_date", kind: "string", description: "Due date" },
    ],
)?
```

### Offline Testing

```blood
test "text call with http.Client.Stub" {
    let stub = http.ClientStubConfig.empty()
    provide { http.Client.Stub(move stub), std.sys.Clock.Fixed } {
        let sse = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"r1\",\"output\":[]}}\n\n"
        http.ClientStubCtrl.on_post("/v1/responses", 200u16, sse)
        let model = ai.openai(auth: .ApiKey { key: std.Redacted.new("test") }).model("gpt-6-luna")
        assert ai.text(model, "hi")? == "hello"
    }
}
```

### Custom Transports (`ai.codec`)

For non-blocking reactors or pure decode benchmarks that do not use `http.Client`, `ai.codec` exposes `ai.codec.encode_request` (returning `http.ClientRequest`), `ai.codec.Decoder`, and `ai.codec.classify_error`. See [INTERFACE.md](INTERFACE.md#low-level-codec-aicodec).

## Layout

- `package.blood`, `package.lock`, `src/` — the `ai` library (`namespace ai`), including in-package unit and catalog tests (`src/*_tests.blood`).
- `workspace.blood` — workspace root for `.`, `bench`, and `replay`.
- `replay/` — `ai_replay` cassette oracle (`ai_replay.main`) driving `ai.*` over `http.Client.Stub` + `std.sys.Clock.Fixed` and `ai.codec`.
- `bench/` — `ai_bench` deterministic zero-network streaming decode benchmark built on `ai.codec.Decoder`.
- `oracle/` — `index.jsonl` and `recordings.sha256` referencing the shared `../ai/test/fixtures/recordings` corpus.
- `tools/` — `diff_cassettes.ts` (TypeScript-vs-Blood differential parity) and Python manifest/parity scripts.
- `scripts/` — `ci.sh`, `pins.env`, and `remote-gate.sh`.

## Running Checks

With the pinned Blood toolchain (`scripts/pins.env`) on `PATH`:

```sh
bash packages/ai-blood/scripts/ci.sh
```

This runs Python tooling checks, `blood pkg fetch`, `blood check`, `blood lint` (zero warnings, zero advice), all `src/` (including shared catalog JSON validation), `bench/`, and `replay/` tests under `BLOOD_RT_SCRUB=1`, `ai_replay --self-check`, error-classification conformance, provider and non-core parity, and differential TypeScript-vs-Blood cassette parity.
