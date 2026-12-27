//! Passes Claude's traffic through unchanged and saves how big each call was.
//! It never saves the login, the prompts or the replies.
//!
//! Claude Code can use it in two ways: as the server (`ANTHROPIC_BASE_URL`),
//! or as a network proxy (`HTTPS_PROXY`). The second way also works for the
//! desktop app, but needs a certificate that Claude Code trusts.

use std::error::Error;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::mpsc::{self, Sender};
use std::task::{Context, Poll, ready};
use std::thread;
use std::time::Duration;

use chrono::Utc;
use http_body_util::{BodyExt, Either, Full};
use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::header::{self, HeaderMap, HeaderValue};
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
use tokio::io::{AsyncRead, AsyncWrite, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::{Builder, Runtime};
use tokio::signal::unix::{SignalKind, signal};
use tokio_rustls::TlsAcceptor;

use crate::measure::{self, Reply};
use crate::store::{self, Result};

/// The only server whose connections the proxy reads.
const ANTHROPIC: &str = "api.anthropic.com:443";

/// The login passes through, so it must never go anywhere else.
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

async fn forward(
    mut request: Request<Incoming>,
    proxy: Proxy,
) -> hyper::Result<Answer> {
    let agent = hyper::upgrade::on(&mut request);
    let (mut head, body) = request.into_parts();
    let body = body.collect().await?.to_bytes();
    let is_call =
        head.method == Method::POST && head.uri.path() == "/v1/messages";

    let mut to = proxy.server.into_parts();
    to.path_and_query = head.uri.into_parts().path_and_query;
    head.uri = Uri::from_parts(to).unwrap_or_default();
    // A WebSocket, for example.
    let upgrade = head.headers.get(header::UPGRADE).cloned();
    remove_connection_headers(&mut head.headers);
    if let Some(protocol) = upgrade {
        ask_for_upgrade(&mut head.headers, protocol);
    }
    head.headers.remove(header::HOST);
    head.headers.remove(header::CONTENT_LENGTH);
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
                join(agent, TokioIo::new(server)).await;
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
    let call = is_call.then(|| Call {
        ts_ms: Utc::now().timestamp_millis(),
        request: body,
        reply: Reply::new(streamed),
    });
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
    pub request: Bytes,
    pub reply: Reply,
}

impl Call {
    fn save(mut self, db: &Connection) -> Result<()> {
        let received = self.reply.finish();
        let sent = measure::request(&self.request);
        store::add_observed(db, self.ts_ms, &self.reply, sent, &received)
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
