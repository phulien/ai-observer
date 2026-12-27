//! Runs the real proxy between a made-up agent and a made-up server.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread::{self, sleep};
use std::time::Duration;

use rusqlite::Connection;
use serde_json::{Value, json};

const PROMPT: &str = "private prompt";
const START: &str = r#"data: {"type":"message_start","message":{"id":"m1",
"model":"claude","usage":{"input_tokens":3,"cache_creation_input_tokens":20,
"cache_read_input_tokens":100,"output_tokens":1}}}"#;
const TEXT: &str = r#"data: {"type":"content_block_delta",
"delta":{"type":"text_delta","text":"private reply"}}"#;
const END: &str = r#"data: {"type":"message_delta",
"usage":{"output_tokens":42}}

data: {"type":"message_stop"}"#;

/// An empty chunk ends a reply.
const END_OF_REPLY: &str = "";

struct Proxy {
    folder: PathBuf,
    process: Child,
    address: String,
}

impl Proxy {
    fn start(name: &str, server: &TcpListener) -> Proxy {
        let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(folder.join("logs")).unwrap();
        // The same command as in the Makefile.
        let status = Command::new("openssl")
            .args(["req", "-x509", "-newkey", "rsa:2048", "-nodes"])
            .args(["-days", "3650", "-config"])
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/certificate.cnf"))
            .arg("-keyout")
            .arg(folder.join("certificate.key"))
            .arg("-out")
            .arg(folder.join("certificate.pem"))
            .stderr(Stdio::null())
            .status();
        assert!(status.unwrap().success());
        let server = format!("http://{}", server.local_addr().unwrap());
        let mut process = program(&folder, "serve")
            .args(["--port", "0", "--server", &server])
            .stdout(Stdio::piped())
            .stderr(File::create(folder.join("errors")).unwrap())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(process.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let address = line.trim().rsplit('/').next().unwrap().into();
        // As if it was always on.
        let db = Connection::open(folder.join("observer.db")).unwrap();
        db.execute("INSERT INTO runs VALUES (0, NULL)", []).unwrap();
        Proxy {
            folder,
            process,
            address,
        }
    }

    fn call(&self) -> TcpStream {
        self.send(json!({"messages": [{"role": "user", "content": PROMPT}]}))
    }

    fn send(&self, body: Value) -> TcpStream {
        let body = body.to_string();
        let mut stream = TcpStream::connect(&self.address).unwrap();
        write!(
            stream,
            "POST /v1/messages?beta=true HTTP/1.1\r\nHost: x\r\n\
             Authorization: Bearer private-login\r\nConnection: close\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        stream
    }

    fn signal(&self, name: &str) {
        let id = self.process.id().to_string();
        let status = Command::new("kill").args([name, &id]).status();
        assert!(status.unwrap().success());
    }

    /// Stops the proxy as `make stop` does, then prints a report.
    fn stop(&mut self, report: &str) -> String {
        assert!(self.process.try_wait().unwrap().is_none(), "it stopped");
        self.signal("-TERM");
        assert!(self.process.wait().unwrap().success());
        let output = program(&self.folder, report).output().unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    }
}

/// A failed test must not leave the proxy running.
impl Drop for Proxy {
    fn drop(&mut self) {
        let _ = self.process.kill();
    }
}

fn program(folder: &std::path::Path, command: &str) -> Command {
    let mut program = Command::new(env!("CARGO_BIN_EXE_ai-observer"));
    program.arg(command);
    program.arg("--db").arg(folder.join("observer.db"));
    program.arg("--logs").arg(folder.join("logs"));
    program.arg("--codex-home").arg(folder.join("codex"));
    program
}

/// Answers one request with the pieces it is given, then closes.
/// Returns the request.
fn answer(server: TcpListener, kind: &str, pieces: Receiver<String>) -> String {
    let (mut stream, _) = server.accept().unwrap();
    let mut request = Vec::new();
    while !request.ends_with(b"]}") {
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        request.push(byte[0]);
    }
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\n\
         Transfer-Encoding: chunked\r\n\r\n"
    )
    .unwrap();
    for piece in pieces {
        write!(stream, "{:x}\r\n{piece}\r\n", piece.len()).unwrap();
    }
    String::from_utf8(request).unwrap()
}

/// The made-up events are wrapped to fit the page. Real ones are on one line.
fn event(text: &str) -> String {
    text.replace(",\n", ",") + "\n\n"
}

fn words(line: &str) -> Vec<&str> {
    line.split_whitespace().collect()
}

#[test]
fn a_streamed_reply_passes_through_live_and_its_size_is_saved() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut proxy = Proxy::start("streamed", &server);
    let (send, pieces) = channel();
    let server = thread::spawn(|| answer(server, "text/event-stream", pieces));

