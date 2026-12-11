//! Exhaustive WebSocket pool tests porting:
//! - `test/websocket-pool.test.ts`
//! - `test/websocket-pool-lifecycle.test.ts`
//! - `test/websocket-pool-session.test.ts`
//! - `test/websocket-pool-live.test.ts` (against a local loopback TCP listener — zero external network)
//!
//! All timer-based tests use `tokio::time::pause()` + `tokio::time::advance()` (fake clock, zero wall time).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::transport::websocket::{
    ChannelCheckpoint, ChannelCreate, ChannelMode, ChannelObservation, EXCHANGE_FRAME_BUFFER,
    WebSocketChannelDriver, WebSocketChannelExchange, to_websocket_url,
};
use crate::transport::ws_trait::{
    SplitWebSocketChannel, WebSocketChannel, WebSocketConnector, WebSocketFrame,
    WebSocketHandshake, WebSocketOptions, WebSocketSink, WebSocketStream, WsBoxFuture,
};
use crate::{
    AiError, AiErrorReason, HttpContext, NetworkDelivery, NetworkPhase, NetworkRecovery, Timeout,
    TransportOperation, TransportType, WebSocketEventType, WebSocketFallback, WebSocketPool,
    WebSocketPoolSettings,
};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

// =============================================================================
// Duplex Mock Connector for Pool Tests
// =============================================================================

#[derive(Clone)]
struct RecordedSocket {
    session: String,
    url: String,
    headers: BTreeMap<String, String>,
    sent: Arc<Mutex<Vec<String>>>,
    closed: Arc<AtomicUsize>,
    read: Arc<AtomicUsize>,
    inbound_tx: mpsc::UnboundedSender<crate::Result<Option<WebSocketFrame>>>,
}

impl RecordedSocket {
    fn push_text(&self, frame: impl Into<String>) {
        let _ = self
            .inbound_tx
            .send(Ok(Some(WebSocketFrame::Text(frame.into()))));
    }

    fn push_err(&self, err: AiError) {
        let _ = self.inbound_tx.send(Err(err));
    }
}

struct DuplexMockConnector {
    opened: Arc<Mutex<Vec<RecordedSocket>>>,
    auto_reply: bool,
    connect_delay: Option<Duration>,
    connect_error: Option<Arc<dyn Fn() -> AiError + Send + Sync>>,
    send_error: Option<Arc<dyn Fn() -> AiError + Send + Sync>>,
    http_meta: Option<HttpContext>,
}

impl DuplexMockConnector {
    fn auto_reply() -> Arc<Self> {
        Arc::new(Self {
            opened: Arc::new(Mutex::new(Vec::new())),
            auto_reply: true,
            connect_delay: None,
            connect_error: None,
            send_error: None,
            http_meta: None,
        })
    }

    fn manual() -> Arc<Self> {
        Arc::new(Self {
            opened: Arc::new(Mutex::new(Vec::new())),
            auto_reply: false,
            connect_delay: None,
            connect_error: None,
            send_error: None,
            http_meta: None,
        })
    }
}

struct DuplexChannel {
    split: Option<SplitWebSocketChannel>,
    http: Option<HttpContext>,
}

impl WebSocketChannel for DuplexChannel {
    fn send(&mut self, _: WebSocketFrame) -> WsBoxFuture<'_, crate::Result<()>> {
        Box::pin(async { Ok(()) })
    }
    fn recv(&mut self) -> WsBoxFuture<'_, crate::Result<Option<WebSocketFrame>>> {
        Box::pin(async { Ok(None) })
    }
    fn close(&mut self) -> WsBoxFuture<'_, crate::Result<()>> {
        Box::pin(async { Ok(()) })
    }
    fn http(&self) -> Option<&HttpContext> {
        self.http.as_ref()
    }
    fn take_split(&mut self) -> Option<SplitWebSocketChannel> {
        self.split.take()
    }
}

struct MockSink {
    sent: Arc<Mutex<Vec<String>>>,
    closed: Arc<AtomicUsize>,
    inbound_tx: mpsc::UnboundedSender<crate::Result<Option<WebSocketFrame>>>,
    auto_reply: bool,
    send_error: Option<Arc<dyn Fn() -> AiError + Send + Sync>>,
}

impl WebSocketSink for MockSink {
    fn send(&mut self, frame: WebSocketFrame) -> WsBoxFuture<'_, crate::Result<()>> {
        let WebSocketFrame::Text(text) = frame else {
            return Box::pin(async { Ok(()) });
        };
        if let Some(err_fn) = &self.send_error {
            let err = err_fn();
            return Box::pin(async move { Err(err) });
        }
        self.sent.lock().unwrap().push(text.clone());
        if self.auto_reply {
            let _ = self
                .inbound_tx
                .send(Ok(Some(WebSocketFrame::Text(format!("completed:{text}")))));
        }
        Box::pin(async { Ok(()) })
    }

    fn close(&mut self) -> WsBoxFuture<'_, crate::Result<()>> {
        self.closed.fetch_add(1, Ordering::SeqCst);
        let _ = self.inbound_tx.send(Ok(None));
        Box::pin(async { Ok(()) })
    }
}

struct MockStream {
    rx: mpsc::UnboundedReceiver<crate::Result<Option<WebSocketFrame>>>,
    read: Arc<AtomicUsize>,
}

