//! Sends the same texts once a day, to notice when Claude counts them
//! differently.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use std::{env, fs, thread};

use chrono::Utc;
use hyper::Uri;
use rusqlite::{Connection, params};
use tokio::process::Command;
use tokio::time::timeout;

use crate::store::Result;
use crate::{measure, proxy};

const MODELS: [&str; 3] = ["haiku", "sonnet", "opus"];
pub const PROMPT: &str = "Ignore the sample text. Reply with only: OK\n---\n";

/// Never edit these texts, because then their history is worth nothing.
/// The first one is empty. It shows what Claude Code itself adds.
const TEXTS: [(&str, &str); 4] = [
    ("fixed part", ""),
    ("english", include_str!("texts/english.txt")),
    ("code", include_str!("texts/code.txt")),
    ("vietnamese", include_str!("texts/vietnamese.txt")),
];

struct Sample {
    model: Option<String>,
    chars: i64,
    tokens: i64,
}

/// Checks every model, unless that already happened today.
/// It saves nothing if one of the calls fails.
pub fn run(
    db: &mut Connection,
    claude: &Path,
    folder: &Path,
    server: &Uri,
) -> Result<()> {
    let done = db.query_row(
        "SELECT EXISTS (SELECT 1 FROM checks
         WHERE date(ts_ms / 1000, 'unixepoch', 'localtime')
             = date('now', 'localtime'))",
        [],
        |r| r.get(0),
    )?;
    if done {
        return Ok(());
    }
    let results = thread::scope(|scope| {
        MODELS
            .map(|alias| {
                scope.spawn(move || {
                    check_model(claude, folder, server, alias)
                        .map_err(|e| format!("{alias}: {e}"))
                })
            })
            .map(|t| t.join().unwrap_or_else(|_| Err("it crashed".into())))
    });

    let ts_ms = Utc::now().timestamp_millis();
    let tx = db.transaction()?;
    for (alias, samples) in MODELS.iter().zip(results) {
        for ((text, _), sample) in TEXTS.iter().zip(samples?) {
            tx.execute(
                "INSERT INTO checks VALUES (?, ?, ?, ?, ?, ?)",
                params![
                    ts_ms,
                    alias,
                    sample.model,
                    text,
                    sample.chars,
                    sample.tokens
                ],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn check_model(
    claude: &Path,
    folder: &Path,
    server: &Uri,
    alias: &str,
) -> Result<Vec<Sample>> {
    let mut samples: Vec<Sample> = Vec::new();
    for (_, text) in TEXTS {
        let mut sample = send(claude, folder, server, alias, text)?;
        if let Some(fixed) = samples.first() {
            if sample.model != fixed.model {
                return Err("two different models answered".into());
            }
            sample.chars -= fixed.chars;
            sample.tokens -= fixed.tokens;
            // Otherwise the tokens are not only from this text.
            if sample.chars != text.chars().count() as i64 {
                return Err("Claude Code added something else".into());
            }
        }
        samples.push(sample);
    }
    Ok(samples)
}

/// Sends one text with Claude Code, through a proxy of its own.
fn send(
    claude: &Path,
    folder: &Path,
    server: &Uri,
    alias: &str,
    text: &str,
) -> Result<Sample> {
    let calls = proxy::record(server.clone(), async |address| {
        let mut command = Command::new(claude);
        // Settings from a surrounding session could bypass the proxy.
        for (name, _) in env::vars_os() {
            let name = name.to_string_lossy();
            if name.starts_with("CLAUDE") || name.starts_with("ANTHROPIC") {
                command.env_remove(&*name);
            }
        }
        command
            .args(["-p", &format!("{PROMPT}{text}"), "--model", alias])
            .args(["--system-prompt", "Reply briefly.", "--effort", "low"])
            .args(["--tools", "", "--safe-mode", "--strict-mcp-config"])
            .arg("--no-session-persistence")
            .env("ANTHROPIC_BASE_URL", format!("http://{address}"))
            // The settings can name the main proxy, which must not count this.
            .env("NO_PROXY", "*")
            .current_dir(folder)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let output = timeout(Duration::from_secs(90), command.output())
            .await
            .map_err(|_| "Claude Code took longer than 90 seconds")?
            .map_err(|e| format!("can't start {}: {e}", claude.display()))?;
        if !output.status.success() {
            let text = [output.stdout, output.stderr].concat();
            let text = String::from_utf8_lossy(&text);
            return Err(format!("Claude Code failed: {}", text.trim()).into());
        }
        Ok(())
    })?;
    let [mut call] = <[proxy::Call; 1]>::try_from(calls)
        .map_err(|calls| format!("expected 1 call, saw {}", calls.len()))?;
    call.reply.finish();
    if !call.reply.complete {
        return Err("the reply was cut off".into());
    }
    let sent = measure::request(&call.request);
    let usage = call.reply.usage;
    Ok(Sample {
        model: call.reply.model,
        chars: sent.ok_or("the request could not be read")?.count.chars,
        tokens: usage.input + usage.cache_write + usage.cache_read,
    })
}

/// Finds Claude Code, or else the newest copy inside the Claude desktop app.
pub fn find_claude(home: &Path) -> Option<PathBuf> {
    let path = env::var_os("PATH").unwrap_or_default();
    let installed = env::split_paths(&path)
        .map(|folder| folder.join("claude"))
        .chain([home.join(".local/bin/claude")])
        .find(|p| p.is_file());
    installed.or_else(|| {
        let app = "Library/Application Support/Claude/claude-code";
        folders(&home.join(app))
            .flat_map(|version| folders(&version))
            .map(|build| build.join("claude.app/Contents/MacOS/claude"))
            .filter_map(|p| Some((p.metadata().ok()?.modified().ok()?, p)))
            .max()
            .map(|(_, p)| p)
    })
}

fn folders(folder: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries.map(|e| e.path())
}