    let mut agent = proxy.call();
    send.send(event(START)).unwrap();
    // The server sends the rest only after the agent got the first event.
    let mut reply = String::new();
    while !reply.contains("message_start") {
        let mut bytes = [0; 1000];
        let length = agent.read(&mut bytes).unwrap();
        assert!(length > 0, "the reply ended early: {reply}");
        reply += std::str::from_utf8(&bytes[..length]).unwrap();
    }
    send.send(event(TEXT)).unwrap();
    send.send(event(END)).unwrap();
    send.send(END_OF_REPLY.into()).unwrap();
    drop(send);
    let request = server.join().unwrap();
    agent.read_to_string(&mut reply).unwrap();
    assert!(reply.contains("private reply") && reply.contains("message_stop"));

    let request = request.to_lowercase();
    assert!(request.starts_with("post /v1/messages?beta=true http/1.1"));
    assert!(request.contains("authorization: bearer private-login"));
    assert!(request.contains(PROMPT));

    let calls = proxy.stop("calls");
    let call = words(calls.lines().nth(1).unwrap());
    assert_eq!(call[3..], ["claude", "23", "100", "42", "0", "proxy"]);
    for file in fs::read_dir(&proxy.folder).unwrap() {
        let path = file.unwrap().path();
        if path.is_file() {
            let bytes = fs::read(&path).unwrap();
            assert!(!bytes.windows(7).any(|w| w == b"private"));
        }
    }
}

#[test]
fn a_reply_in_one_piece_is_compared_with_the_log() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut proxy = Proxy::start("whole", &server);
    let mut message = json!({
        "type": "message", "id": "m1", "model": "claude",
        "content": [{"type": "text", "text": "hello"}],
        "usage": {"input_tokens": 6, "output_tokens": 2},
    });
    let (send, pieces) = channel();
    send.send(message.to_string()).unwrap();
    send.send(END_OF_REPLY.into()).unwrap();
    drop(send);
    let server = thread::spawn(|| answer(server, "application/json", pieces));
    proxy.call().read_to_string(&mut String::new()).unwrap();
    server.join().unwrap();

    let compared = proxy.stop("compare");
    let call = words(compared.lines().nth(1).unwrap());
    assert_eq!(
        call[3..],
        [
            "claude", "all", "4", "6", "1.50", "2", "2", "1.00", "0", "missing"
        ]
    );
    for (output, expected) in [(2, "same"), (3, "differs")] {
        message["usage"]["output_tokens"] = output.into();
        let line = json!({
            "type": "assistant",
            "timestamp": "2026-12-26T10:00:00Z",
            "message": message,
        });
        let log = format!("{line}\n");
        let name = format!("logs/{expected}.jsonl");
        fs::write(proxy.folder.join(name), log).unwrap();
        let output = program(&proxy.folder, "compare").output().unwrap().stdout;
        let output = String::from_utf8(output).unwrap();
        assert!(output.trim_end().ends_with(expected), "{output}");
    }
}