impl WebSocketStream for MockStream {
    fn recv(&mut self) -> WsBoxFuture<'_, crate::Result<Option<WebSocketFrame>>> {
        Box::pin(async move {
            match self.rx.recv().await {
                Some(item) => {
                    self.read.fetch_add(1, Ordering::SeqCst);
                    item
                }
                None => Ok(None),
            }
        })
    }
}

impl WebSocketConnector for DuplexMockConnector {
    fn connect(
        &self,
        session: &str,
        handshake: WebSocketHandshake,
    ) -> WsBoxFuture<'_, crate::Result<Box<dyn WebSocketChannel>>> {
        let session = session.to_owned();
        let delay = self.connect_delay;
        let connect_error = self.connect_error.clone();
        let opened = self.opened.clone();
        let auto_reply = self.auto_reply;
        let send_error = self.send_error.clone();
        let http = self.http_meta.clone();

        Box::pin(async move {
            if let Some(d) = delay {
                tokio::time::sleep(d).await;
            }
            if let Some(err_fn) = connect_error {
                return Err(err_fn());
            }
            let (tx, rx) = mpsc::unbounded_channel();
            let sent = Arc::new(Mutex::new(Vec::new()));
            let closed = Arc::new(AtomicUsize::new(0));
            let read = Arc::new(AtomicUsize::new(0));
            opened.lock().unwrap().push(RecordedSocket {
                session,
                url: handshake.url,
                headers: handshake.headers,
                sent: sent.clone(),
                closed: closed.clone(),
                read: read.clone(),
                inbound_tx: tx.clone(),
            });
            let split = SplitWebSocketChannel {
                sink: Box::new(MockSink {
                    sent,
                    closed,
                    inbound_tx: tx,
                    auto_reply,
                    send_error,
                }),
                stream: Box::new(MockStream { rx, read }),
                http: http.clone(),
            };
            Ok(Box::new(DuplexChannel {
                split: Some(split),
                http,
            }) as Box<dyn WebSocketChannel>)
        })
    }
}

type ObserveOverride = Box<dyn Fn(&str) -> ChannelObservation + Send>;

struct TestDriver {
    id: String,
    checkpoints: Option<Arc<Mutex<Vec<Option<ChannelCheckpoint>>>>>,
    observe_override: Option<ObserveOverride>,
}

impl WebSocketChannelDriver for TestDriver {
    fn create(&mut self, checkpoint: Option<&ChannelCheckpoint>) -> crate::Result<ChannelCreate> {
        if let Some(log) = &self.checkpoints {
            log.lock().unwrap().push(checkpoint.cloned());
        }
        Ok(ChannelCreate {
            message: self.id.clone(),
            mode: if checkpoint.is_some() {
                ChannelMode::Incremental
            } else {
                ChannelMode::Full
            },
        })
    }

    fn observe(
        &mut self,
        _create: &ChannelCreate,
        frame: &str,
    ) -> crate::Result<ChannelObservation> {
        if let Some(f) = &self.observe_override {
            return Ok(f(frame));
        }
        if frame.starts_with("frame:") {
            return Ok(ChannelObservation::Frame {
                frame: frame.to_owned(),
            });
        }
        Ok(ChannelObservation::Completed {
            frame: frame.to_owned(),
            checkpoint: Some(ChannelCheckpoint {
                protocol: "test".into(),
                value: json!(self.id),
            }),
        })
    }
}

fn make_exchange(
    id: &str,
    rotate_after: Option<Duration>,
    checkpoints: Option<Arc<Mutex<Vec<Option<ChannelCheckpoint>>>>>,
    observe_override: Option<ObserveOverride>,
) -> WebSocketChannelExchange {
    let fb_id = id.to_owned();
    WebSocketChannelExchange {
        handshake: WebSocketHandshake::new("wss://provider.test/responses"),
        rotate_after,
        fallback: Box::new(move || {
            Box::pin(async move {
                Ok(Box::pin(futures_util::stream::once(async move {
                    Ok(format!("fallback:{fb_id}"))
                }))
                    as crate::transport::websocket::FrameStream)
            })
        }),
        driver: Box::new(TestDriver {
            id: id.to_owned(),
            checkpoints,
            observe_override,
        }),
        request: None,
    }
}

async fn run_pool(
    pool: &Arc<WebSocketPool>,
    session: &str,
    exchange: WebSocketChannelExchange,
    idle_timeout: Option<Timeout>,
) -> crate::Result<Vec<String>> {
    let mut opts = WebSocketOptions::session(session);
    opts.idle_timeout = idle_timeout;
    let mut exec = pool.execute(&opts, exchange).await?;
    let mut out = Vec::new();
    while let Some(item) = exec.frames.next().await {
        out.push(item?);
    }
    exec.commit();
    Ok(out)
}

fn refused_err() -> AiError {
    AiError::new(
        AiErrorReason::Network {
            transport: TransportType::Websocket,
            operation: TransportOperation::Request,
            url: None,
            phase: Some(NetworkPhase::Connect),
            delivery: Some(NetworkDelivery::NotSent),
            recovery: None,
        },
        "refused",
    )
    .with_code(Some("ECONNREFUSED".into()))
}

// =============================================================================
// websocket-pool.test.ts
// =============================================================================

