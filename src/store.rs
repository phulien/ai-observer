//! The database: numbers about each call, from the agents' logs and the proxy.

use std::collections::HashMap;
use std::error::Error;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params,
};
use serde::Deserialize;

use crate::measure::{Count, Reply, Sent, Usage};

pub type Result<T> = std::result::Result<T, Box<dyn Error>>;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS calls (
    message_id TEXT PRIMARY KEY,
    -- milliseconds since 1970, start of the reply
    ts_ms INTEGER NOT NULL,
    agent TEXT NOT NULL,
    model TEXT,
    app TEXT,
    session TEXT,
    project TEXT,
    subagent INTEGER NOT NULL,
    -- neither read from nor written to the cache
    log_input INTEGER NOT NULL,
    log_cache_write INTEGER NOT NULL,
    log_cache_read INTEGER NOT NULL,
    -- includes thinking
    log_output INTEGER NOT NULL,
    log_thinking INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS calls_ts ON calls(ts_ms);
CREATE TABLE IF NOT EXISTS files (
    path TEXT PRIMARY KEY,
    -- bytes already read, up to the first unreadable line
    offset INTEGER NOT NULL,
    -- lines after that which should hold a call but could not be read
    unreadable INTEGER NOT NULL
);
-- calls that went through the proxy
CREATE TABLE IF NOT EXISTS observed (
    message_id TEXT PRIMARY KEY,
    ts_ms INTEGER NOT NULL,
    model TEXT,
    -- 0 if the reply was cut off
    complete INTEGER NOT NULL,
    -- the server's numbers
    input INTEGER NOT NULL,
    cache_write INTEGER NOT NULL,
    cache_read INTEGER NOT NULL,
    output INTEGER NOT NULL,
    thinking INTEGER NOT NULL,
    -- our own count, empty if the request could not be read
    sent_chars INTEGER,
    sent_tokens INTEGER,
    received_chars INTEGER NOT NULL,
    received_tokens INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS observed_ts ON observed(ts_ms);
-- for each of those calls, the one it continues, or empty if it holds the
-- whole conversation
CREATE TABLE IF NOT EXISTS threads (
    message_id TEXT PRIMARY KEY,
    previous TEXT
);
-- how many tokens the same texts cost, checked once a day
CREATE TABLE IF NOT EXISTS checks (
    ts_ms INTEGER NOT NULL,
    -- the name we ask for, such as 'haiku', and the model that answered
    alias TEXT NOT NULL,
    model TEXT,
    text TEXT NOT NULL,
    -- without the fixed part, which is what Claude Code itself adds
    chars INTEGER NOT NULL,
    tokens INTEGER NOT NULL,
    PRIMARY KEY (ts_ms, alias, text)
);
-- the checks where a text costs more or fewer tokens than before
-- Compares only checks that sent the same amount of text. The fixed part
-- can move by a token or so, because it holds the date.
CREATE TEMP VIEW changed AS
SELECT * FROM (SELECT *, LAG(tokens) OVER earlier AS tokens_before,
                   LAG(model) OVER earlier AS model_before
               FROM checks WINDOW earlier AS
                   (PARTITION BY alias, text, chars ORDER BY ts_ms))
WHERE ABS(tokens - tokens_before) * 100 > tokens_before;
-- when token-recount was on
CREATE TABLE IF NOT EXISTS runs (
    start_ms INTEGER PRIMARY KEY,
    -- empty while it is still on
    stop_ms INTEGER
);
-- Nothing older counts. It is the first start, or else the last reset.
CREATE TEMP VIEW since AS SELECT MIN(start_ms) AS since_ms FROM runs;
-- The calls that the proxy saw. A call sends the whole conversation (`all`) or
-- continues another call and sends only what is `new`. The server counts the
-- whole conversation, so `added_tokens` takes away the previous call and its
-- reply. It is empty if those are not known.
-- These are subqueries, because SQLite can't use its indexes for a joined view.
CREATE TEMP VIEW matched AS
SELECT o.*,
    (SELECT IIF(previous IS NULL, 'all', 'new') FROM threads AS t
     WHERE t.message_id = o.message_id) AS part,
    (SELECT o.input + o.cache_write + o.cache_read - p.input
         - p.cache_write - p.cache_read - p.output AS added
     FROM threads AS t JOIN observed AS p ON p.message_id = t.previous
     WHERE t.message_id = o.message_id AND p.complete AND added > 0)
        AS added_tokens
FROM observed AS o;
-- The server's numbers if the proxy saw the call, otherwise the log's.
-- The plus signs make SQLite start at the time that a query asks for, not at
-- the first call that counts.
CREATE TEMP VIEW totals AS
SELECT l.ts_ms, l.agent, COALESCE(l.model, o.model) AS model,
    session, project, complete,
    o.message_id IS NOT NULL AS verified,
    COALESCE(input + cache_write, log_input + log_cache_write) AS new,
    COALESCE(cache_read, log_cache_read) AS cached,
    COALESCE(output, log_output) AS response,
    COALESCE(thinking, log_thinking) AS thinking,
    sent_chars, added_tokens, received_chars
FROM calls AS l LEFT JOIN matched AS o USING (message_id)
WHERE +l.ts_ms >= (SELECT since_ms FROM since)
UNION ALL
SELECT ts_ms, IIF(message_id LIKE 'resp%', 'codex', 'claude'), model,
    NULL, NULL, complete, 1,
    input + cache_write, cache_read, output, thinking,
    sent_chars, added_tokens, received_chars
FROM matched WHERE message_id NOT IN (SELECT message_id FROM calls)
    AND +ts_ms >= (SELECT since_ms FROM since);
";

/// The text that was sent and received, in characters by our own count, and
/// the server's tokens for it. A call that sends the whole conversation is
/// left out of the sent text. It would count the same text again, and its
/// tokens include earlier thinking, which we can't see.
pub const TEXT: &str = "
    SUM(sent_chars) FILTER (WHERE added_tokens > 0) AS sent_chars,
    SUM(added_tokens) FILTER (WHERE sent_chars > 0) AS sent_tokens,
    SUM(received_chars) FILTER (WHERE complete) AS received_chars,
    SUM(response - thinking) FILTER (WHERE complete) AS received_tokens
";

// Leaves out what an agent logged while token-recount was off.
// Claude logs one call on several lines.
// Keep the fullest numbers and never add them together.
const ADD_CALL: &str = "
INSERT INTO calls
SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13
WHERE EXISTS (SELECT 1 FROM runs
              WHERE start_ms <= ?2 AND (stop_ms IS NULL OR stop_ms > ?2))
ON CONFLICT(message_id) DO UPDATE SET
    ts_ms = MIN(ts_ms, excluded.ts_ms),
    log_input = excluded.log_input,
    log_cache_write = excluded.log_cache_write,
    log_cache_read = excluded.log_cache_read,
    log_output = excluded.log_output,
    log_thinking = excluded.log_thinking
WHERE excluded.log_input + excluded.log_cache_write
    + excluded.log_cache_read + excluded.log_output
    > log_input + log_cache_write + log_cache_read + log_output
";

#[derive(Deserialize)]
struct Kind {
    #[serde(rename = "type")]
    kind: Option<String>,
}

/// A line in Claude's log that holds a call.
#[derive(Deserialize)]
struct ClaudeLine {
    timestamp: String,
    message: Message,
    entrypoint: Option<String>,
    #[serde(rename = "sessionId")]
    session: Option<String>,
    cwd: Option<String>,
    #[serde(rename = "isSidechain")]
    subagent: Option<bool>,
}

#[derive(Deserialize)]
struct Message {
    id: String,
    model: Option<String>,
    usage: ClaudeUsage,
}

#[derive(Deserialize)]
struct ClaudeUsage {
    input_tokens: i64,
    output_tokens: i64,
    cache_creation_input_tokens: Option<i64>,
    cache_read_input_tokens: Option<i64>,
    output_tokens_details: Option<OutputDetails>,
}

#[derive(Deserialize)]
struct OutputDetails {
    thinking_tokens: Option<i64>,
}

/// A line in Codex's log.
#[derive(Deserialize)]
struct CodexLine<T> {
    timestamp: String,
    payload: T,
}

/// Codex logs this once for each call.
#[derive(Deserialize)]
struct CodexCall {
    response_id: String,
    session_id: Option<String>,
    /// Differs from the session in a subagent.
    thread_id: Option<String>,
    model: Option<String>,
    usage: CodexUsage,
}

#[derive(Deserialize)]
struct CodexUsage {
    input_tokens: i64,
    cached_input_tokens: i64,
    cache_write_input_tokens: Option<i64>,
    output_tokens: i64,
    reasoning_output_tokens: i64,
}

/// The first line of Codex's log.
#[derive(Default, Deserialize)]
struct CodexSession {
    cwd: Option<String>,
    originator: Option<String>,
}

/// A call as an agent logged it.
struct Logged {
    id: String,
    ts_ms: i64,
    agent: &'static str,
    model: Option<String>,
    app: Option<String>,
    session: Option<String>,
    project: Option<String>,
    subagent: bool,
    usage: Usage,
}

/// Opens the database, creating it so that only this user can read it.
pub fn open(path: &Path) -> Result<Connection> {
    if let Some(folder) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)?;
    }
    OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?;
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(15))?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    db.execute_batch(SCHEMA)?;
    Ok(db)
}