/// Claude Code sends the whole conversation only once.
#[test]
fn a_later_call_is_compared_with_what_it_adds() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut proxy = Proxy::start("later", &server);
    for (id, previous, cached, output) in [
        ("m1", None, 6, 2),
        ("m2", Some("m1"), 12, 1), // 12 - 6 - 2 = 4 are new
        ("m3", Some("not seen"), 20, 1),
    ] {
        let (send, pieces) = channel();
        let reply = json!({
            "type": "message", "id": id, "model": "claude",
            "content": [{"type": "text", "text": "hello"}],
            "usage": {"input_tokens": 0, "cache_read_input_tokens": cached,
                "output_tokens": output},
        });
        send.send(reply.to_string()).unwrap();
        send.send(END_OF_REPLY.into()).unwrap();
        drop(send);
        let server = server.try_clone().unwrap();
        let server =
            thread::spawn(|| answer(server, "application/json", pieces));
        let mut request = proxy.send(json!({
            "thread": {"previous_message_id": previous},
            "system": previous.map_or("", |_| "sent again"),
            "messages": [{"role": "user", "content": PROMPT}],
        }));
        request.read_to_string(&mut String::new()).unwrap();
        server.join().unwrap();
    }
    // Only the second call sends a known new part. All replies count.
    let rates = proxy.stop("rates");
    let rate = words(rates.lines().nth(1).unwrap());
    assert_eq!(
        rate[3..],
        ["claude", "3", "14", "4", "3.50", "15", "4", "3.75"]
    );
    let compared = program(&proxy.folder, "compare").output().unwrap();
    let compared = String::from_utf8(compared.stdout).unwrap();
    let mut calls: Vec<_> = compared
        .lines()
        .skip(1)
        .map(|l| words(l)[4..8].join(" "))
        .collect();
    calls.sort();
    assert_eq!(calls, ["all 4 6 1.50", "new 4 4 1.00", "new 4 ? ?"]);
}

#[test]
fn a_reply_that_is_cut_off_is_marked() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut proxy = Proxy::start("cut", &server);
    let (send, pieces) = channel();
    send.send(event(START)).unwrap();
    send.send(event(TEXT)).unwrap();
    drop(send);
    let server = thread::spawn(|| answer(server, "text/event-stream", pieces));
    let _ = proxy.call().read_to_string(&mut String::new());
    server.join().unwrap();
    let calls = proxy.stop("calls");
    assert!(calls.trim_end().ends_with("proxy, cut off"), "{calls}");
    let output = program(&proxy.folder, "compare").output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.trim_end().ends_with("missing, cut off"), "{text}");
    let warning = String::from_utf8(output.stderr).unwrap();
    assert!(warning.contains("cut off in the last hour: 1"), "{warning}");
}

/// This is how the desktop app reaches the proxy.
#[test]
fn an_encrypted_call_through_the_proxy_is_saved() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut proxy = Proxy::start("encrypted", &server);
    let (send, pieces) = channel();
    for piece in [event(START), event(TEXT), event(END)] {
        send.send(piece).unwrap();
    }
    send.send(END_OF_REPLY.into()).unwrap();
    drop(send);
    let server = thread::spawn(|| answer(server, "text/event-stream", pieces));
    let body = json!({"messages": [{"role": "user", "content": PROMPT}]});
    let output = Command::new("curl")
        .args(["--silent", "--show-error", "--max-time", "10"])
        .args(["--proxy", &format!("http://{}", proxy.address)])
        .arg("--cacert")
        .arg(proxy.folder.join("certificate.pem"))
        .args(["--data", &body.to_string()])
        .arg("https://api.anthropic.com/v1/messages")
        .output()
        .unwrap();
    let reply = String::from_utf8(output.stdout).unwrap();
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(reply.contains("private reply"), "{reply}{error}");
    assert!(server.join().unwrap().contains(PROMPT));

    let calls = proxy.stop("calls");
    let call = words(calls.lines().nth(1).unwrap());
    assert_eq!(call[3..], ["claude", "23", "100", "42", "0", "proxy"]);
}

/// Sends `request`, reads the head of the answer, then sends "ping" and
/// expects "pong" from the server.
fn ping(address: &str, server: TcpListener, request: &str, head: &str) {
    let head_from_server = head.to_string();
    let server = thread::spawn(move || {
        let (mut stream, _) = server.accept().unwrap();
        let mut request = Vec::new();
        while !head_from_server.is_empty() && !request.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        stream.write_all(head_from_server.as_bytes()).unwrap();
        let mut bytes = [0; 4];
        stream.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"ping");
        stream.write_all(b"pong").unwrap();
        String::from_utf8(request).unwrap().to_lowercase()
    });
    let mut agent = TcpStream::connect(address).unwrap();
    agent
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    agent.write_all(request.as_bytes()).unwrap();
    let mut answer = String::new();
    while !answer.ends_with("\r\n\r\n") {
        let mut byte = [0];
        agent.read_exact(&mut byte).unwrap();
        answer.push(byte[0] as char);
    }
    let status = if head.is_empty() { "200" } else { "101" };
    assert!(answer.contains(status), "{answer}");
    agent.write_all(b"ping").unwrap();
    let mut bytes = [0; 4];
    agent.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"pong");
    let request = server.join().unwrap();
    assert!(head.is_empty() || request.contains("upgrade: websocket"));
}

