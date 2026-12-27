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

/// Does the same as Codex. It gets its server from a setting.
const CODEX: &str = r#"#!/bin/sh
for text; do :; done
server=$(printf '%s\n' "$@" | sed -n 's/^openai_base_url="\(.*\)"$/\1/p')
text=$(printf %s "$text" | sed 's/[\\"]/\\&/g' | awk '{printf "%s\\n", $0}')
body="{\"input\":[{\"content\":\"$text\"}]}"
exec curl -sf "$server/responses" -d "$body"
"#;

/// Asks `tokens` per 1,000 bytes. It refuses every call if that is 0.
fn serve(server: TcpListener, tokens: Arc<AtomicI64>) {
    for stream in server.incoming() {
        let mut stream = BufReader::new(stream.unwrap());
        let mut length = 0;
        let mut line = String::new();
        stream.read_line(&mut line).unwrap();
        let codex = line.starts_with("POST /openai/responses ");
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
        let usage = format!(
            r#""usage":{{"input_tokens":{},"output_tokens":1}}"#,
            length as i64 * rate / 1000
        );
        let (kind, reply) = if codex {
            let start = r#"{"type":"response.created","response":
                {"id":"resp_1","model":"gpt"}}"#
                .replace('\n', "");
            let end = r#"{"type":"response.completed","response":"#;
            let events = format!("data: {start}\n\ndata: {end}{{{usage}}}}}\n");
            ("text/event-stream", events)
        } else {
            let start = r#"{"type":"message","id":"m","model":"claude","#;
            ("application/json", format!("{start}{usage}}}"))
        };
        write!(
            stream.get_mut(),
            "HTTP/1.1 {status}\r\nConnection: close\r\n\
             Content-Type: {kind}\r\nContent-Length: {}\r\n\r\n{reply}",
            reply.len()
        )
        .unwrap();
    }
}

fn run(folder: &Path, server: &str, command: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_token-recount"))
        .args([command, "--server", server])
        .arg("--db")
        .arg(folder.join("numbers.db"))
        .arg("--logs")
        .arg(folder.join("logs"))
        .arg("--claude")
        .arg(folder.join("claude"))
        .arg("--codex-home")
        .arg(folder.join("codex-home"))
        .arg("--codex")
        .arg(folder.join("codex"))
        .output()
        .unwrap()
}

fn install(folder: &Path, name: &str, script: &str) {
    let file = folder.join(name);
    fs::write(&file, script).unwrap();
    fs::set_permissions(&file, PermissionsExt::from_mode(0o755)).unwrap();
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[test]
fn a_text_that_costs_more_than_yesterday_shows_a_warning() {
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("check");
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(folder.join("logs")).unwrap();
    install(&folder, "claude", CLAUDE);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let tokens = Arc::new(AtomicI64::new(0));
    let rate = tokens.clone();
    thread::spawn(|| serve(listener, rate));
    let db = Connection::open(folder.join("numbers.db")).unwrap();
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

#[test]
fn codex_is_checked_apart_from_claude() {
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("check-codex");
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(folder.join("logs")).unwrap();
    fs::create_dir_all(folder.join("codex-home")).unwrap();
    install(&folder, "claude", CLAUDE);
    install(&folder, "codex", "#!/bin/sh\nexit 1\n");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(|| serve(listener, Arc::new(AtomicI64::new(1000))));

    // If Codex fails, the check of Claude still counts.
    let failed = run(&folder, &server, "check");
    assert!(text(&failed.stderr).contains("Codex failed"));
    let rates = text(&run(&folder, &server, "rates").stdout);
    assert_eq!(rates.matches("claude").count(), 3, "{rates}");

    install(&folder, "codex", CODEX);
    let both = run(&folder, &server, "check");
    assert!(both.status.success(), "{}", text(&both.stderr));
    let rates = text(&both.stdout);
    assert_eq!(rates.matches("claude").count(), 3, "{rates}");
    assert_eq!(rates.matches("gpt").count(), 1, "{rates}");
}
