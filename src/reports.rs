//! Text reports. Days follow the local time zone, and weeks start on Monday.

use std::path::Path;

use chrono::{
    DateTime, Datelike, Days, Local, Months, NaiveDate, NaiveTime, TimeDelta,
    TimeZone, Utc,
};
use rusqlite::{Connection, Row, params};
use serde::Serialize;

use crate::store::{self, Result, TEXT};

#[derive(Clone, Copy)]
pub enum Period {
    Day,
    Week,
    Month,
}

impl Period {
    fn start(self, day: NaiveDate) -> NaiveDate {
        match self {
            Period::Day => day,
            Period::Week => {
                day - Days::new(day.weekday().num_days_from_monday().into())
            }
            Period::Month => day - Days::new(day.day0().into()),
        }
    }

    fn next(self, start: NaiveDate) -> NaiveDate {
        match self {
            Period::Day => start + Days::new(1),
            Period::Week => start + Days::new(7),
            Period::Month => start + Months::new(1),
        }
    }

    /// The first moment of the period, and of the next one.
    fn range(self, start: NaiveDate) -> (i64, i64) {
        (midnight(&Local, start), midnight(&Local, self.next(start)))
    }

    /// Its name, and how to show its start.
    fn label(self) -> (&'static str, &'static str) {
        match self {
            Period::Day => ("day", "%a %d %b"),
            Period::Week => ("week", "from %d %b"),
            Period::Month => ("month", "%b %Y"),
        }
    }
}

const SUMS: &str = "COUNT(*),
    COALESCE(SUM(new), 0),
    COALESCE(SUM(cached), 0),
    COALESCE(SUM(response), 0),
    COALESCE(SUM(thinking), 0),
    COALESCE(SUM(verified), 0)";
const LARGEST_FIRST: &str = "ORDER BY SUM(new + response) DESC";
const HEAD: [&str; 6] = [
    "calls",
    "request new",
    "request cached",
    "response",
    "of it thinking",
    "verified",
];

struct Sums {
    calls: i64,
    new: i64,
    cached: i64,
    response: i64,
    thinking: i64,
    /// Calls that went through the proxy.
    verified: i64,
}

impl Sums {
    /// Reads the `SUMS` columns, the first of which is at `at`.
    fn read(row: &Row, at: usize) -> rusqlite::Result<Sums> {
        Ok(Sums {
            calls: row.get(at)?,
            new: row.get(at + 1)?,
            cached: row.get(at + 2)?,
            response: row.get(at + 3)?,
            thinking: row.get(at + 4)?,
            verified: row.get(at + 5)?,
        })
    }

    fn cells(&self) -> [String; 6] {
        [
            commas(self.calls),
            short(self.new),
            short(self.cached),
            short(self.response),
            short(self.thinking),
            commas(self.verified),
        ]
    }
}

