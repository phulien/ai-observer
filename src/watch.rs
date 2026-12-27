//! Prints what the popup shows, as one line of JSON per second.

use std::collections::{BTreeMap, HashMap};
use std::io::{self, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;

use crate::reports::{self, Likely};
use crate::store::{self, Result, TEXT};

/// Name, how to group the days, the current group, how many days to look back
/// for the busiest one, and what one column of the chart holds.
const PERIODS: [(&str, &str, &str, i64, &str); 4] = [
    (
        "Session",
        "session",
        "(SELECT session FROM calls WHERE session IS NOT NULL
          ORDER BY ts_ms DESC LIMIT 1)",
        30,
        "day, hour",
    ),
    ("Today", "day", "date('now', 'localtime')", 30, "day, hour"),
    (
        "Week",
        "date(day, 'weekday 0', '-6 days')",
        "date('now', 'localtime', 'weekday 0', '-6 days')",
        90,
        "day",
    ),
    (
        "Month",
        "strftime('%Y-%m', day)",
        "strftime('%Y-%m', 'now', 'localtime')",
        365,
        "day",
    ),
];

/// The sums of all hours. Each one is there for its own model, for its agent,
/// and with an empty name for all models together.
const HOURS: &str = "
    (SELECT CASE part WHEN 0 THEN '' WHEN 1 THEN agent ELSE model END AS name,
         *
     FROM (SELECT * FROM finished UNION ALL SELECT * FROM recent),
         (SELECT 0 AS part UNION ALL SELECT 1 UNION ALL SELECT 2))";

#[derive(Serialize)]
struct Snapshot {
    /// The first start, or else the last reset. Nothing older counts.
    since: Option<i64>,
    periods: Vec<Period>,
    last: Option<Last>,
    /// Where today is likely to end, for all models together.
    likely: Option<Likely>,
    /// Characters per token for each of these names, by day.
    rates: BTreeMap<String, Vec<Rate>>,
    /// When the same text started to cost more or fewer tokens.
    changes: Vec<Change>,
    warnings: Vec<String>,
}

#[derive(Serialize)]
struct Period {
    name: &'static str,
    /// The models used in this period, and also `claude` and `codex` for all
    /// models of one agent. The empty name, which is always there, holds all
    /// of them together.
    models: BTreeMap<String, Usage>,
}

#[derive(Default, Serialize)]
struct Usage {
    calls: i64,
    /// Calls that went through the proxy.
    verified: i64,
    new: i64,
    cached: i64,
    response: i64,
    thinking: i64,
    /// The busiest period, which is where the bars are full.
    most_new: i64,
    most_cached: i64,
    most_response: i64,
    /// Characters per token, if the proxy saw any calls.
    sent_rate: Option<f64>,
    received_rate: Option<f64>,
    /// The same tokens by hour or by day, without the empty ones.
    chart: Vec<Column>,
}

#[derive(Serialize)]
struct Column {
    /// The first call in it.
    ts_ms: i64,
    new: i64,
    cached: i64,
    response: i64,
    thinking: i64,
}

#[derive(Serialize)]
struct Rate {
    ts_ms: i64,
    sent: Option<f64>,
    received: Option<f64>,
}

#[derive(Serialize)]
struct Change {
    ts_ms: i64,
    model: Option<String>,
}

#[derive(Serialize)]
struct Last {
    ts_ms: i64,
    new: i64,
    response: i64,
}