#[tokio::test]
async fn reuses_one_socket_per_session_and_isolates_sessions() {
    let conn = DuplexMockConnector::auto_reply();
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let ev_cb = events.clone();

    let pool = WebSocketPool::new(
        WebSocketPoolSettings::new()
            .connector(conn.clone())
            .on_event(move |ev| {
                ev_cb
                    .lock()
                    .unwrap()
                    .push(format!("{}:{}", ev.session, ev.event_type.as_str()));
            }),
    )
    .unwrap();

    run_pool(&pool, "a", make_exchange("first", None, None, None), None)
        .await
        .unwrap();
    run_pool(&pool, "a", make_exchange("second", None, None, None), None)
        .await
        .unwrap();
    run_pool(&pool, "b", make_exchange("third", None, None, None), None)
        .await
        .unwrap();

    {
        let opened = conn.opened.lock().unwrap();
        assert_eq!(opened.len(), 2);
        assert_eq!(opened[0].session, "a");
        assert_eq!(*opened[0].sent.lock().unwrap(), vec!["first", "second"]);
        assert_eq!(opened[1].session, "b");
        assert_eq!(*opened[1].sent.lock().unwrap(), vec!["third"]);
    }

    let a_events: Vec<String> = events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e.starts_with("a:"))
        .cloned()
        .collect();
    assert_eq!(
        a_events,
        vec![
            "a:connect",
            "a:send",
            "a:terminal",
            "a:reuse",
            "a:send",
            "a:terminal"
        ]
    );
    pool.close_all().await;
}

#[tokio::test(start_paused = true)]
async fn rotates_aged_socket_with_fake_clock_and_clears_checkpoint() {
    let conn = DuplexMockConnector::auto_reply();
    let checkpoints = Arc::new(Mutex::new(Vec::new()));
    let pool = WebSocketPool::new(WebSocketPoolSettings::new().connector(conn.clone())).unwrap();

    run_pool(
        &pool,
        "a",
        make_exchange(
            "first",
            Some(Duration::from_millis(1000)),
            Some(checkpoints.clone()),
            None,
        ),
        None,
    )
    .await
    .unwrap();

    tokio::time::advance(Duration::from_millis(999)).await;
    run_pool(
        &pool,
        "a",
        make_exchange(
            "second",
            Some(Duration::from_millis(1000)),
            Some(checkpoints.clone()),
            None,
        ),
        None,
    )
    .await
    .unwrap();

    tokio::time::advance(Duration::from_millis(1)).await;
    run_pool(
        &pool,
        "a",
        make_exchange(
            "third",
            Some(Duration::from_millis(1000)),
            Some(checkpoints.clone()),
            None,
        ),
        None,
    )
    .await
    .unwrap();

    {
        let opened = conn.opened.lock().unwrap();
        assert_eq!(opened.len(), 2);
        assert_eq!(*opened[0].sent.lock().unwrap(), vec!["first", "second"]);
        assert_eq!(opened[0].closed.load(Ordering::SeqCst), 1);
        assert_eq!(*opened[1].sent.lock().unwrap(), vec!["third"]);
    }
    {
        let cps = checkpoints.lock().unwrap();
        assert!(cps[0].is_none());
        assert_eq!(cps[1].as_ref().unwrap().value, json!("first"));
        assert!(cps[2].is_none());
    }
    pool.close_all().await;
}

#[tokio::test]
async fn retries_rejected_continuation_in_full_on_new_socket() {
    for recovery in [
        NetworkRecovery::RetryFull,
        NetworkRecovery::RotateAndRetryFull,
    ] {
        let conn = DuplexMockConnector::auto_reply();
        let checkpoints = Arc::new(Mutex::new(Vec::new()));
        let pool =
            WebSocketPool::new(WebSocketPoolSettings::new().connector(conn.clone())).unwrap();

        run_pool(
            &pool,
            "a",
            make_exchange("first", None, Some(checkpoints.clone()), None),
            None,
        )
        .await
        .unwrap();

        let err = run_pool(
            &pool,
            "a",
            make_exchange(
                "rejected",
                None,
                Some(checkpoints.clone()),
                Some(Box::new(move |_| ChannelObservation::Rejected {
                    recovery,
                    error: AiError::new(
                        AiErrorReason::Network {
                            transport: TransportType::Websocket,
                            operation: TransportOperation::Read,
                            url: None,
                            phase: Some(NetworkPhase::Receive),
                            delivery: Some(NetworkDelivery::Rejected),
                            recovery: Some(recovery),
                        },
                        "rejected",
                    ),
                })),
            ),
            None,
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err.reason(),
            AiErrorReason::Network {
                delivery: Some(NetworkDelivery::Rejected),
                ..
            }
        ));

        run_pool(
            &pool,
            "a",
            make_exchange("retry", None, Some(checkpoints.clone()), None),
            None,
        )
        .await
        .unwrap();

        {
            let opened = conn.opened.lock().unwrap();
            assert_eq!(opened.len(), 2);
            assert_eq!(*opened[0].sent.lock().unwrap(), vec!["first", "rejected"]);
            assert_eq!(*opened[1].sent.lock().unwrap(), vec!["retry"]);
        }
        {
            let cps = checkpoints.lock().unwrap();
            assert!(cps[0].is_none());
            assert!(cps[1].is_some());
            assert!(cps[2].is_none());
        }
        pool.close_all().await;
    }
}

