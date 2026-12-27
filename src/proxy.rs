//! Passes the traffic of Claude Code and Codex through unchanged and saves how
//! big each call was. It never saves the login, the prompts or the replies.
//!
//! Claude Code can use it in two ways: as the server (`ANTHROPIC_BASE_URL`),
//! or as a network proxy (`HTTPS_PROXY`). The second way also works for the
//! desktop app, but needs a certificate that Claude Code trusts.
//!
//! Codex uses it as the server (`openai_base_url`), also in the ChatGPT app.
//! It sends its calls through a WebSocket, one after the other.

use std::error::Error;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};
use std::thread;
use std::time::Duration;

use chrono::Utc;
use http_body_util::{BodyExt, Either, Full};
use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::http::request::Parts;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::upgrade::OnUpgrade;
use hyper::{Method, Request, Response, StatusCode, Uri};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::{Client, connect::HttpConnector};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rusqlite::Connection;
use rustls::ServerConfig;
use rustls::crypto::aws_lc_rs;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde::Deserialize;
use tokio::io::{
    self as tokio_io, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt,
    copy_bidirectional,
};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::{Builder, Runtime};
use tokio::signal::unix::{SignalKind, signal};
use tokio_rustls::TlsAcceptor;

use crate::measure::{self, Reply, Sent};
use crate::store::{self, Result};
use crate::websocket::Messages;

/// The only server for which the proxy reads encrypted connections.
const ANTHROPIC: &str = "api.anthropic.com:443";

/// The paths of Codex start with this, and the others belong to Claude Code.
pub const CODEX: &str = "/openai";
/// Codex's own servers, for a ChatGPT login and for an API key.
const CHATGPT: &str = "https://chatgpt.com/backend-api/codex";
const OPENAI: &str = "https://api.openai.com/v1";

/// The login passes through, so it must never go anywhere else. Codex's login
/// goes only to the servers of OpenAI, see `destination`.
/// Tests use a server on this computer.
pub fn parse_server(url: &str) -> std::result::Result<Uri, String> {
    let uri: Uri = url.parse().map_err(|e| format!("{e}"))?;
    let local = uri.scheme_str() == Some("http")
        && uri.host() == Some("127.0.0.1")
        && uri.port().is_some();
    if url == "https://api.anthropic.com" || local {
        Ok(uri)
    } else {
        Err("only https://api.anthropic.com is allowed".into())
    }
}

/// Reads the certificate that Claude Code trusts, and the key next to it.
/// Without one, the proxy can't read the connections that agents open
/// through it, and only passes them on.
pub fn certificate(file: &Path) -> Result<Option<TlsAcceptor>> {
    if !file.exists() {
        return Ok(None);
    }
    let certificate = CertificateDer::from_pem_file(file)?;
    let key = PrivateKeyDer::from_pem_file(file.with_extension("key"))?;
    let provider = Arc::new(aws_lc_rs::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)?;
    Ok(Some(Arc::new(config).into()))
}

/// Runs until someone stops the program.
pub fn serve(
    db: Connection,
    port: u16,
    server: Uri,
    certificate: Option<TlsAcceptor>,
) -> Result<()> {
    let (sender, receiver) = mpsc::channel::<Call>();
    let writer = thread::spawn(move || {
        for call in receiver {
            if let Err(e) = call.save(&db) {
                eprintln!("token-recount: a call was not saved: {e}");
            }
        }
    });

    let runtime = runtime()?;
    let result = runtime.block_on(async {
        let listener = listen(port).await?;
        let address = listener.local_addr()?;
        // The proxy must keep running even if nobody reads this.
        let _ = writeln!(io::stdout(), "Listening on http://{address}");
        let mut stop = signal(SignalKind::terminate())?;
        tokio::select! {
            result = accept(listener, server, sender, certificate) => result,
            result = tokio::signal::ctrl_c() => Ok(result?),
            _ = stop.recv() => Ok(()),
        }
    });
    // This ends the calls that are still running, so the writer gets them all.
    drop(runtime);
    writer.join().map_err(|_| "the database writer stopped")?;
    result
}

/// Runs a proxy only while `work` uses it, and returns the calls it saw.
pub fn record(
    server: Uri,
    work: impl AsyncFnOnce(SocketAddr) -> Result<()>,
) -> Result<Vec<Call>> {
    let (sender, calls) = mpsc::channel();
    let runtime = runtime()?;
    runtime.block_on(async {
        let listener = listen(0).await?;
        let address = listener.local_addr()?;
        tokio::select! {
            result = accept(listener, server, sender, None) => result,
            result = work(address) => result,
        }
    })?;
    drop(runtime);
    Ok(calls.iter().collect())
}