/// Starts to count, unless it already does.
pub fn start(db: &Connection) -> Result<()> {
    db.execute(
        "INSERT INTO runs SELECT ?, NULL
         WHERE NOT EXISTS (SELECT 1 FROM runs WHERE stop_ms IS NULL)",
        [Utc::now().timestamp_millis()],
    )?;
    Ok(())
}

/// Stops counting.
pub fn stop(db: &Connection) -> Result<()> {
    db.execute(
        "UPDATE runs SET stop_ms = ? WHERE stop_ms IS NULL",
        [Utc::now().timestamp_millis()],
    )?;
    Ok(())
}

/// Counts only from now on. The older calls stay in the database, so that a
/// wrong click destroys nothing.
pub fn reset(db: &mut Connection) -> Result<()> {
    let tx = db.transaction()?;
    tx.execute("DELETE FROM runs WHERE stop_ms IS NOT NULL", [])?;
    let now = Utc::now().timestamp_millis();
    tx.execute("UPDATE runs SET start_ms = ?", [now])?;
    Ok(tx.commit()?)
}

/// Adds a call that went through the proxy.
pub fn add_observed(
    db: &Connection,
    ts_ms: i64,
    reply: &Reply,
    sent: Option<Sent>,
    received: &Count,
) -> Result<()> {
    let id = reply.id.as_ref().ok_or("the reply has no message ID")?;
    let usage = &reply.usage;
    db.prepare_cached(
        "INSERT OR REPLACE INTO observed
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )?
    .execute(params![
        id,
        ts_ms,
        reply.model,
        reply.complete,
        usage.input,
        usage.cache_write,
        usage.cache_read,
        usage.output,
        usage.thinking,
        sent.as_ref().map(|s| s.count.chars),
        sent.as_ref().map(|s| s.count.tokens),
        received.chars,
        received.tokens,
    ])?;
    if let Some(sent) = sent {
        db.prepare_cached("INSERT OR REPLACE INTO threads VALUES (?, ?)")?
            .execute(params![id, sent.previous])?;
    }
    Ok(())
}