#[tokio::test]
async fn fallback_modes_sticky_request_and_never() {
    for (mode, expected_attempts, expected_ok) in [
        (WebSocketFallback::Sticky, 1usize, true),
        (WebSocketFallback::Request, 2usize, true),
        (WebSocketFallback::Never, 2usize, false),
    ] {
        let attempts = Arc::new(AtomicUsize::new(0));
        let att_cb = attempts.clone();
        let conn = Arc::new(DuplexMockConnector {
            opened: Arc::new(Mutex::new(Vec::new())),
            auto_reply: false,
            connect_delay: None,
            connect_error: Some(Arc::new(move || {
                att_cb.fetch_add(1, Ordering::SeqCst);
                refused_err()
            })),
            send_error: None,
            http_meta: None,
        });
        let pool = WebSocketPool::new(WebSocketPoolSettings::new().connector(conn).fallback(mode))
            .unwrap();

        let r1 = run_pool(&pool, "a", make_exchange("first", None, None, None), None).await;
        let r2 = run_pool(&pool, "a", make_exchange("second", None, None, None), None).await;
        assert_eq!(attempts.load(Ordering::SeqCst), expected_attempts);
        assert_eq!(r1.is_ok(), expected_ok);
        assert_eq!(r2.is_ok(), expected_ok);
        if expected_ok {
            assert_eq!(r1.unwrap(), vec!["fallback:first"]);
            assert_eq!(r2.unwrap(), vec!["fallback:second"]);
        }
        pool.close_all().await;
    }
}

#[tokio::test(start_paused = true)]
async fn idle_timeout_and_connect_timeout_with_fake_clock() {
    // 1. Per-call idle timeout fails with `idle-timeout` and poisons socket.
    let conn = DuplexMockConnector::manual();
    let pool = WebSocketPool::new(
        WebSocketPoolSettings::new()
            .connector(conn.clone())
            .fallback(WebSocketFallback::Never),
    )
    .unwrap();
    let err = run_pool(
        &pool,
        "a",
        make_exchange("hang", None, None, None),
        Some(Timeout::Duration(Duration::from_secs(5))),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code(), Some("idle-timeout"));
    assert_eq!(
        conn.opened.lock().unwrap()[0].closed.load(Ordering::SeqCst),
        1
    );
    pool.close_all().await;

    // 2. Hanging connect times out and falls back to HTTP.
    let slow_conn = Arc::new(DuplexMockConnector {
        opened: Arc::new(Mutex::new(Vec::new())),
        auto_reply: true,
        connect_delay: Some(Duration::from_secs(60)),
        connect_error: None,
        send_error: None,
        http_meta: None,
    });
    let pool = WebSocketPool::new(
        WebSocketPoolSettings::new()
            .connector(slow_conn)
            .connect_timeout(Duration::from_secs(2))
            .fallback(WebSocketFallback::Request),
    )
    .unwrap();
    let res = run_pool(&pool, "a", make_exchange("fb", None, None, None), None)
        .await
        .unwrap();
    assert_eq!(res, vec!["fallback:fb"]);
    pool.close_all().await;
}

// =============================================================================
// websocket-pool-lifecycle.test.ts & websocket-pool-session.test.ts
// =============================================================================

#[tokio::test(start_paused = true)]
async fn close_idle_after_closes_unused_socket_and_next_call_reconnects() {
    let conn = DuplexMockConnector::auto_reply();
    let pool = WebSocketPool::new(
        WebSocketPoolSettings::new()
            .connector(conn.clone())
            .close_idle_after(Duration::from_secs(10)),
    )
    .unwrap();

    run_pool(&pool, "a", make_exchange("first", None, None, None), None)
        .await
        .unwrap();
    assert_eq!(conn.opened.lock().unwrap().len(), 1);
    assert_eq!(
        conn.opened.lock().unwrap()[0].closed.load(Ordering::SeqCst),
        0
    );

    tokio::time::advance(Duration::from_secs(11)).await;
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    assert_eq!(
        conn.opened.lock().unwrap()[0].closed.load(Ordering::SeqCst),
        1
    );

    run_pool(&pool, "a", make_exchange("second", None, None, None), None)
        .await
        .unwrap();
    assert_eq!(conn.opened.lock().unwrap().len(), 2);
    pool.close_all().await;
}

#[tokio::test]
async fn close_mid_stream_drop_cancellation_and_hooks() {
    // 1. Mid-stream `close(session)` fails active call; next call opens a new socket.
    let conn = DuplexMockConnector::manual();
    let pool = WebSocketPool::new(
        WebSocketPoolSettings::new()
            .connector(conn.clone())
            .fallback(WebSocketFallback::Never),
    )
    .unwrap();

    let mut exec = pool
        .execute(
            &WebSocketOptions::session("a"),
            make_exchange("first", None, None, None),
        )
        .await
        .unwrap();
    let pool_closer = pool.clone();
    let close_task = tokio::spawn(async move {
        pool_closer.close("a").await;
    });
    let err = exec.frames.next().await.unwrap().unwrap_err();
    close_task.await.unwrap();
    assert!(matches!(err.reason(), AiErrorReason::Network { .. }));

    // 2. Dropping stream early (cancellation) poisons & closes the socket, clearing checkpoint.
    let conn2 = DuplexMockConnector::manual();
    let events: Arc<Mutex<Vec<WebSocketEventType>>> = Arc::new(Mutex::new(Vec::new()));
    let ev_cb = events.clone();
    let pool2 = WebSocketPool::new(
        WebSocketPoolSettings::new()
            .connector(conn2.clone())
            .on_event(move |ev| ev_cb.lock().unwrap().push(ev.event_type)),
    )
    .unwrap();

    {
        let mut exec = pool2
            .execute(
                &WebSocketOptions::session("s"),
                make_exchange("one", None, None, None),
            )
            .await
            .unwrap();
        conn2.opened.lock().unwrap()[0].push_text("frame:partial");
        let f = exec.frames.next().await.unwrap().unwrap();
        assert_eq!(f, "frame:partial");
        // Drop `exec` before terminal event!
    }
    tokio::task::yield_now().await;
    assert!(
        events
            .lock()
            .unwrap()
            .contains(&WebSocketEventType::Cancellation)
    );

    // 3. `on_handshake` affinity rotation + `on_send` / `on_receive` transform frames.
    let conn3 = DuplexMockConnector::auto_reply();
    let toggle = Arc::new(AtomicBool::new(false));
    let toggle_cb = toggle.clone();
    let pool3 = WebSocketPool::new(
        WebSocketPoolSettings::new()
            .connector(conn3.clone())
            .on_handshake(move |_ctx, mut hs| {
                let flag = toggle_cb.load(Ordering::SeqCst);
                async move {
                    hs.set_header(
                        "authorization",
                        if flag { "Bearer v2" } else { "Bearer v1" },
                    );
                    Ok(hs)
                }
            })
            .on_send(|_ctx, frame| async move { Ok(format!("sent:{frame}")) })
            .on_receive(|_ctx, frame| async move { Ok(format!("recv:{frame}")) }),
    )
    .unwrap();

    let r1 = run_pool(&pool3, "s", make_exchange("a", None, None, None), None)
        .await
        .unwrap();
    assert_eq!(r1, vec!["recv:completed:sent:a"]);
    toggle.store(true, Ordering::SeqCst);
    let r2 = run_pool(&pool3, "s", make_exchange("b", None, None, None), None)
        .await
        .unwrap();
    assert_eq!(r2, vec!["recv:completed:sent:b"]);
    assert_eq!(conn3.opened.lock().unwrap().len(), 2);
    pool3.close_all().await;
}