fn runtime() -> io::Result<Runtime> {
    Builder::new_current_thread().enable_all().build()
}

async fn listen(port: u16) -> Result<TcpListener> {
    Ok(TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| format!("can't use port {port}: {e}"))?)
}

type Answer = Response<Either<Relay, Full<Bytes>>>;

/// What every connection needs.
#[derive(Clone)]
struct Proxy {
    client: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
    server: Uri,
    sender: Sender<Call>,
    certificate: Option<TlsAcceptor>,
}

async fn accept(
    listener: TcpListener,
    server: Uri,
    sender: Sender<Call>,
    certificate: Option<TlsAcceptor>,
) -> Result<()> {
    let connector = HttpsConnectorBuilder::new()
        .with_provider_and_native_roots(aws_lc_rs::default_provider())?
        .https_or_http()
        .enable_http1()
        .build();
    let proxy = Proxy {
        client: Client::builder(TokioExecutor::new()).build(connector),
        server,
        sender,
        certificate,
    };
    loop {
        // One bad connection must not stop the others.
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(e) => {
                eprintln!("token-recount: a connection failed: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let _ = stream.set_nodelay(true);
        let proxy = proxy.clone();
        tokio::spawn(talk(stream, move |request| {
            let proxy = proxy.clone();
            async move {
                if request.method() == Method::CONNECT {
                    Ok(connect(request, proxy).await)
                } else {
                    forward(request, proxy).await
                }
            }
        }));
    }
}

/// Answers all requests on one connection.
async fn talk<F>(
    stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    answer: impl Fn(Request<Incoming>) -> F,
) where
    F: Future<Output = hyper::Result<Answer>>,
{
    // An error here only means that one side closed the connection.
    let _ = http1::Builder::new()
        .serve_connection(TokioIo::new(stream), service_fn(answer))
        .with_upgrades()
        .await;
}

/// Opens a connection that an agent asked for. It reads the calls to
/// Anthropic's server. Everything else stays encrypted and passes unread.
async fn connect(request: Request<Incoming>, mut proxy: Proxy) -> Answer {
    let to = request.uri().to_string();
    let certificate = proxy.certificate.take();
    if let Some(certificate) = certificate.filter(|_| to == ANTHROPIC) {
        tokio::spawn(async move {
            if let Ok(agent) = hyper::upgrade::on(request).await {
                match certificate.accept(TokioIo::new(agent)).await {
                    Ok(agent) => {
                        talk(agent, |r| forward(r, proxy.clone())).await;
                    }
                    Err(e) => eprintln!(
                        "token-recount: an agent did not accept the \
                         certificate: {e}"
                    ),
                }
            }
        });
        return Response::new(Either::Right(Full::default()));
    }
    match TcpStream::connect(&to).await {
        Ok(server) => {
            tokio::spawn(join(hyper::upgrade::on(request), server));
            Response::new(Either::Right(Full::default()))
        }
        Err(e) => unreachable_server(&format!("{to}: {e}")),
    }
}

/// Passes everything on, in both directions, until one side closes.
async fn join(
    agent: OnUpgrade,
    mut server: impl AsyncRead + AsyncWrite + Unpin,
) {
    if let Ok(agent) = agent.await {
        let mut agent = TokioIo::new(agent);
        let _ = copy_bidirectional(&mut agent, &mut server).await;
    }
}

fn unreachable_server(cause: &str) -> Answer {
    eprintln!("token-recount: can't reach the server: {cause}");
    let text = "token-recount can't reach the server";
    let mut response = Response::new(Either::Right(text.into()));
    *response.status_mut() = StatusCode::BAD_GATEWAY;
    response
}

/// Where a request goes, and whether it comes from Codex.
fn destination(server: Uri, head: &Parts) -> (Uri, bool) {
    let path = head.uri.path_and_query().map_or("/", |p| p.as_str());
    let codex = path.strip_prefix(CODEX).filter(|p| p.starts_with('/'));
    let to =
        match codex {
            // Tests use one server for everything.
            Some(path) if server.scheme_str() == Some("https") => {
                // Every API key of OpenAI starts like this.
                let has_key =
                    head.headers.get(header::AUTHORIZATION).is_some_and(
                        |login| login.as_bytes().starts_with(b"Bearer sk-"),
                    );
                let server = if has_key { OPENAI } else { CHATGPT };
                format!("{server}{path}").parse().ok()
            }
            _ => {
                let mut to = server.into_parts();
                to.path_and_query = head.uri.path_and_query().cloned();
                Uri::from_parts(to).ok()
            }
        };
    (to.unwrap_or_default(), codex.is_some())
}

async fn forward(
    mut request: Request<Incoming>,
    proxy: Proxy,
) -> hyper::Result<Answer> {
    let agent = hyper::upgrade::on(&mut request);
    let (mut head, body) = request.into_parts();
    let body = body.collect().await?.to_bytes();
    let path = head.uri.path();
    let is_responses = path.strip_prefix(CODEX) == Some("/responses");
    let is_call =
        head.method == Method::POST && (path == "/v1/messages" || is_responses);

    let (to, codex) = destination(proxy.server, &head);
    head.uri = to;
    // A WebSocket, for example.
    let upgrade = head.headers.get(header::UPGRADE).cloned();
    remove_connection_headers(&mut head.headers);
    if let Some(protocol) = upgrade {
        ask_for_upgrade(&mut head.headers, protocol);
    }
    head.headers.remove(header::HOST);
    head.headers.remove(header::CONTENT_LENGTH);
    if codex {
        // Without it, the messages are not compressed, so they can be read.
        head.headers.remove(header::SEC_WEBSOCKET_EXTENSIONS);
    }
    // Not compressed, so that the usage can be read.
    head.headers.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );

    let request = Request::from_parts(head, Full::new(body.clone()));
    let mut response = match proxy.client.request(request).await {
        Ok(response) => response,
        Err(e) => {
            let cause = e.source().map(|e| format!(": {e}"));
            let cause = cause.unwrap_or_default();
            return Ok(unreachable_server(&format!("{e}{cause}")));
        }
    };
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        let server = hyper::upgrade::on(&mut response);
        tokio::spawn(async move {
            if let Ok(server) = server.await {
                let server = TokioIo::new(server);
                if is_responses {
                    observe(agent, server, proxy.sender).await;
                } else {
                    join(agent, server).await;
                }
            }
        });
        return Ok(response.map(|_| Either::Right(Full::default())));
    }
    remove_connection_headers(response.headers_mut());
    let streamed = response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|t| t.as_bytes().starts_with(b"text/event-stream"));
    // A refused request costs nothing.
    let is_call = is_call && response.status().is_success();
    let call = is_call.then(|| Call::new(body, streamed));
    let sender = proxy.sender;
    Ok(response.map(|body| Either::Left(Relay { body, call, sender })))
}

