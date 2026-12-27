//! Sends the same texts once a day, to notice when a server counts them
//! differently.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use std::{env, fs, thread};

use chrono::Utc;
use hyper::Uri;
use rusqlite::{Connection, params};
use tokio::process::Command;
use tokio::time::timeout;

use crate::proxy::{self, CODEX};
use crate::store::Result;

/// The program that sends the texts.
pub enum Agent {
    Claude(PathBuf),
    Codex {
        program: PathBuf,
        /// Holds the login.
        home: PathBuf,
        /// Codex's own choice if this is empty.
        model: Option<String>,
    },
}

impl Agent {
    fn name(&self) -> &'static str {
        match self {
            Agent::Claude(_) => "Claude Code",
            Agent::Codex { .. } => "Codex",
        }
    }

    /// The names of the models to check. Codex uses only one, because a call
    /// costs more there.
    fn aliases(&self) -> &'static [&'static str] {
        match self {
            Agent::Claude(_) => &["haiku", "sonnet", "opus"],
            Agent::Codex { .. } => &["codex"],
        }
    }

    /// Sends the prompt to a proxy at `address`, with as little else as
    /// possible.
    fn command(
        &self,
        alias: &str,
        prompt: &str,
        address: SocketAddr,
        folder: &Path,
    ) -> Result<Command> {
        let (program, own) = match self {
            Agent::Claude(program) => (program, ["CLAUDE", "ANTHROPIC"]),
            Agent::Codex { program, .. } => (program, ["CODEX", "OPENAI"]),
        };
        let mut command = Command::new(program);
        // Settings from a surrounding session could bypass the proxy.
        for (name, _) in env::vars_os() {
            let name = name.to_string_lossy();
            if own.iter().any(|own| name.starts_with(own)) {
                command.env_remove(&*name);
            }
        }
        match self {
            Agent::Claude(_) => {
                command
                    .args(["-p", prompt, "--model", alias])
                    .args(["--system-prompt", SYSTEM, "--effort", "low"])
                    .args(["--tools", "", "--safe-mode"])
                    .args(["--strict-mcp-config", "--no-session-persistence"])
                    .env("ANTHROPIC_BASE_URL", format!("http://{address}"));
            }
            Agent::Codex { home, model, .. } => {
                // Codex takes this text only from a file.
                let system = folder.join("check.txt");
                fs::write(&system, SYSTEM)?;
                let server = format!("http://{address}{CODEX}");
                command
                    .args(["exec", "--ephemeral", "--ignore-user-config"])
                    .args(["--skip-git-repo-check", "--sandbox", "read-only"])
                    .args(["--effort", "low", "--no-subagents"]);
                for feature in ["apps", "plugins", "shell_tool"] {
                    command.args(["--disable", feature]);
                }
                for setting in [
                    format!("openai_base_url={server:?}"),
                    format!("model_instructions_file={system:?}"),
                    "web_search=\"disabled\"".into(),
                    "include_permissions_instructions=false".into(),
                    "include_apps_instructions=false".into(),
                    "include_environment_context=false".into(),
                    "skills.include_instructions=false".into(),
                ] {
                    command.args(["-c", &setting]);
                }
                if let Some(model) = model {
                    command.args(["--model", model]);
                }
                command.arg(prompt).env("CODEX_HOME", home);
            }
        }
        command
            // The settings can name the main proxy, which must not count this.
            .env("NO_PROXY", "*")
            .current_dir(folder)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        Ok(command)
    }
}

const SYSTEM: &str = "Reply briefly.";
pub const PROMPT: &str = "Ignore the sample text. Reply with only: OK\n---\n";

