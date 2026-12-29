//! Regression tests verifying transcription retries and polling honor the client's injected `Clock`.

#![cfg(feature = "assemblyai")]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use opencode_ai::media::job::Clock;
use opencode_ai::providers::AssemblyAi;
use opencode_ai::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};
use opencode_ai::{Client, MediaAsset, PollOptions, TranscriptionRequest};

#[tokio::test(start_paused = true)]
async fn transcription_read_retry_uses_the_injected_clock() {
    struct FlakyThenOk(AtomicUsize);
    impl Transport for FlakyThenOk {
        fn send(&self, _r: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            let n = self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                let (status, body) = if n == 0 {
                    (503, "{}".to_owned())
                } else {
                    (200, r#"{"id":"t1","status":"processing"}"#.to_owned())
                };
                Ok(HttpResponse {
                    status,
                    headers: BTreeMap::new(),
                    body: Box::pin(futures_util::stream::once(
                        async move { Ok(Bytes::from(body)) },
                    )),
                })
            })
        }
    }

    struct CountingClock(AtomicUsize);
    impl Clock for CountingClock {
        fn now_ms(&self) -> u64 {
            0
        }
        fn sleep(&self, _d: Duration) -> BoxFuture<'static, ()> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {})
        }
    }

    let clock = Arc::new(CountingClock(AtomicUsize::new(0)));
    let client = Client::builder()
        .transport(Arc::new(FlakyThenOk(AtomicUsize::new(0))))
        .clock(clock.clone())
        .build()
        .unwrap();
    let model = AssemblyAi::from_env()
        .api_key("k")
        .transcription("universal");
    let status = client.transcription().status(&model, "t1").await.unwrap();
    assert!(status.is_running());
    assert_eq!(
        clock.0.load(Ordering::SeqCst),
        1,
        "retry backoff bypassed the injected Clock"
    );
}

#[tokio::test(start_paused = true)]
async fn transcription_queued_poll_uses_the_injected_clock() {
    struct QueuedPollTransport(AtomicUsize);
    impl Transport for QueuedPollTransport {
        fn send(&self, r: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            let n = self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                let body = if r.method == "POST" && r.url.ends_with("/upload") {
                    r#"{"upload_url":"https://cdn.assemblyai.com/upload/u1"}"#.to_owned()
                } else if r.method == "POST" {
                    r#"{"id":"t1","status":"queued"}"#.to_owned()
                } else if n <= 2 {
                    r#"{"id":"t1","status":"processing"}"#.to_owned()
                } else {
                    r#"{"id":"t1","status":"completed","text":"hello"}"#.to_owned()
                };
                Ok(HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: Box::pin(futures_util::stream::once(
                        async move { Ok(Bytes::from(body)) },
                    )),
                })
            })
        }
    }

    struct CountingClock(AtomicUsize);
    impl Clock for CountingClock {
        fn now_ms(&self) -> u64 {
            0
        }
        fn sleep(&self, _d: Duration) -> BoxFuture<'static, ()> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {})
        }
    }

    let clock = Arc::new(CountingClock(AtomicUsize::new(0)));
    let client = Client::builder()
        .transport(Arc::new(QueuedPollTransport(AtomicUsize::new(0))))
        .clock(clock.clone())
        .build()
        .unwrap();
    let model = AssemblyAi::from_env()
        .api_key("k")
        .transcription("universal");
    let audio =
        MediaAsset::from_bytes(Bytes::from_static(b"RIFF\x00\x00\x00\x00WAVE"), "audio/wav");
    let resp = client
        .transcription()
        .generate(TranscriptionRequest::new(model, audio))
        .poll(PollOptions::default().interval(Duration::from_secs(5)))
        .await
        .unwrap();
    assert_eq!(resp.text, "hello");
    assert!(
        clock.0.load(Ordering::SeqCst) >= 1,
        "queued transcription poll bypassed the injected Clock"
    );
}