/// Finds the logs of the agents, skipping folders that do not exist yet.
pub fn find_logs(folders: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut logs = Vec::new();
    for folder in folders {
        unless_deleted(add_logs(folder, &mut logs))
            .map_err(|e| format!("can't read {}: {e}", folder.display()))?;
    }
    Ok(logs)
}

fn add_logs(folder: &Path, logs: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            unless_deleted(add_logs(&path, logs))?;
        } else if path.extension().is_some_and(|x| x == "jsonl") {
            logs.push(path);
        }
    }
    Ok(())
}

/// An agent can delete a log or a folder at any time.
fn unless_deleted<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
}

/// Reads whatever the agents have logged since the last time. Returns how many
/// times that added a call or changed its numbers.
/// Skips logs that still have the size in `sizes`, and updates it.
pub fn sync(
    db: &mut Connection,
    logs: &[PathBuf],
    sizes: &mut HashMap<PathBuf, u64>,
) -> Result<usize> {
    let mut grown = Vec::new();
    for path in logs {
        if let Some(log) = unless_deleted(fs::metadata(path))?
            && sizes.insert(path.clone(), log.len()) != Some(log.len())
        {
            grown.push((log.created()?, path));
        }
    }
    if grown.is_empty() {
        return Ok(0);
    }
    // Oldest first: a continued session can copy earlier calls,
    // and the original should own them.
    grown.sort();

    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut changes = 0;
    for (_, path) in grown {
        if let Some(file) = unless_deleted(File::open(path))? {
            changes += read_log(&tx, path, file)?;
        }
    }
    tx.commit()?;
    Ok(changes)
}

/// Lines that should hold a call but could not be read.
/// Totals are too low if this is not zero.
pub fn unreadable(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "SELECT COALESCE(SUM(unreadable), 0) FROM files",
        [],
        |r| r.get(0),
    )?)
}

