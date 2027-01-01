//! The UI endpoint's WebSocket listener: one thread accepts, one thread per connection reads
//! requests, and the host answers each on the UI thread, in order.

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender, SyncSender};

use serde_json::Value;
use tungstenite::Message;
use tungstenite::handshake::server::{ErrorResponse, Request as Upgrade, Response};

use crate::protocol::{self, Envelope, Request};

/// What reaches the host loop: a wake from the app's own threads, or a request.
pub(crate) enum Msg {
    Wake,
    Call(Call),
}

/// One request for the UI thread, with where its answer goes.
pub(crate) struct Call {
    pub(crate) request: Request,
    pub(crate) reply: SyncSender<Result<Value, String>>,
}

/// The wake the app's threads call; one message stands for any number of wakes until the host
/// takes it.
pub(crate) fn waker(tx: Sender<Msg>, pending: Arc<AtomicBool>) -> rune::Waker {
    Arc::new(move || {
        if !pending.swap(true, Ordering::SeqCst) {
            tx.send(Msg::Wake).ok();
        }
    })
}

pub(crate) fn listen(addr: SocketAddr, tx: Sender<Msg>, version: String) -> std::io::Result<SocketAddr> {
    let listener = TcpListener::bind(addr)?;
    let addr = listener.local_addr()?;
    std::thread::Builder::new().name("drive-ui".into()).spawn(move || {
        for stream in listener.incoming().flatten() {
            let (tx, version) = (tx.clone(), version.clone());
            let spawned = std::thread::Builder::new().name("drive-ui-socket".into()).spawn(move || serve(stream, &tx, &version));
            if spawned.is_err() {
                std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("rune-drive: failed to start a connection thread; the connection is closed unanswered\n")).ok();
            }
        }
    })?;
    Ok(addr)
}

fn serve(stream: TcpStream, tx: &Sender<Msg>, version: &str) {
    let Ok(mut socket) = tungstenite::accept_hdr(stream, no_browsers) else { return };
    loop {
        let input = match socket.read() {
            Ok(Message::Text(text)) => text.to_string(),
            Ok(Message::Binary(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
            Ok(Message::Close(_)) | Err(_) => return,
            Ok(_) => continue,
        };
        if let Some(response) = respond(&input, tx, version)
            && socket.send(Message::text(response.to_string())).is_err()
        {
            return;
        }
    }
}

/// A browser sends `Origin` with every WebSocket upgrade and Drive's client sends none: refusing
/// it keeps a web page the person has open from driving the app through the loopback port.
#[allow(clippy::result_large_err)]
fn no_browsers(request: &Upgrade, response: Response) -> Result<Response, ErrorResponse> {
    if !request.headers().contains_key(tungstenite::http::header::ORIGIN) {
        return Ok(response);
    }
    let mut refused = ErrorResponse::new(Some("cross-origin WebSocket upgrades are refused".to_owned()));
    *refused.status_mut() = tungstenite::http::StatusCode::FORBIDDEN;
    Err(refused)
}

fn respond(input: &str, tx: &Sender<Msg>, version: &str) -> Option<Value> {
    let Envelope { id, request } = match protocol::decode(input) {
        Ok(envelope) => envelope,
        Err(message) => return Some(protocol::failure(None, &message)),
    };
    let answer = match request {
        Request::Handshake(params) => protocol::handshake(&params, version),
        request => ask(tx, request),
    };
    match answer {
        Ok(result) => protocol::success(id, result),
        Err(message) => Some(protocol::failure(id, &message)),
    }
}

fn ask(tx: &Sender<Msg>, request: Request) -> Result<Value, String> {
    let (reply, answer) = mpsc::sync_channel(1);
    tx.send(Msg::Call(Call { request, reply })).map_err(|_| "the app has ended".to_owned())?;
    answer.recv().map_err(|_| "the app has ended".to_owned())?
}