#[tokio::test]
async fn close_code_1009_idle_data_poison_repeated_stream_failures_and_burst() {
    // 1. Server close code 1009 before response observed falls back to HTTP (sticky).
    let conn = DuplexMockConnector::manual();
    let pool = WebSocketPool::new(
        WebSocketPoolSettings::new()
            .connector(conn.clone())
            .fallback(WebSocketFallback::Sticky),
    )
    .unwrap();

    let mut exec = pool
        .execute(
            &WebSocketOptions::session("big"),
            make_exchange("huge", None, None, None),
        )
        .await
        .unwrap();
    conn.opened.lock().unwrap()[0].push_err(
        AiError::new(
            AiErrorReason::Network {
                transport: TransportType::Websocket,
                operation: TransportOperation::Read,
                url: None,
                phase: Some(NetworkPhase::Close),
                delivery: None,
                recovery: None,
            },
            "WebSocket closed with code 1009",
        )
        .with_code(Some("1009".into())),
    );
    let got = exec.frames.next().await.unwrap().unwrap();
    assert_eq!(got, "fallback:huge");
    // Sticky: next call also uses HTTP without opening another socket.
    let got2 = run_pool(&pool, "big", make_exchange("next", None, None, None), None)
        .await
        .unwrap();
    assert_eq!(got2, vec!["fallback:next"]);
    assert_eq!(conn.opened.lock().unwrap().len(), 1);
    pool.close_all().await;

    // 2. Unsolicited data while idle poisons and closes the socket.
    let conn2 = DuplexMockConnector::auto_reply();
    let pool2 = WebSocketPool::new(WebSocketPoolSettings::new().connector(conn2.clone())).unwrap();
    run_pool(&pool2, "i", make_exchange("one", None, None, None), None)
        .await
        .unwrap();
    conn2.opened.lock().unwrap()[0].push_text("unsolicited");
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    assert_eq!(
        conn2.opened.lock().unwrap()[0]
            .closed
            .load(Ordering::SeqCst),
        1
    );
    // Next call opens a fresh socket.
    run_pool(&pool2, "i", make_exchange("two", None, None, None), None)
        .await
        .unwrap();
    assert_eq!(conn2.opened.lock().unwrap().len(), 2);
    pool2.close_all().await;

    // 3. Buffers synchronous burst of 1500 frames without loss.
    let conn3 = DuplexMockConnector::manual();
    let pool3 = WebSocketPool::new(WebSocketPoolSettings::new().connector(conn3.clone())).unwrap();
    let mut exec = pool3
        .execute(
            &WebSocketOptions::session("burst"),
            make_exchange("go", None, None, None),
        )
        .await
        .unwrap();
    {
        let sock = &conn3.opened.lock().unwrap()[0];
        for i in 0..1500 {
            sock.push_text(format!("frame:{i}"));
        }
        sock.push_text("completed:done");
    }
    let mut count = 0usize;
    while let Some(item) = exec.frames.next().await {
        item.unwrap();
        count += 1;
    }
    assert_eq!(count, 1501);
    pool3.close_all().await;

    // 4. 5 consecutive mid-stream socket failures move a sticky session onto HTTP.
    let conn4 = DuplexMockConnector::manual();
    let pool4 = WebSocketPool::new(
        WebSocketPoolSettings::new()
            .connector(conn4.clone())
            .fallback(WebSocketFallback::Sticky),
    )
    .unwrap();
    for i in 0..5 {
        let mut exec = pool4
            .execute(
                &WebSocketOptions::session("flaky"),
                make_exchange(&format!("req-{i}"), None, None, None),
            )
            .await
            .unwrap();
        conn4.opened.lock().unwrap()[i].push_err(
            AiError::new(
                AiErrorReason::Network {
                    transport: TransportType::Websocket,
                    operation: TransportOperation::Read,
                    url: None,
                    phase: Some(NetworkPhase::Close),
                    delivery: None,
                    recovery: None,
                },
                "socket died",
            )
            .with_code(Some("1006".into())),
        );
        assert!(exec.frames.next().await.unwrap().is_err());
    }
    // 6th call falls back directly to HTTP!
    let res = run_pool(
        &pool4,
        "flaky",
        make_exchange("sixth", None, None, None),
        None,
    )
    .await
    .unwrap();
    assert_eq!(res, vec!["fallback:sixth"]);
    pool4.close_all().await;

    // 5. `to_websocket_url` maps http/https and rejects invalid schemes.
    assert_eq!(
        to_websocket_url("https://api.openai.com/v1/responses").unwrap(),
        "wss://api.openai.com/v1/responses"
    );
    assert_eq!(
        to_websocket_url("http://127.0.0.1:8080/v1").unwrap(),
        "ws://127.0.0.1:8080/v1"
    );
    assert!(to_websocket_url("ftp://example.com").is_err());
}