/// Runs until nobody reads the output any more.
/// Warns if nothing answers on the proxy's `port`.
pub fn run(db: &mut Connection, logs: &[PathBuf], port: u16) -> Result<()> {
    let mut files = Vec::new();
    let mut sizes = HashMap::new();
    let mut line = String::new();
    let mut seen = None;
    let mut finished = None;
    for second in 0_u64.. {
        // Going through all the folders costs more than all the rest.
        if second.is_multiple_of(10) {
            files = store::find_logs(logs)?;
        }
        let changes = store::sync(db, &files, &mut sizes)?;
        // The version shows that another program, such as the proxy, added
        // something. The time counts too, because a new day or an old
        // warning changes the result.
        let version: i64 =
            db.pragma_query_value(None, "data_version", |r| r.get(0))?;
        let minute = Utc::now().timestamp() / 60;
        let stopped = TcpStream::connect(("127.0.0.1", port)).is_err();
        let now = Some((version, minute, stopped));
        if changes > 0 || seen != now {
            seen = now;
            let mut snapshot = snapshot(db, &mut finished)?;
            if stopped {
                snapshot.warnings.push(
                    "the proxy is not running, so Claude Code and Codex \
                     can't reach their servers."
                        .into(),
                );
            }
            line = serde_json::to_string(&snapshot)? + "\n";
        }
        // Also without news, to notice when the popup is gone.
        match io::stdout().write_all(line.as_bytes()) {
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
            result => result?,
        }
        thread::sleep(Duration::from_secs(1));
    }
    Ok(())
}

/// Adding up every call takes seconds once there are many. The finished days
/// change only with a reset, so a table keeps their sums, and `finished` says
/// which time it covers.
fn snapshot(
    db: &Connection,
    finished: &mut Option<(Option<i64>, i64)>,
) -> Result<Snapshot> {
    let since = db.query_row("SELECT * FROM since", [], |r| r.get(0))?;
    let now = Utc::now().timestamp_millis();
    let (today, _) = reports::day_around(now);
    // A call from just before midnight can still arrive today.
    let (yesterday, _) = reports::day_around(today - 1);
    if *finished != Some((since, yesterday)) {
        db.execute_batch(&format!(
            "DROP TABLE IF EXISTS finished;
             CREATE TEMP TABLE finished AS {}",
            hourly(0, yesterday)
        ))?;
        *finished = Some((since, yesterday));
    }
    db.execute_batch(&format!(
        "DROP TABLE IF EXISTS recent;
         CREATE TEMP TABLE recent AS {}",
        hourly(yesterday, i64::MAX)
    ))?;

    let last = db
        .prepare_cached(
            "SELECT ts_ms, new, response FROM totals
             WHERE ts_ms >= (SELECT COALESCE(MAX(ts_ms), 0) FROM calls)
             ORDER BY ts_ms DESC LIMIT 1",
        )?
        .query_row([], |r| {
            Ok(Last {
                ts_ms: r.get(0)?,
                new: r.get(1)?,
                response: r.get(2)?,
            })
        })
        .optional()?;
    let periods = PERIODS.map(|(name, group, current, days, column)| {
        Ok(Period {
            name,
            models: usage(db, group, current, days, column)?,
        })
    });
    Ok(Snapshot {
        since,
        periods: periods.into_iter().collect::<Result<_>>()?,
        last,
        likely: reports::likely(db, now)?,
        rates: rates(db)?,
        changes: changes(db)?,
        warnings: reports::warnings(db)?,
    })
}

/// Adds up the calls between two moments, by hour, session, agent and model.
fn hourly(from: i64, to: i64) -> String {
    format!(
        "SELECT date(ts_ms / 1000, 'unixepoch', 'localtime') AS day,
             strftime('%H', ts_ms / 1000, 'unixepoch', 'localtime') AS hour,
             MIN(ts_ms) AS ts_ms, session, agent,
             COALESCE(model, 'unknown') AS model, COUNT(*) AS calls,
             SUM(verified) AS verified, SUM(new) AS new, SUM(cached) AS cached,
             SUM(response) AS response, SUM(thinking) AS thinking, {TEXT}
         FROM totals WHERE totals.ts_ms >= {from} AND totals.ts_ms < {to}
         GROUP BY day, hour, session, agent, model"
    )
}