#[test]
fn other_connections_pass_through_unread() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = Proxy::start("other", &server);
    let to = server.local_addr().unwrap();
    let request = format!("CONNECT {to} HTTP/1.1\r\nHost: {to}\r\n\r\n");
    ping(&proxy.address, server, &request, "");
}

#[test]
fn a_websocket_passes_through() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = Proxy::start("websocket", &server);
    ping(
        &proxy.address,
        server,
        "GET /live HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\n\
         Upgrade: websocket\r\n\r\n",
        "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\n\
         Upgrade: websocket\r\n\r\n",
    );
}

#[test]
fn a_reply_that_cannot_be_read_is_reported() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut proxy = Proxy::start("unreadable", &server);
    let (send, pieces) = channel();
    send.send(event(r#"data: {"type":"new_format"}"#)).unwrap();
    send.send(END_OF_REPLY.into()).unwrap();
    drop(send);
    let server = thread::spawn(|| answer(server, "text/event-stream", pieces));
    proxy.call().read_to_string(&mut String::new()).unwrap();
    server.join().unwrap();
    proxy.stop("calls");
    let errors = fs::read_to_string(proxy.folder.join("errors")).unwrap();
    assert!(errors.contains("a call was not saved"), "{errors}");
}

#[test]
fn a_connection_that_closes_early_does_not_stop_the_proxy() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut proxy = Proxy::start("closed", &server);
    // While the proxy is paused, the connection waits and is then reset.
    proxy.signal("-STOP");
    let agent = TcpStream::connect(&proxy.address).unwrap();
    let agent = socket2::Socket::from(agent);
    agent.set_linger(Some(Duration::ZERO)).unwrap();
    drop(agent);
    proxy.signal("-CONT");
    sleep(Duration::from_millis(300));
    proxy.stop("calls"); // fails if the proxy stopped by itself
}

#[test]
fn traffic_goes_only_to_anthropic() {
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    for server in [
        "https://example.com",
        "http://api.anthropic.com",
        "https://api.anthropic.com.example.com",
        "http://127.0.0.1@example.com",
    ] {
        let output = program(&folder, "serve")
            .args(["--server", server])
            .output()
            .unwrap();
        assert!(!output.status.success(), "{server} was accepted");
    }
}

/// Reads the head of a request or an answer.
fn head(stream: &mut TcpStream) -> String {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    String::from_utf8(head).unwrap().to_lowercase()
}

/// A WebSocket message. An agent must mask it, here with zeros.
fn message(text: &Value, masked: bool) -> Vec<u8> {
    let text = text.to_string();
    let mask = u8::from(masked) << 7;
    let length = u16::try_from(text.len()).unwrap().to_be_bytes();
    let mut message = vec![0x81, 126 | mask, length[0], length[1]];
    if masked {
        message.extend([0; 4]);
    }
    message.extend(text.as_bytes());
    message
}