// =============================================================================
// websocket-pool-live.test.ts (real local loopback tokio-tungstenite server)
// =============================================================================

#[cfg(feature = "websocket")]
#[tokio::test]
async fn live_loopback_reuses_connection_handles_ping_pong_binary_oversized_and_rejected_upgrade() {
    use crate::TungsteniteConnector;
    use tokio_tungstenite::tungstenite::Message as WsMsg;
    use tokio_tungstenite::tungstenite::handshake::server::{Request as HsReq, Response as HsResp};

    // 1. Local WS server: echoes with ping/pong, checks custom header, supports binary & oversized modes.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen_header: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let seen_header_srv = seen_header.clone();
    let conn_count = Arc::new(AtomicUsize::new(0));
    let conn_count_srv = conn_count.clone();

    let server = tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                break;
            };
            let hdr_slot = seen_header_srv.clone();
            let cc = conn_count_srv.clone();
            tokio::spawn(async move {
                cc.fetch_add(1, Ordering::SeqCst);
                let ws =
                    tokio_tungstenite::accept_hdr_async(tcp, move |req: &HsReq, resp: HsResp| {
                        if let Some(v) = req.headers().get("x-custom-ws") {
                            *hdr_slot.lock().unwrap() = v.to_str().ok().map(str::to_owned);
                        }
                        Ok(resp)
                    })
                    .await
                    .unwrap();
                let (mut sink, mut stream) = ws.split();
                while let Some(Ok(msg)) = stream.next().await {
                    match msg {
                        WsMsg::Text(t) => {
                            let s = t.to_string();
                            if s == "send-binary" {
                                let _ = sink
                                    .send(WsMsg::Binary(Bytes::from_static(b"\x01\x02")))
                                    .await;
                            } else if s == "send-oversized" {
                                let big = "x".repeat(16 * 1024 * 1024 + 64);
                                let _ = sink.send(WsMsg::Text(big.into())).await;
                            } else {
                                let _ = sink.send(WsMsg::Ping(Bytes::from_static(b"hi"))).await;
                                let _ = sink
                                    .send(WsMsg::Text(format!("completed:{s}").into()))
                                    .await;
                            }
                        }
                        WsMsg::Close(_) => break,
                        _ => {}
                    }
                }
            });
        }
    });

    let ws_url = format!("ws://{addr}/responses");
    let pool = WebSocketPool::new(
        WebSocketPoolSettings::new()
            .connector(Arc::new(TungsteniteConnector))
            .fallback(WebSocketFallback::Never),
    )
    .unwrap();

    let make_live_exchange = |id: &str| {
        let mut hs = WebSocketHandshake::new(ws_url.clone());
        hs.set_header("x-custom-ws", "live-test");
        let fb_id = id.to_owned();
        WebSocketChannelExchange {
            handshake: hs,
            rotate_after: None,
            fallback: Box::new(move || {
                Box::pin(async move {
                    Ok(Box::pin(futures_util::stream::once(async move {
                        Ok(format!("fallback:{fb_id}"))
                    }))
                        as crate::transport::websocket::FrameStream)
                })
            }),
            driver: Box::new(TestDriver {
                id: id.to_owned(),
                checkpoints: None,
                observe_override: None,
            }),
            request: None,
        }
    };

    // Reuses one real connection across two exchanges + Ping/Pong + custom header.
    let r1 = run_pool(&pool, "live", make_live_exchange("one"), None)
        .await
        .unwrap();
    let r2 = run_pool(&pool, "live", make_live_exchange("two"), None)
        .await
        .unwrap();
    assert_eq!(r1, vec!["completed:one"]);
    assert_eq!(r2, vec!["completed:two"]);
    assert_eq!(conn_count.load(Ordering::SeqCst), 1);
    assert_eq!(seen_header.lock().unwrap().as_deref(), Some("live-test"));

    // Poisons real connection after unsupported binary frame.
    let err_bin = run_pool(&pool, "live", make_live_exchange("send-binary"), None)
        .await
        .unwrap_err();
    assert_eq!(err_bin.code(), Some("message"));

    // Next call opens a fresh real connection.
    let r3 = run_pool(&pool, "live", make_live_exchange("after-binary"), None)
        .await
        .unwrap();
    assert_eq!(r3, vec!["completed:after-binary"]);
    assert_eq!(conn_count.load(Ordering::SeqCst), 2);

    // Rejects oversized (>16 MiB) frame and closes connection.
    let err_big = run_pool(&pool, "live", make_live_exchange("send-oversized"), None)
        .await
        .unwrap_err();
    assert_eq!(err_big.code(), Some("message-too-large"));

    pool.close_all().await;
    server.abort();

    // 2. Rejected HTTP upgrade (503) falls back once in `Request` mode.
    let reject_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let reject_addr = reject_listener.local_addr().unwrap();
    let reject_server = tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        if let Ok((mut sock, _)) = reject_listener.accept().await {
            let _ = sock
                .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n")
                .await;
        }
    });
    let fb_pool = WebSocketPool::new(
        WebSocketPoolSettings::new()
            .connector(Arc::new(TungsteniteConnector))
            .fallback(WebSocketFallback::Request),
    )
    .unwrap();
    let fb_exchange = WebSocketChannelExchange {
        handshake: WebSocketHandshake::new(format!("ws://{reject_addr}/responses")),
        rotate_after: None,
        fallback: Box::new(|| {
            Box::pin(async {
                Ok(Box::pin(futures_util::stream::once(async {
                    Ok("http-fallback-ok".to_owned())
                }))
                    as crate::transport::websocket::FrameStream)
            })
        }),
        driver: Box::new(TestDriver {
            id: "x".into(),
            checkpoints: None,
            observe_override: None,
        }),
        request: None,
    };
    let fb_res = run_pool(&fb_pool, "rej", fb_exchange, None).await.unwrap();
    assert_eq!(fb_res, vec!["http-fallback-ok"]);
    fb_pool.close_all().await;
    reject_server.abort();
}