fn ask_for_upgrade(headers: &mut HeaderMap, protocol: HeaderValue) {
    headers.insert(header::UPGRADE, protocol);
    headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
}

/// Removes the headers that belong to one connection, not to the message.
fn remove_connection_headers(headers: &mut HeaderMap) {
    for name in [
        "connection",
        "keep-alive",
        "proxy-authorization",
        "proxy-connection",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ] {
        headers.remove(name);
    }
}

pub struct Call {
    ts_ms: i64,
    /// What Codex sent ahead of the request, to save time.
    warmup: Option<Bytes>,
    request: Bytes,
    pub reply: Reply,
}

impl Call {
    fn new(request: Bytes, streamed: bool) -> Call {
        Call {
            ts_ms: Utc::now().timestamp_millis(),
            warmup: None,
            request,
            reply: Reply::new(streamed),
        }
    }

    /// Our own count of the text that was sent.
    pub fn sent(&self) -> Option<Sent> {
        let mut sent = measure::request(&self.request)?;
        if let Some(warmup) = &self.warmup {
            let first = measure::request(warmup)?;
            sent.count.chars += first.count.chars;
            sent.count.tokens += first.count.tokens;
            sent.previous = first.previous;
        }
        Some(sent)
    }

    fn save(mut self, db: &Connection) -> Result<()> {
        let received = self.reply.finish();
        let sent = self.sent();
        store::add_observed(db, self.ts_ms, &self.reply, sent, &received)
    }
}

/// Passes a WebSocket of Codex on, and reads the calls in it.
async fn observe(
    agent: OnUpgrade,
    server: impl AsyncRead + AsyncWrite,
    sender: Sender<Call>,
) {
    let Ok(agent) = agent.await else { return };
    let (from_agent, to_agent) = tokio_io::split(TokioIo::new(agent));
    let (from_server, to_server) = tokio_io::split(server);
    let calls = Mutex::new(Calls {
        requests: Messages::default(),
        replies: Messages::default(),
        call: None,
        warmup: None,
        sender,
    });
    let sent = |data: &[u8]| {
        if let Ok(mut calls) = calls.lock() {
            calls.sent(data);
        }
    };
    let received = |data: &[u8]| {
        if let Ok(mut calls) = calls.lock() {
            calls.received(data);
        }
    };
    // An error here only means that one side closed the connection.
    let _ = tokio::try_join!(
        copy(from_agent, to_server, sent),
        copy(from_server, to_agent, received),
    );
}