pub fn current(
    db: &Connection,
    period: Period,
    today: NaiveDate,
) -> Result<String> {
    let start = period.start(today);
    let (from, to) = period.range(start);
    let (name, format) = period.label();
    let mut rows = db
        .prepare(&format!(
            "SELECT model, {SUMS} FROM totals
             WHERE ts_ms >= ? AND ts_ms < ? GROUP BY model {LARGEST_FIRST}"
        ))?
        .query_map(params![from, to], |r| {
            Ok(row([model(r, 0)?], Sums::read(r, 1)?.cells()))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.push(row(["TOTAL"], sums(db, from, to)?.cells()));
    Ok(format!(
        "This {name}, {}\n\n{}",
        start.format(format),
        table(&row(["model"], HEAD), &rows)
    ))
}

pub fn history(
    db: &Connection,
    period: Period,
    today: NaiveDate,
    lines: u32,
) -> Result<String> {
    let mut periods = Vec::new();
    let mut start = period.start(today);
    for _ in 0..lines {
        let (from, to) = period.range(start);
        periods.push((start, sums(db, from, to)?));
        if !has_older(db, from)? {
            break;
        }
        start = period.start(start - Days::new(1));
    }

    let (name, format) = period.label();
    let size = |s: &Sums| s.new + s.response;
    let largest = periods
        .iter()
        .map(|(_, s)| size(s))
        .max()
        .unwrap_or(0)
        .max(1);
    let rows: Vec<_> = periods
        .iter()
        .rev()
        .map(|(start, s)| {
            let length = 20.0 * size(s) as f64 / largest as f64;
            let bar = "█".repeat(length.round() as usize);
            let mut cells = row([start.format(format)], s.cells());
            cells.push(format!("{bar:<20}"));
            cells
        })
        .collect();
    let mut head = row([name], HEAD);
    head.push("new + response".into());
    Ok(table(&head, &rows))
}

pub fn sessions(db: &Connection, lines: u32) -> Result<String> {
    let rows = db
        .prepare(&format!(
            "SELECT session, MIN(ts_ms), MAX(ts_ms),
                 (SELECT project FROM calls AS c
                  WHERE c.session = totals.session ORDER BY ts_ms LIMIT 1),
                 {SUMS}
             FROM totals
             WHERE session IS NOT NULL GROUP BY session {LARGEST_FIRST} LIMIT ?"
        ))?
        .query_map([lines], |r| {
            let (id, project): (String, Option<String>) =
                (r.get(0)?, r.get(3)?);
            let folder = project
                .as_deref()
                .and_then(|p| Path::new(p).file_name())
                .map(|f| f.to_string_lossy());
            let about = [
                id.chars().take(8).collect(),
                time(r.get(1)?, "%d %b %H:%M"),
                time(r.get(2)?, "%d %b %H:%M"),
                folder.as_deref().unwrap_or("?").chars().take(28).collect(),
            ];
            Ok(row(about, Sums::read(r, 4)?.cells()))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(table(
        &row(["session", "started", "last call", "folder"], HEAD),
        &rows,
    ))
}

pub fn calls(db: &Connection, lines: u32) -> Result<String> {
    let mut rows = db
        .prepare(
            "SELECT ts_ms, model, new, cached, response, thinking,
                 verified, complete
             FROM totals ORDER BY ts_ms DESC LIMIT ?",
        )?
        .query_map([lines], |r| {
            let source = match (r.get(6)?, r.get(7)?) {
                (false, _) => "log only",
                (true, Some(false)) => "proxy, cut off",
                (true, _) => "proxy",
            };
            let numbers = [
                commas(r.get(2)?),
                commas(r.get(3)?),
                commas(r.get(4)?),
                commas(r.get(5)?),
                source.into(),
            ];
            Ok(row(
                [time(r.get(0)?, "%d %b %H:%M:%S"), model(r, 1)?],
                numbers,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.reverse();
    let mut head = row(["time", "model"], &HEAD[1..5]);
    head.push("source".into());
    Ok(table(&head, &rows))
}

/// Our own count next to the server's, for calls that the proxy saw.
pub fn compare(db: &Connection, lines: u32) -> Result<String> {
    let mut rows = db
        .prepare(
            "SELECT o.ts_ms, o.model, COALESCE(part, '?'), sent_tokens,
                 IIF(part = 'all', input + cache_write + cache_read,
                     added_tokens),
                 received_tokens, output - thinking, thinking, complete,
                 (input, cache_write, cache_read, output) =
                 (log_input, log_cache_write, log_cache_read, log_output)
             FROM matched AS o LEFT JOIN calls USING (message_id)
             WHERE o.ts_ms >= (SELECT since_ms FROM since)
             ORDER BY o.ts_ms DESC LIMIT ?",
        )?
        .query_map([lines], |r| {
            let sent: Option<i64> = r.get(3)?;
            let server_in: Option<i64> = r.get(4)?;
            let received = r.get(5)?;
            let server_out = r.get(6)?;
            let end = if r.get(8)? { "" } else { ", cut off" };
            let log = match r.get(9)? {
                Some(true) => "same",
                Some(false) => "differs",
                None => "missing",
            };
            let cells = [
                r.get(2)?,
                sent.map_or("?".into(), commas),
                server_in.map_or("?".into(), commas),
                server_in.map_or("?".into(), |n| ratio(n, sent)),
                commas(received),
                commas(server_out),
                ratio(server_out, Some(received)),
                commas(r.get(7)?),
                format!("{log}{end}"),
            ];
            Ok(row(
                [time(r.get(0)?, "%d %b %H:%M:%S"), model(r, 1)?],
                cells,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.reverse();
    let head = [
        "time",
        "model",
        "sent",
        "request ours",
        "server",
        "ratio",
        "reply ours",
        "server",
        "ratio",
        "thinking",
        "log",
    ];
    Ok(table(&head.map(String::from), &rows))
}

/// How many characters one of the server's tokens stands for, by day and
/// model, in the calls that the proxy saw.
pub fn characters(db: &Connection, lines: u32) -> Result<String> {
    let mut rows = db
        .prepare(&format!(
            "SELECT MAX(ts_ms), model, COUNT(*), {TEXT}
             FROM totals WHERE verified
             GROUP BY date(ts_ms / 1000, 'unixepoch', 'localtime'), model
             ORDER BY 1 DESC LIMIT ?"
        ))?
        .query_map([lines], |r| {
            let mut cells = vec![commas(r.get(2)?)];
            for at in [3, 5] {
                let chars: Option<i64> = r.get(at)?;
                let tokens: Option<i64> = r.get(at + 1)?;
                cells.extend([chars, tokens].map(|n| commas(n.unwrap_or(0))));
                cells.push(ratio(chars.unwrap_or(0), tokens));
            }
            Ok(row([time(r.get(0)?, "%d %b %Y"), model(r, 1)?], cells))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.reverse();
    let head = row(
        ["day", "model", "calls"],
        [
            "characters sent",
            "tokens",
            "per token",
            "characters received",
            "tokens",
            "per token",
        ],
    );
    Ok(table(&head, &rows))
}

/// How many tokens the same texts cost, by day and model.
pub fn rates(db: &Connection, lines: u32) -> Result<String> {
    let mut rows = db
        .prepare(
            "SELECT ts_ms, model,
                 MAX(tokens) FILTER (WHERE text = 'english'),
                 MAX(tokens) FILTER (WHERE text = 'code'),
                 MAX(tokens) FILTER (WHERE text = 'vietnamese'),
                 MAX(tokens) FILTER (WHERE text = 'fixed part')
             FROM checks GROUP BY ts_ms, alias
             ORDER BY ts_ms DESC, alias DESC LIMIT ?",
        )?
        .query_map([lines], |r| {
            Ok(row(
                [time(r.get(0)?, "%d %b %Y"), model(r, 1)?],
                [r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?].map(commas),
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.reverse();
    let head = row(
        ["day", "model"],
        ["english", "code", "vietnamese", "fixed part"],
    );
    Ok(table(&head, &rows))
}

/// How many days a prediction looks back.
const HISTORY: i64 = 14;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// Where a day is likely to end. Each pair holds the new request tokens and
/// the response tokens.
#[derive(Serialize)]
pub struct Likely {
    so_far: [i64; 2],
    least: [i64; 2],
    most: [i64; 2],
}

/// Adds the least and the most that the last days used in the hours that are
/// left, seen at the time `now`. Empty if token-recount was off in that time,
/// because it does not know what it missed.
pub fn likely(db: &Connection, now: i64) -> Result<Option<Likely>> {
    let (from, to) = day_around(now);
    if !was_on(db, now - HISTORY * DAY_MS, to)? {
        return Ok(None);
    }
    let so_far = used(db, from, now)?;
    let (mut least, mut most) = ([i64::MAX; 2], [0; 2]);
    for days in 1..=HISTORY {
        let rest = used(db, now - days * DAY_MS, to - days * DAY_MS)?;
        for i in 0..2 {
            least[i] = least[i].min(so_far[i] + rest[i]);
            most[i] = most[i].max(so_far[i] + rest[i]);
        }
    }
    Ok(Some(Likely {
        so_far,
        least,
        most,
    }))
}

/// Where today is likely to end, and how often that was right before.
pub fn predict(db: &Connection) -> Result<String> {
    let now = Utc::now().timestamp_millis();
    let title = time(now, "Today, %a %d %b %Y, at %H:%M");
    let Some(today) = likely(db, now)? else {
        return Ok(format!(
            "{title}\n\nA prediction needs {HISTORY} days in a row with \
             token-recount on.\n"
        ));
    };
    let (mut days, mut held) = (0, [0, 0]);
    for back in 1..=30 {
        let then = now - back * DAY_MS;
        // A day without use is too easy to predict.
        let Some(past) = likely(db, then)?.filter(|p| p.so_far != [0, 0])
        else {
            continue;
        };
        let (from, to) = day_around(then);
        let end = used(db, from, to)?;
        days += 1;
        for i in 0..2 {
            let range = past.least[i]..=past.most[i];
            held[i] += i32::from(range.contains(&end[i]));
        }
    }
    let rows = [0, 1].map(|i| {
        vec![
            ["request new", "response"][i].into(),
            short(today.so_far[i]),
            format!("{} to {}", short(today.least[i]), short(today.most[i])),
            format!("{} of {days}", held[i]),
        ]
    });
    let head = ["", "so far", "likely by midnight", "days it was right"];
    Ok(format!(
        "{title}\n\n{}\n\
         Based on the rest of the day in the last {HISTORY} days. The last \
         column looks at\nthe last 30 days, if Claude was already in use at \
         this time.\n",
        table(&head.map(String::from), &rows)
    ))
}

/// New request tokens and response tokens.
fn used(db: &Connection, from: i64, to: i64) -> Result<[i64; 2]> {
    let sums = sums(db, from, to)?;
    Ok([sums.new, sums.response])
}

/// The first moment of the day that `ts_ms` is in, and of the next day.
pub fn day_around(ts_ms: i64) -> (i64, i64) {
    let day = DateTime::from_timestamp_millis(ts_ms)
        .unwrap_or_default()
        .with_timezone(&Local)
        .date_naive();
    Period::Day.range(day)
}

/// Everything that makes the numbers doubtful.
pub fn warnings(db: &Connection) -> Result<Vec<String>> {
    let mut warnings = changes(db)?;
    let (cut_off, differ): (i64, i64) = db
        .prepare_cached(
            "SELECT COUNT(*) FILTER (WHERE NOT complete),
                 COUNT(*) FILTER (WHERE
                     (input, cache_write, cache_read, output) <>
                     (log_input, log_cache_write, log_cache_read, log_output))
             FROM observed AS o LEFT JOIN calls USING (message_id)
             WHERE o.ts_ms >= MAX((unixepoch() - 3600) * 1000,
                 (SELECT since_ms FROM since))",
        )?
        .query_row([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    if cut_off > 0 {
        warnings.push(format!(
            "replies cut off in the last hour: {cut_off}. \
             The server reports too few tokens for them."
        ));
    }
    if differ > 0 {
        warnings.push(format!(
            "calls in the last hour where the log and the server differ: \
             {differ}."
        ));
    }
    let unreadable = store::unreadable(db)?;
    if unreadable > 0 {
        warnings.push(format!(
            "{unreadable} log lines could not be read, \
             so these totals may be too low."
        ));
    }
    Ok(warnings)
}

/// Texts that cost more or fewer tokens than before, in the last 7 days.
/// Compares only checks that sent the same amount of text. The fixed part
/// can move by a token or so, because it holds the date.
fn changes(db: &Connection) -> Result<Vec<String>> {
    Ok(db
        .prepare(
            "SELECT ts_ms, text, tokens, tokens_before,
                 COALESCE(model, 'unknown'), COALESCE(model_before, 'unknown')
             FROM (SELECT *, LAG(tokens) OVER earlier AS tokens_before,
                       LAG(model) OVER earlier AS model_before
                   FROM checks WINDOW earlier AS
                       (PARTITION BY alias, text, chars ORDER BY ts_ms))
             WHERE ABS(tokens - tokens_before) * 100 > tokens_before
                 AND ts_ms > (unixepoch() - 7 * 86400) * 1000
             ORDER BY ts_ms",
        )?
        .query_map([], |r| {
            let day = time(r.get(0)?, "%d %b");
            let text: String = r.get(1)?;
            let (now, before): (i64, i64) = (r.get(2)?, r.get(3)?);
            let (model, old): (String, String) = (r.get(4)?, r.get(5)?);
            let old = if old == model {
                String::new()
            } else {
                format!(", before: {old}")
            };
            Ok(format!(
                "since {day}, the same text ({text}) costs {now} tokens, \
                 not {before} ({model}{old})."
            ))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

fn ratio(a: i64, b: Option<i64>) -> String {
    match b {
        Some(b) if b > 0 => format!("{:.2}", a as f64 / b as f64),
        _ => "?".into(),
    }
}

fn sums(db: &Connection, from: i64, to: i64) -> Result<Sums> {
    let sql =
        format!("SELECT {SUMS} FROM totals WHERE ts_ms >= ? AND ts_ms < ?");
    Ok(db
        .prepare_cached(&sql)?
        .query_row([from, to], |r| Sums::read(r, 0))?)
}

/// Whether there is a call from before this moment.
fn has_older(db: &Connection, ts_ms: i64) -> Result<bool> {
    let sql = "SELECT EXISTS (SELECT 1 FROM totals WHERE ts_ms < ?)";
    Ok(db.prepare_cached(sql)?.query_row([ts_ms], |r| r.get(0))?)
}

/// Whether token-recount was on all the time between two moments.
fn was_on(db: &Connection, from: i64, to: i64) -> Result<bool> {
    let sql = "SELECT EXISTS (SELECT 1 FROM runs
        WHERE start_ms <= ? AND (stop_ms IS NULL OR stop_ms >= ?))";
    Ok(db
        .prepare_cached(sql)?
        .query_row([from, to], |r| r.get(0))?)
}

fn model(row: &Row, at: usize) -> rusqlite::Result<String> {
    Ok(row
        .get::<_, Option<String>>(at)?
        .unwrap_or_else(|| "unknown".into()))
}

/// The first moment of a day, in milliseconds since 1970.
fn midnight<Z: TimeZone>(zone: &Z, day: NaiveDate) -> i64 {
    let midnight = day.and_time(NaiveTime::MIN);
    // Some time zones skip midnight when the clocks go forward,
    // so the day starts an hour later.
    [midnight, midnight + TimeDelta::hours(1)]
        .iter()
        .find_map(|t| zone.from_local_datetime(t).earliest())
        .map_or_else(
            || midnight.and_utc().timestamp_millis(),
            |t| t.timestamp_millis(),
        )
}

fn time(ts_ms: i64, format: &str) -> String {
    DateTime::from_timestamp_millis(ts_ms).map_or("?".into(), |t| {
        t.with_timezone(&Local).format(format).to_string()
    })
}

fn commas(n: i64) -> String {
    let digits = n.to_string();
    let mut text = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

fn short(n: i64) -> String {
    // The limits are where one decimal would round up to 1000.0
    // of the smaller unit.
    match n {
        999_950_000.. => format!("{:.1}B", n as f64 / 1e9),
        999_950.. => format!("{:.1}M", n as f64 / 1e6),
        1_000.. => format!("{:.1}k", n as f64 / 1e3),
        _ => n.to_string(),
    }
}

fn row<A: ToString, B: ToString>(
    left: impl IntoIterator<Item = A>,
    right: impl IntoIterator<Item = B>,
) -> Vec<String> {
    left.into_iter()
        .map(|c| c.to_string())
        .chain(right.into_iter().map(|c| c.to_string()))
        .collect()
}

/// First column left-aligned, the rest right-aligned.
fn table(head: &[String], rows: &[Vec<String>]) -> String {
    let lines = || std::iter::once(head).chain(rows.iter().map(Vec::as_slice));
    let widths: Vec<usize> = (0..head.len())
        .map(|i| lines().map(|l| l[i].chars().count()).max().unwrap_or(0))
        .collect();
    let mut text = String::new();
    for line in lines() {
        let cells: Vec<String> = line
            .iter()
            .zip(&widths)
            .enumerate()
            .map(|(i, (cell, &width))| {
                if i == 0 {
                    format!("{cell:<width$}")
                } else {
                    format!("{cell:>width$}")
                }
            })
            .collect();
        text.push_str(cells.join("  ").trim_end());
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn weeks_start_on_monday() {
        assert_eq!(Period::Week.start(day(2026, 12, 27)), day(2026, 12, 21));
        assert_eq!(Period::Week.start(day(2026, 12, 21)), day(2026, 12, 21));
        assert_eq!(Period::Week.next(day(2026, 12, 28)), day(2027, 1, 4));
    }

    #[test]
    fn months_roll_over_the_year() {
        assert_eq!(Period::Month.start(day(2026, 12, 31)), day(2026, 12, 1));
        assert_eq!(Period::Month.next(day(2026, 12, 1)), day(2027, 1, 1));
    }

    #[test]
    fn days_start_at_local_midnight() {
        let hanoi = FixedOffset::east_opt(7 * 3600).unwrap();
        let start =
            DateTime::parse_from_rfc3339("2026-12-26T17:00:00Z").unwrap();
        assert_eq!(
            midnight(&hanoi, day(2026, 12, 27)),
            start.timestamp_millis()
        );
    }

    #[test]
    fn numbers_are_easy_to_read() {
        assert_eq!(
            [commas(0), commas(999), commas(1000), commas(1234567)],
            ["0", "999", "1,000", "1,234,567"]
        );
        assert_eq!(
            [short(999), short(1000), short(999_949)],
            ["999", "1.0k", "999.9k"]
        );
        assert_eq!([short(999_950), short(999_950_000)], ["1.0M", "1.0B"]);
    }

    #[test]
    fn columns_line_up() {
        let text = table(&row(["a"], ["bar"]), &[row(["long"], ["██"])]);
        assert_eq!(text, "a     bar\nlong   ██\n");
    }
}