/// Codex sends all its calls through one WebSocket.
#[test]
fn calls_of_codex_are_saved() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut proxy = Proxy::start("codex", &server);
    let mut agent = TcpStream::connect(&proxy.address).unwrap();
    write!(
        agent,
        "GET /openai/responses HTTP/1.1\r\nHost: x\r\n\
         Authorization: Bearer private-login\r\n\
         Connection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Extensions: permessage-deflate\r\n\r\n"
    )
    .unwrap();
    let (mut server, _) = server.accept().unwrap();
    let request = head(&mut server);
    assert!(request.starts_with("get /openai/responses "), "{request}");
    assert!(request.contains("bearer private-login"), "{request}");
    // Otherwise the proxy could not read the messages.
    assert!(!request.contains("deflate"), "{request}");
    write!(
        server,
        "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\n\
         Upgrade: websocket\r\n\r\n"
    )
    .unwrap();
    assert!(head(&mut agent).contains("101"));

    let mut pass = |text: Value, from_agent: bool| {
        let message = message(&text, from_agent);
        let (from, to) = if from_agent {
            (&mut agent, &mut server)
        } else {
            (&mut server, &mut agent)
        };
        from.write_all(&message).unwrap();
        let mut received = vec![0; message.len()];
        to.read_exact(&mut received).unwrap();
        assert_eq!(received, message);
    };
    let input = json!([{"type": "message", "content": [
        {"type": "input_text", "text": PROMPT}]}]);
    // The first one only sends text ahead, and the second continues it.
    for (id, previous, generate, tokens) in [
        ("resp_0", None, Some(false), 0),
        ("resp_1", Some("resp_0"), None, 30),
        ("resp_2", Some("resp_1"), None, 37), // 37 - 30 - 5 = 2 are new
        ("resp_3", None, None, -1),
        ("resp_4", None, None, -1),
    ] {
        pass(
            json!({"type": "response.create", "input": input,
                "previous_response_id": previous, "generate": generate}),
            true,
        );
        if id == "resp_3" {
            // A refused request costs nothing.
            pass(json!({"type": "error", "status": 400}), false);
            continue;
        }
        let response = json!({"id": id, "model": "gpt"});
        pass(
            json!({"type": "response.created", "response": response}),
            false,
        );
        pass(
            json!({"type": "response.output_text.delta",
                "delta": "private reply"}),
            false,
        );
        if tokens < 0 {
            continue; // cut off
        }
        pass(
            json!({"type": "response.completed", "response": {"usage": {
                "input_tokens": tokens,
                "input_tokens_details": {"cached_tokens": 20},
                "output_tokens": 5,
                "output_tokens_details": {"reasoning_tokens": 3},
            }}}),
            false,
        );
    }
    let calls = proxy.stop("calls");
    let mut calls: Vec<_> = calls
        .lines()
        .skip(1)
        .map(|l| words(l)[3..].join(" "))
        .collect();
    calls.sort(); // some can have the same time
    assert_eq!(
        calls,
        [
            "gpt 0 0 0 0 proxy, cut off",
            "gpt 10 20 5 3 proxy",
            "gpt 17 20 5 3 proxy",
        ]
    );
    let compared = program(&proxy.folder, "compare").output().unwrap();
    let compared = String::from_utf8(compared.stdout).unwrap();
    let mut sent: Vec<_> = compared
        .lines()
        .skip(1)
        .map(|l| words(l)[4..7].join(" "))
        .collect();
    sent.sort();
    assert_eq!(sent, ["all 2 0", "all 4 30", "new 2 2"]);
    for file in ["observer.db", "observer.db-wal", "errors"] {
        let bytes = fs::read(proxy.folder.join(file)).unwrap_or_default();
        assert!(!bytes.windows(7).any(|w| w == b"private"), "{file}");
    }
}

/// Codex does this if it can't open a WebSocket.
#[test]
fn a_call_of_codex_without_a_websocket_is_saved() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut proxy = Proxy::start("codex-post", &server);
    let (send, pieces) = channel();
    for text in [
        r#"data: {"type":"response.created",
"response":{"id":"resp_1","model":"gpt"}}"#,
        r#"data: {"type":"response.completed","response":{"usage":
{"input_tokens":8,"output_tokens":2}}}"#,
    ] {
        send.send(text.replace('\n', "") + "\n\n").unwrap();
    }
    send.send(END_OF_REPLY.into()).unwrap();
    drop(send);
    let server = thread::spawn(|| answer(server, "text/event-stream", pieces));
    let mut agent = TcpStream::connect(&proxy.address).unwrap();
    let body = json!({"input": []}).to_string();
    write!(
        agent,
        "POST /openai/responses HTTP/1.1\r\nHost: x\r\n\
         Connection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    agent.read_to_string(&mut String::new()).unwrap();
    assert!(
        server
            .join()
            .unwrap()
            .starts_with("POST /openai/responses ")
    );
    let calls = proxy.stop("calls");
    let call = words(calls.lines().nth(1).unwrap());
    assert_eq!(call[3..], ["gpt", "8", "0", "2", "0", "proxy"]);
}