/// Passes one direction on until it closes, and shows each piece to `see`.
async fn copy(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    see: impl Fn(&[u8]),
) -> io::Result<()> {
    let mut buffer = vec![0; 1 << 14];
    loop {
        let length = from.read(&mut buffer).await?;
        if length == 0 {
            return to.shutdown().await;
        }
        // First, so that a request is known before its reply arrives.
        see(&buffer[..length]);
        to.write_all(&buffer[..length]).await?;
        to.flush().await?;
    }
}

/// The calls in one WebSocket. Each one ends before the next one starts.
struct Calls {
    requests: Messages,
    replies: Messages,
    call: Option<Running>,
    /// The last warm-up, and the ID of its reply.
    warmup: Option<(String, Bytes)>,
    sender: Sender<Call>,
}

struct Running {
    call: Call,
    /// It only sends text ahead. The server answers it without any output.
    is_warmup: bool,
}

/// The parts of a message from Codex that say what it is.
#[derive(Deserialize)]
struct Create {
    #[serde(rename = "type")]
    kind: String,
    generate: Option<bool>,
    previous_response_id: Option<String>,
}

impl Calls {
    fn sent(&mut self, data: &[u8]) {
        for message in self.requests.read(data) {
            let Ok(create) = serde_json::from_slice::<Create>(&message) else {
                continue;
            };
            if create.kind != "response.create" {
                continue;
            }
            self.end();
            let mut call = Call::new(message.into(), true);
            call.warmup = self
                .warmup
                .take()
                .filter(|(id, _)| {
                    create.previous_response_id.as_ref() == Some(id)
                })
                .map(|(_, request)| request);
            let is_warmup = create.generate == Some(false);
            self.call = Some(Running { call, is_warmup });
        }
    }

    fn received(&mut self, data: &[u8]) {
        for message in self.replies.read(data) {
            if let Some(running) = &mut self.call {
                running.call.reply.event(&message);
                if running.call.reply.complete {
                    self.end();
                }
            }
        }
    }

    fn end(&mut self) {
        let Some(Running { call, is_warmup }) = self.call.take() else {
            return;
        };
        match &call.reply.id {
            Some(id) if is_warmup => {
                self.warmup = Some((id.clone(), call.request));
            }
            Some(_) => {
                let _ = self.sender.send(call);
            }
            None => {} // a refused request costs nothing
        }
    }
}

/// This also runs when either side cuts a reply off.
impl Drop for Calls {
    fn drop(&mut self) {
        self.end();
    }
}

/// Hands each piece of a reply to the agent as soon as it arrives.
struct Relay {
    body: Incoming,
    call: Option<Call>,
    sender: Sender<Call>,
}

impl Body for Relay {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context,
    ) -> Poll<Option<hyper::Result<Frame<Bytes>>>> {
        let frame = ready!(Pin::new(&mut self.body).poll_frame(cx));
        if let (Some(Ok(frame)), Some(call)) = (&frame, &mut self.call)
            && let Some(data) = frame.data_ref()
        {
            call.reply.read(data);
        }
        Poll::Ready(frame)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

/// This runs when the reply ends, and also when either side cuts it off.
impl Drop for Relay {
    fn drop(&mut self) {
        if let Some(call) = self.call.take() {
            let _ = self.sender.send(call);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_login_goes_to_its_own_server() {
        let server = Uri::from_static("https://api.anthropic.com");
        for (path, login, to) in [
            (
                "/v1/messages?a=1",
                "x",
                "https://api.anthropic.com/v1/messages?a=1",
            ),
            (
                "/openai/responses",
                "eyJ",
                "https://chatgpt.com/backend-api/codex/responses",
            ),
            (
                "/openai/models?a=1",
                "sk-proj-x",
                "https://api.openai.com/v1/models?a=1",
            ),
        ] {
            let request = Request::builder()
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {login}"))
                .body(())
                .unwrap();
            let (uri, codex) =
                destination(server.clone(), &request.into_parts().0);
            assert_eq!(uri, to);
            assert_eq!(codex, path.starts_with(CODEX));
        }
    }
}