/// Never edit these texts, because then their history is worth nothing.
/// The first one is empty. It shows what the agent itself adds.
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
    agent: &Agent,
    folder: &Path,
    server: &Uri,
) -> Result<()> {
    let aliases = agent.aliases();
    let done = db.query_row(
        "SELECT EXISTS (SELECT 1 FROM checks
         WHERE alias = ? AND date(ts_ms / 1000, 'unixepoch', 'localtime')
             = date('now', 'localtime'))",
        [aliases[0]],
        |r| r.get(0),
    )?;
    if done {
        return Ok(());
    }
    let results: Vec<_> = thread::scope(|scope| {
        let threads: Vec<_> = aliases
            .iter()
            .map(|alias| {
                scope.spawn(move || {
                    check_model(agent, folder, server, alias)
                        .map_err(|e| format!("{alias}: {e}"))
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|t| t.join().unwrap_or_else(|_| Err("it crashed".into())))
            .collect()
    });

    let ts_ms = Utc::now().timestamp_millis();
    let tx = db.transaction()?;
    for (alias, samples) in aliases.iter().zip(results) {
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
    agent: &Agent,
    folder: &Path,
    server: &Uri,
    alias: &str,
) -> Result<Vec<Sample>> {
    let mut samples: Vec<Sample> = Vec::new();
    for (_, text) in TEXTS {
        let mut sample = send(agent, folder, server, alias, text)?;
        if let Some(fixed) = samples.first() {
            if sample.model != fixed.model {
                return Err("two different models answered".into());
            }
            sample.chars -= fixed.chars;
            sample.tokens -= fixed.tokens;
            // Otherwise the tokens are not only from this text.
            if sample.chars != text.chars().count() as i64 {
                let name = agent.name();
                return Err(format!("{name} added something else").into());
            }
        }
        samples.push(sample);
    }
    Ok(samples)
}

/// Sends one text, through a proxy of its own.
fn send(
    agent: &Agent,
    folder: &Path,
    server: &Uri,
    alias: &str,
    text: &str,
) -> Result<Sample> {
    let calls = proxy::record(server.clone(), async |address| {
        let name = agent.name();
        let prompt = format!("{PROMPT}{text}");
        let mut command = agent.command(alias, &prompt, address, folder)?;
        let output = timeout(Duration::from_secs(90), command.output())
            .await
            .map_err(|_| format!("{name} took longer than 90 seconds"))?
            .map_err(|e| format!("can't start {name}: {e}"))?;
        if !output.status.success() {
            let text = [output.stdout, output.stderr].concat();
            let text = String::from_utf8_lossy(&text);
            return Err(format!("{name} failed: {}", text.trim()).into());
        }
        Ok(())
    })?;
    let [mut call] = <[proxy::Call; 1]>::try_from(calls)
        .map_err(|calls| format!("expected 1 call, saw {}", calls.len()))?;
    call.reply.finish();
    if !call.reply.complete {
        return Err("the reply was cut off".into());
    }
    let sent = call.sent();
    let usage = call.reply.usage;
    Ok(Sample {
        model: call.reply.model,
        chars: sent.ok_or("the request could not be read")?.count.chars,
        tokens: usage.input + usage.cache_write + usage.cache_read,
    })
}

/// Finds Claude Code, or else the newest copy inside the Claude desktop app.
pub fn find_claude(home: &Path) -> Option<PathBuf> {
    installed(home, "claude").or_else(|| {
        let app = "Library/Application Support/Claude/claude-code";
        folders(&home.join(app))
            .flat_map(|version| folders(&version))
            .map(|build| build.join("claude.app/Contents/MacOS/claude"))
            .filter_map(|p| Some((p.metadata().ok()?.modified().ok()?, p)))
            .max()
            .map(|(_, p)| p)
    })
}

/// Finds Codex, or else the copy inside the ChatGPT app.
pub fn find_codex(home: &Path) -> Option<PathBuf> {
    installed(home, "codex").or_else(|| {
        let app = "/Applications/ChatGPT.app/Contents/Resources";
        let program = Path::new(app).join("codex-cli/bin/codex");
        program.is_file().then_some(program)
    })
}

/// macOS starts the daily check without the folder of Homebrew.
fn installed(home: &Path, name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH").unwrap_or_default();
    env::split_paths(&path)
        .chain([home.join(".local/bin"), "/opt/homebrew/bin".into()])
        .map(|folder| folder.join(name))
        .find(|p| p.is_file())
}

fn folders(folder: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries.map(|e| e.path())
}