/// The usage in the current group, next to the busiest one.
fn usage(
    db: &Connection,
    group: &str,
    current: &str,
    days: i64,
    column: &str,
) -> Result<BTreeMap<String, Usage>> {
    let sql = format!(
        "WITH sums AS (
             SELECT {group} AS period, name,
                 SUM(calls) AS calls, SUM(verified) AS verified,
                 SUM(new) AS new, SUM(cached) AS cached,
                 SUM(response) AS response, SUM(thinking) AS thinking,
                 1.0 * SUM(sent_chars) / SUM(sent_tokens) AS sent_rate,
                 1.0 * SUM(received_chars) / SUM(received_tokens)
                     AS received_rate
             FROM {HOURS}
             WHERE period IS NOT NULL
                 AND day > date('now', 'localtime', '-{days} days')
             GROUP BY period, name
         ), compared AS (
             SELECT *, MAX(new) OVER same AS most_new,
                 MAX(cached) OVER same AS most_cached,
                 MAX(response) OVER same AS most_response
             FROM sums WINDOW same AS (PARTITION BY name)
         )
         SELECT * FROM compared WHERE period = {current}"
    );
    let mut models: BTreeMap<_, _> = db
        .prepare_cached(&sql)?
        .query_map([], |r| {
            Ok((
                r.get("name")?,
                Usage {
                    calls: r.get("calls")?,
                    verified: r.get("verified")?,
                    new: r.get("new")?,
                    cached: r.get("cached")?,
                    response: r.get("response")?,
                    thinking: r.get("thinking")?,
                    most_new: r.get("most_new")?,
                    most_cached: r.get("most_cached")?,
                    most_response: r.get("most_response")?,
                    sent_rate: r.get("sent_rate")?,
                    received_rate: r.get("received_rate")?,
                    chart: Vec::new(),
                },
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    models.entry(String::new()).or_default();

    let sql = format!(
        "SELECT name, MIN(ts_ms), SUM(new), SUM(cached), SUM(response),
             SUM(thinking)
         FROM {HOURS}
         WHERE {group} = {current}
             AND day > date('now', 'localtime', '-{days} days')
         GROUP BY name, {column} ORDER BY 2"
    );
    let mut columns = db.prepare_cached(&sql)?;
    let mut columns = columns.query([])?;
    while let Some(r) = columns.next()? {
        let name: String = r.get(0)?;
        models.entry(name).or_default().chart.push(Column {
            ts_ms: r.get(1)?,
            new: r.get(2)?,
            cached: r.get(3)?,
            response: r.get(4)?,
            thinking: r.get(5)?,
        });
    }
    Ok(models)
}

/// Characters per token on each of the last 30 days that the proxy saw.
fn rates(db: &Connection) -> Result<BTreeMap<String, Vec<Rate>>> {
    let sql = format!(
        "SELECT name, MIN(ts_ms), 1.0 * SUM(sent_chars) / SUM(sent_tokens),
             1.0 * SUM(received_chars) / SUM(received_tokens)
         FROM {HOURS}
         WHERE day > date('now', 'localtime', '-30 days')
         GROUP BY name, day HAVING SUM(received_tokens) > 0 ORDER BY 2"
    );
    let mut rates: BTreeMap<_, Vec<_>> = BTreeMap::new();
    let mut days = db.prepare_cached(&sql)?;
    let mut days = days.query([])?;
    while let Some(r) = days.next()? {
        rates.entry(r.get(0)?).or_default().push(Rate {
            ts_ms: r.get(1)?,
            sent: r.get(2)?,
            received: r.get(3)?,
        });
    }
    Ok(rates)
}

fn changes(db: &Connection) -> Result<Vec<Change>> {
    Ok(db
        .prepare_cached(
            "SELECT DISTINCT ts_ms, model FROM changed
             WHERE ts_ms > (unixepoch() - 30 * 86400) * 1000 ORDER BY ts_ms",
        )?
        .query_map([], |r| {
            Ok(Change {
                ts_ms: r.get(0)?,
                model: r.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}