#[tokio::test]
async fn serializes_concurrent_calls_commits_only_on_outer_completion_and_exposes_http_meta() {
    // 1. Concurrent calls on the same session serialize without interleaving; cancelling a queued call
    //    leaves the active exchange unaffected.
    let conn = DuplexMockConnector::manual();
    let pool = WebSocketPool::new(WebSocketPoolSettings::new().connector(conn.clone())).unwrap();

    let mut first_exec = pool
        .execute(
            &WebSocketOptions::session("s"),
            make_exchange("first", None, None, None),
        )
        .await
        .unwrap();

    // Queue a second call that will wait on the session semaphore, then abort it.
    let pool_q = pool.clone();
    let queued = tokio::spawn(async move {
        run_pool(
            &pool_q,
            "s",
            make_exchange("queued", None, None, None),
            None,
        )
        .await
    });
    tokio::task::yield_now().await;
    queued.abort();
    let _ = queued.await;

    // Complete the first call cleanly.
    conn.opened.lock().unwrap()[0].push_text("completed:first");
    assert_eq!(
        first_exec.frames.next().await.unwrap().unwrap(),
        "completed:first"
    );
    first_exec.commit();

    // 2. Uncommitted checkpoint is discarded on the next call (outer completion did not call commit()).
    let checkpoints = Arc::new(Mutex::new(Vec::new()));
    let conn2 = DuplexMockConnector::auto_reply();
    let pool2 = WebSocketPool::new(WebSocketPoolSettings::new().connector(conn2.clone())).unwrap();
    {
        let mut exec = pool2
            .execute(
                &WebSocketOptions::session("u"),
                make_exchange("one", None, Some(checkpoints.clone()), None),
            )
            .await
            .unwrap();
        while let Some(item) = exec.frames.next().await {
            item.unwrap();
        }
        // Intentionally do NOT call `exec.commit()`!
    }
    run_pool(
        &pool2,
        "u",
        make_exchange("two", None, Some(checkpoints.clone()), None),
        None,
    )
    .await
    .unwrap();
    {
        let cps = checkpoints.lock().unwrap();
        assert!(cps[0].is_none());
        assert!(
            cps[1].is_none(),
            "uncommitted checkpoint must not be carried forward"
        );
    }

    // 3. Exposes HTTP handshake context from connection & `NotSent` send failure falls back without cancellation.
    let mut hdrs = BTreeMap::new();
    hdrs.insert("x-request-id".into(), "req_ws_1".into());
    let conn3 = Arc::new(DuplexMockConnector {
        opened: Arc::new(Mutex::new(Vec::new())),
        auto_reply: true,
        connect_delay: None,
        connect_error: None,
        send_error: None,
        http_meta: Some(HttpContext {
            url: "wss://provider.test/responses".into(),
            status: 101,
            headers: hdrs,
        }),
    });
    let pool3 = WebSocketPool::new(WebSocketPoolSettings::new().connector(conn3.clone())).unwrap();
    let mut exec3 = pool3
        .execute(
            &WebSocketOptions::session("h"),
            make_exchange("meta", None, None, None),
        )
        .await
        .unwrap();
    assert_eq!(exec3.http_context().unwrap().status, 101);
    while let Some(item) = exec3.frames.next().await {
        item.unwrap();
    }
    exec3.commit();
    assert_eq!(
        conn3.opened.lock().unwrap()[0].url,
        "wss://provider.test/responses"
    );
    assert!(conn3.opened.lock().unwrap()[0].headers.is_empty());

    // 4. Send error with `NotSent` falls back cleanly and does NOT emit `Cancellation`.
    let events: Arc<Mutex<Vec<WebSocketEventType>>> = Arc::new(Mutex::new(Vec::new()));
    let ev_cb = events.clone();
    let conn4 = Arc::new(DuplexMockConnector {
        opened: Arc::new(Mutex::new(Vec::new())),
        auto_reply: false,
        connect_delay: None,
        connect_error: None,
        send_error: Some(Arc::new(|| {
            AiError::new(
                AiErrorReason::Network {
                    transport: TransportType::Websocket,
                    operation: TransportOperation::Write,
                    url: None,
                    phase: Some(NetworkPhase::Send),
                    delivery: Some(NetworkDelivery::NotSent),
                    recovery: None,
                },
                "not open",
            )
            .with_code(Some("closed".into()))
        })),
        http_meta: None,
    });
    let pool4 = WebSocketPool::new(
        WebSocketPoolSettings::new()
            .connector(conn4)
            .fallback(WebSocketFallback::Request)
            .on_event(move |ev| ev_cb.lock().unwrap().push(ev.event_type)),
    )
    .unwrap();
    let fb = run_pool(&pool4, "ns", make_exchange("fb", None, None, None), None)
        .await
        .unwrap();
    assert_eq!(fb, vec!["fallback:fb"]);
    {
        let evs = events.lock().unwrap();
        assert!(evs.contains(&WebSocketEventType::Fallback));
        assert!(!evs.contains(&WebSocketEventType::Cancellation));
    }

    pool.close_all().await;
    pool2.close_all().await;
    pool3.close_all().await;
    pool4.close_all().await;
}

