//! Runs the real daily check with a made-up Claude Code and server.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::thread;

use rusqlite::Connection;

/// Sends its prompt as Claude Code does, escaped for JSON.
/// If a file named `extra` exists, it adds a word to the empty text.
const CLAUDE: &str = r#"#!/bin/sh
text=$(printf %s "$2" | sed 's/[\\"]/\\&/g' | awk '{printf "%s\\n", $0}')
[ -f extra ] && [ ${#2} -lt 100 ] && text="$text extra"
body="{\"messages\":[{\"role\":\"user\",\"content\":\"$text\"}]}"
exec curl -sf "$ANTHROPIC_BASE_URL/v1/messages" -d "$body"
"#;

/// Asks `tokens` per 1,000 bytes. It refuses every call if that is 0.
fn serve(server: TcpListener, tokens: Arc<AtomicI64>) {
    for stream in server.incoming() {
        let mut stream = BufReader::new(stream.unwrap());
        let mut length = 0;
        let mut line = String::new();
        while line != "\r\n" {
            line.clear();
            stream.read_line(&mut line).unwrap();
            let line = line.to_lowercase();
            if let Some(value) = line.strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        stream.read_exact(&mut body).unwrap();
        let rate = tokens.load(Ordering::SeqCst);
        let status = if rate == 0 { "400 No" } else { "200 OK" };
        let reply = format!(
            r#"{{"type":"message","id":"m","model":"claude",
            "usage":{{"input_tokens":{},"output_tokens":1}}}}"#,
            length as i64 * rate / 1000
        );
        write!(
            stream.get_mut(),
            "HTTP/1.1 {status}\r\nConnection: close\r\n\
             Content-Length: {}\r\n\r\n{reply}",
            reply.len()
        )
        .unwrap();
    }
}

fn run(folder: &Path, server: &str, command: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ai-observer"))
        .args([command, "--server", server])
        .arg("--db")
        .arg(folder.join("observer.db"))
        .arg("--logs")
        .arg(folder.join("logs"))
        .arg("--claude")
        .arg(folder.join("claude"))
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[test]
fn a_text_that_costs_more_than_yesterday_shows_a_warning() {
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("check");
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(folder.join("logs")).unwrap();
    let claude = folder.join("claude");
    fs::write(&claude, CLAUDE).unwrap();
    fs::set_permissions(&claude, PermissionsExt::from_mode(0o755)).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let tokens = Arc::new(AtomicI64::new(0));
    let rate = tokens.clone();
    thread::spawn(|| serve(listener, rate));
    let db = Connection::open(folder.join("observer.db")).unwrap();
    let a_day_passes = || {
        db.execute("UPDATE checks SET ts_ms = ts_ms - 86400000", [])
            .unwrap();
    };

    // A failed check saves nothing, so it is tried again later.
    let failed = run(&folder, &server, "check");
    assert!(!failed.status.success());
    assert!(text(&failed.stderr).contains("Claude Code failed"));

    tokens.store(1000, Ordering::SeqCst);
    fs::write(folder.join("extra"), "").unwrap();
    let extra = run(&folder, &server, "check");
    assert!(text(&extra.stderr).contains("added something else"));
    fs::rename(folder.join("extra"), folder.join("normal")).unwrap();

    let first = run(&folder, &server, "check");
    assert!(first.status.success(), "{}", text(&first.stderr));
    assert_eq!(text(&first.stdout).lines().count(), 1 + 3);
    assert_eq!(text(&first.stderr), "");

    // The same day, the texts are not sent again.
    tokens.store(1200, Ordering::SeqCst);
    let again = run(&folder, &server, "check");
    assert_eq!((again.stdout, again.stderr), (first.stdout, vec![]));

    // A change below 1% is ignored.
    a_day_passes();
    tokens.store(1005, Ordering::SeqCst);
    assert_eq!(text(&run(&folder, &server, "check").stderr), "");

    a_day_passes();
    tokens.store(1200, Ordering::SeqCst);
    let changed = run(&folder, &server, "check");
    assert_eq!(text(&changed.stdout).lines().count(), 1 + 3 * 3);
    // Every report shows it: 4 texts for each of the 3 models.
    let warnings = text(&run(&folder, &server, "week").stderr);
    assert_eq!(warnings.matches("Warning: since").count(), 12, "{warnings}");
}