/// Returns how many times it added a call or changed its numbers.
fn read_log(tx: &Transaction, path: &Path, mut file: File) -> Result<usize> {
    let name = path.to_string_lossy();
    let done: i64 = tx
        .prepare_cached("SELECT offset FROM files WHERE path = ?")?
        .query_row([&name], |r| r.get(0))
        .optional()?
        .unwrap_or(0);
    let size = i64::try_from(file.metadata()?.len())?;
    if size == done {
        return Ok(0);
    }
    // A smaller file was rewritten, so read it all again.
    // Calls already stored are not counted twice.
    let mut offset = if size < done { 0 } else { done };
    file.seek(SeekFrom::Start(offset.try_into()?))?;

    let mut reader = BufReader::with_capacity(1 << 20, file);
    let mut line = Vec::new();
    let (mut changes, mut unreadable) = (0, 0);
    let mut about = None;
    loop {
        line.clear();
        let length = reader.read_until(b'\n', &mut line)?;
        if line.last() != Some(&b'\n') {
            break; // the end, or a line still being written
        }
        match parse(&line) {
            Ok(Some(mut call)) => {
                if call.agent == "codex" {
                    let about = about.get_or_insert_with(|| session(path));
                    call.app.clone_from(&about.originator);
                    call.project.clone_from(&about.cwd);
                }
                changes += add_call(tx, &call)?;
            }
            Ok(None) => {}
            Err(_) => unreadable += 1,
        }
        // Stay in front of an unreadable line, so that a later version
        // of this program can try it again.
        if unreadable == 0 {
            offset += i64::try_from(length)?;
        }
    }
    tx.prepare_cached("INSERT OR REPLACE INTO files VALUES (?, ?, ?)")?
        .execute(params![name, offset, unreadable])?;
    Ok(changes)
}

/// Reads the first line of Codex's log, which describes the whole session.
/// The numbers count even if it can't be read.
fn session(path: &Path) -> CodexSession {
    let read = || -> Result<CodexSession> {
        let mut line = String::new();
        BufReader::new(File::open(path)?).read_line(&mut line)?;
        let line: CodexLine<CodexSession> = serde_json::from_str(&line)?;
        Ok(line.payload)
    };
    read().unwrap_or_default()
}

/// Reads a call. `None` means the line is something else.
fn parse(line: &[u8]) -> Result<Option<Logged>> {
    let text = std::str::from_utf8(line)?;
    if !text.contains("\"assistant\"")
        && !text.contains("\"token_usage_record\"")
    {
        return Ok(None);
    }
    match serde_json::from_str::<Kind>(text)?.kind.as_deref() {
        Some("assistant") => parse_claude(text),
        Some("token_usage_record") => parse_codex(text).map(Some),
        _ => Ok(None),
    }
}

fn parse_claude(text: &str) -> Result<Option<Logged>> {
    let line: ClaudeLine = serde_json::from_str(text)?;
    if line.message.model.as_deref() == Some("<synthetic>") {
        return Ok(None); // written by the app itself, nothing was sent
    }
    let usage = line.message.usage;
    let thinking = usage.output_tokens_details.and_then(|d| d.thinking_tokens);
    Ok(Some(Logged {
        id: line.message.id,
        ts_ms: milliseconds(&line.timestamp)?,
        agent: "claude",
        model: line.message.model,
        app: line.entrypoint,
        session: line.session,
        project: line.cwd,
        subagent: line.subagent.unwrap_or(false),
        usage: Usage {
            input: usage.input_tokens,
            cache_write: usage.cache_creation_input_tokens.unwrap_or(0),
            cache_read: usage.cache_read_input_tokens.unwrap_or(0),
            output: usage.output_tokens,
            thinking: thinking.unwrap_or(0),
        },
    }))
}

fn parse_codex(text: &str) -> Result<Logged> {
    let line: CodexLine<CodexCall> = serde_json::from_str(text)?;
    let call = line.payload;
    Ok(Logged {
        id: call.response_id,
        ts_ms: milliseconds(&line.timestamp)?,
        agent: "codex",
        model: call.model,
        app: None,
        project: None,
        subagent: call.thread_id != call.session_id,
        session: call.session_id,
        usage: Usage {
            input: call.usage.input_tokens,
            cache_write: call.usage.cache_write_input_tokens.unwrap_or(0),
            cache_read: call.usage.cached_input_tokens,
            output: call.usage.output_tokens,
            thinking: call.usage.reasoning_output_tokens,
        }
        .without_cache_in_input(),
    })
}

fn milliseconds(time: &str) -> Result<i64> {
    Ok(DateTime::parse_from_rfc3339(time)?.timestamp_millis())
}

/// Returns 0 if the call was already there with the same numbers, or if it
/// does not count.
fn add_call(tx: &Transaction, call: &Logged) -> Result<usize> {
    Ok(tx.prepare_cached(ADD_CALL)?.execute(params![
        call.id,
        call.ts_ms,
        call.agent,
        call.model,
        call.app,
        call.session,
        call.project,
        call.subagent,
        call.usage.input,
        call.usage.cache_write,
        call.usage.cache_read,
        call.usage.output,
        call.usage.thinking,
    ])?)
}