#[tokio::test(start_paused = true)]
async fn slow_consumer_pauses_socket_reads_at_the_frame_buffer() {
    let conn = DuplexMockConnector::manual();
    let pool = WebSocketPool::new(WebSocketPoolSettings::new().connector(conn.clone())).unwrap();
    let mut exec = pool
        .execute(
            &WebSocketOptions::session("slow").no_idle_timeout(),
            make_exchange("slow", None, None, None),
        )
        .await
        .unwrap();
    let socket = conn.opened.lock().unwrap()[0].clone();
    let total = EXCHANGE_FRAME_BUFFER * 4;
    (0..total).for_each(|i| socket.push_text(format!("frame:{i}")));
    socket.push_text("completed:slow");

    // The paused clock only advances once every task is blocked, so the reader has gone as far as it can.
    tokio::time::sleep(Duration::from_secs(1)).await;
    // The reader holds at most one frame beyond the buffer while it waits for a credit.
    assert_eq!(
        socket.read.load(Ordering::SeqCst),
        EXCHANGE_FRAME_BUFFER + 1
    );

    for i in 0..10 {
        assert_eq!(
            exec.frames.next().await.unwrap().unwrap(),
            format!("frame:{i}")
        );
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        socket.read.load(Ordering::SeqCst),
        EXCHANGE_FRAME_BUFFER + 11
    );

    let mut rest = Vec::new();
    while let Some(frame) = exec.frames.next().await {
        rest.push(frame.unwrap());
    }
    let expected: Vec<String> = (10..total)
        .map(|i| format!("frame:{i}"))
        .chain(["completed:slow".to_owned()])
        .collect();
    assert_eq!(rest, expected);
    exec.commit();
    pool.close_all().await;
}

#[tokio::test(start_paused = true)]
async fn disabled_idle_timeout_allows_long_pause_without_timing_out() {
    let conn = DuplexMockConnector::manual();
    let pool = WebSocketPool::new(WebSocketPoolSettings::new().connector(conn.clone())).unwrap();

    let mut exec = pool
        .execute(
            &WebSocketOptions::session("long").no_idle_timeout(),
            make_exchange("slow", None, None, None),
        )
        .await
        .unwrap();
    // Advance past the default 30m idle timeout — must NOT fail!
    tokio::time::advance(Duration::from_secs(60 * 60)).await;
    conn.opened.lock().unwrap()[0].push_text("completed:slow");
    assert_eq!(exec.frames.next().await.unwrap().unwrap(), "completed:slow");
    exec.commit();
    pool.close_all().await;
}
#[tokio::test]
async fn dropping_pool_without_close_all_frees_cycle_and_closes_sockets() {
    let conn = DuplexMockConnector::auto_reply();
    let weak_pool = {
        let pool =
            WebSocketPool::new(WebSocketPoolSettings::new().connector(conn.clone())).unwrap();
        run_pool(
            &pool,
            "drop-me",
            make_exchange("hi", None, None, None),
            None,
        )
        .await
        .unwrap();
        assert_eq!(conn.opened.lock().unwrap().len(), 1);
        assert_eq!(
            conn.opened.lock().unwrap()[0].closed.load(Ordering::SeqCst),
            0
        );
        Arc::downgrade(&pool)
    };
    // Dropping the last Arc<WebSocketPool> must break any background-task cycle and close sockets.
    assert!(weak_pool.upgrade().is_none(), "pool leaked via Arc cycle");
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    assert_eq!(
        conn.opened.lock().unwrap()[0].closed.load(Ordering::SeqCst),
        1
    );
}

#[test]
fn dropping_stream_and_pool_outside_tokio_runtime_does_not_panic() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let conn = DuplexMockConnector::manual();
    let (pool, exec) = rt.block_on(async {
        let pool =
            WebSocketPool::new(WebSocketPoolSettings::new().connector(conn.clone())).unwrap();
        let exec = pool
            .execute(
                &WebSocketOptions::session("off-rt"),
                make_exchange("pending", None, None, None),
            )
            .await
            .unwrap();
        (pool, exec)
    });
    // Shut down the runtime first, then drop both the active exchange stream and pool on a plain OS thread.
    rt.shutdown_background();
    std::thread::spawn(move || {
        drop(exec);
        drop(pool);
    })
    .join()
    .expect("dropping outside Tokio runtime must not panic");
}
