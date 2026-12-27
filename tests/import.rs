//! Runs the real program on made-up logs.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::thread::sleep;
use std::time::Duration;

use chrono::{TimeDelta, Timelike, Utc};
use rusqlite::Connection;
use serde_json::{Value, json};

const CLAUDE_LOGS: &str = ".claude/projects";

struct Setup {
    folder: PathBuf,
}

impl Setup {
    /// Here token-recount was always on, unless the test changes that.
    fn new(name: &str) -> Setup {
        let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(folder.join(CLAUDE_LOGS).join("project")).unwrap();
        let setup = Setup { folder };
        setup.run("week"); // creates the database
        setup.change("INSERT INTO runs VALUES (0, NULL)");
        setup
    }

    fn change(&self, sql: &str) {
        let db = Connection::open(self.folder.join("data/numbers.db"));
        db.unwrap().execute_batch(sql).unwrap();
    }

    fn append(&self, file: &str, text: &str) {
        let path = self.folder.join(CLAUDE_LOGS).join("project").join(file);
        OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }

    /// Prints a report and returns its rows as words,
    /// with anything written to stderr.
    fn run(&self, report: &str) -> (Vec<Vec<String>>, String) {
        self.run_in("Asia/Ho_Chi_Minh", report)
    }

    fn run_in(&self, zone: &str, report: &str) -> (Vec<Vec<String>>, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_token-recount"))
            .arg(report)
            .arg("--db")
            .arg(self.folder.join("data/numbers.db"))
            .arg("--codex-home")
            .arg(self.folder.join("codex"))
            .env("HOME", &self.folder)
            .env("TZ", zone)
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{stderr}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        (
            stdout
                .lines()
                .skip(1)
                .map(|l| l.split_whitespace().map(String::from).collect())
                .collect(),
            stderr,
        )
    }

    /// The numbers of each call, oldest first: new, cached, response, thinking.
    fn calls(&self) -> Vec<String> {
        self.run("calls")
            .0
            .iter()
            .map(|row| row[4..8].join(" "))
            .collect()
    }
}

fn line(id: &str, time: &str, session: &str, output: u32) -> String {
    json!({
        "type": "assistant",
        "timestamp": format!("2026-12-26T{time}Z"),
        "sessionId": session,
        "cwd": "/x/proj",
        "message": {
            "id": id,
            "model": "m1",
            "content": "SECRET",
            "usage": {
                "input_tokens": 1,
                "cache_creation_input_tokens": 2,
                "cache_read_input_tokens": 3,
                "output_tokens": output,
                "output_tokens_details": { "thinking_tokens": 4 },
            },
        },
    })
    .to_string()
        + "\n"
}

#[test]
fn a_call_logged_many_times_is_counted_once_with_its_fullest_numbers() {
    let s = Setup::new("repeated");
    s.append("a.jsonl", &line("A", "10:00:00", "s1", 5));
    s.append("a.jsonl", &line("A", "10:00:01", "s1", 10).repeat(3));
    s.append("a.jsonl", &line("A", "10:00:02", "s1", 7));
    assert_eq!(s.calls(), ["3 3 10 4"]);
    assert_eq!(s.run("calls").0[0][..3], ["26", "Dec", "17:00:00"]);
}

#[test]
fn a_copied_call_stays_with_its_first_session() {
    let s = Setup::new("copied");
    s.append("z.jsonl", &line("A", "10:00:00", "first", 10));
    sleep(Duration::from_millis(20)); // files are read oldest first
    s.append(
        "a.jsonl",
        &(line("A", "10:00:00", "copy", 10)
            + &line("B", "11:00:00", "copy", 10)),
    );
    let mut sessions: Vec<_> = s
        .run("sessions")
        .0
        .iter()
        .map(|row| (row[0].clone(), row[8].clone()))
        .collect();
    sessions.sort();
    assert_eq!(
        sessions,
        [("copy".into(), "1".into()), ("first".into(), "1".into())]
    );
}

#[test]
fn a_session_shows_the_folder_it_started_in() {
    let s = Setup::new("folder");
    let later = line("B", "11:00:00", "s1", 10);
    s.append("a.jsonl", &line("A", "10:00:00", "s1", 10));
    s.append("a.jsonl", &later.replace("/x/proj", "/x/proj/src"));
    assert_eq!(s.run("sessions").0[0][7], "proj");
}

#[test]
fn only_calls_made_while_it_is_on_count() {
    let s = Setup::new("runs");
    // Monday 08:00 to Tuesday 08:00, and from Friday 08:00 on
    s.change(
        "DELETE FROM runs;
         INSERT INTO runs VALUES
             (unixepoch('2026-12-21 08:00') * 1000,
              unixepoch('2026-12-22 08:00') * 1000),
             (unixepoch('2026-12-25 08:00') * 1000, NULL)",
    );
    let times = [
        ("21T07:59:59", false),
        ("21T08:00:00", true),
        ("22T07:59:59", true),
        ("22T08:00:00", false),
        ("23T12:00:00", false),
        ("25T07:59:59", false),
        ("25T08:00:00", true),
        ("26T12:00:00", true),
    ];
    let mut expected = Vec::new();
    for (output, (time, counts)) in (10..).zip(times) {
        let line = line(time, "10:00:00", "s1", output);
        s.append("a.jsonl", &line.replace("26T10:00:00", time));
        if counts {
            expected.push(format!("3 3 {output} 4"));
        }
    }
    assert_eq!(s.calls(), expected);
    assert_eq!(s.run("sessions").0[0][8], "4");
}

#[test]
fn after_a_reset_only_new_calls_count() {
    let s = Setup::new("reset");
    let old = line("A", "10:00:00", "s1", 10);
    s.append("a.jsonl", &old);
    // The proxy saw a reply that was cut off.
    s.change(
        "INSERT INTO observed VALUES
             ('B', unixepoch() * 1000, 'm1', 0, 1, 2, 3, 4, 0, 1, 1, 1, 1)",
    );
    assert_eq!(s.calls().len(), 2);
    assert!(s.run("calls").1.contains("cut off"));

    // It was also off for a while.
    s.change("UPDATE runs SET stop_ms = 1; INSERT INTO runs VALUES (2, NULL)");
    s.run("reset");
    // A continued session copies its earlier calls.
    s.append("b.jsonl", &old);
    for report in ["calls", "compare", "sessions", "rates"] {
        let (rows, warnings) = s.run(report);
        let numbers = rows.iter().flatten().any(|w| w.starts_with("m1"));
        assert!(!numbers && warnings.is_empty(), "{report}: {rows:?}");
    }
    let now = Utc::now().to_rfc3339();
    let new = line("C", "10:00:00", "s1", 20);
    s.append("b.jsonl", &new.replace("2026-12-26T10:00:00Z", &now));
    assert_eq!(s.calls(), ["3 3 20 4"]);

    // The older calls are still there, in case the click was a mistake.
    s.change("UPDATE runs SET start_ms = 0");
    assert_eq!(s.calls().len(), 3);
}

#[test]
fn this_week_is_shown_by_model() {
    let s = Setup::new("week");
    let now = Utc::now().to_rfc3339();
    for (id, model) in [("A", "m1"), ("B", "m2"), ("C", "m2")] {
        let line = line(id, "10:00:00", "s1", 10);
        let line = line.replace("2026-12-26T10:00:00Z", &now);
        s.append("a.jsonl", &line.replace("\"m1\"", &format!("{model:?}")));
    }
    let rows: Vec<_> = s.run("week").0.iter().map(|r| r.join(" ")).collect();
    assert_eq!(
        rows[2..],
        ["m2 2 6 6 20 8 0", "m1 1 3 3 10 4 0", "TOTAL 3 9 9 30 12 0"]
    );
}

#[test]
fn a_half_written_line_waits_until_it_is_complete() {
    let s = Setup::new("half");
    let text = line("A", "10:00:00", "s1", 10);
    s.append("a.jsonl", &text[..50]);
    assert_eq!(s.calls().len(), 0);
    s.append("a.jsonl", &text[50..]);
    assert_eq!(s.calls().len(), 1);
    assert_eq!(s.calls().len(), 1);
}

#[test]
fn totals_survive_deleted_and_rewritten_logs() {
    let s = Setup::new("deleted");
    s.append("a.jsonl", &line("A", "10:00:00", "s1", 10));
    s.append(
        "b.jsonl",
        &(line("B", "11:00:00", "s1", 10) + &line("C", "12:00:00", "s1", 10)),
    );
    assert_eq!(s.calls().len(), 3);
    fs::remove_file(s.folder.join(CLAUDE_LOGS).join("project/a.jsonl"))
        .unwrap();
    fs::write(
        s.folder.join(CLAUDE_LOGS).join("project/b.jsonl"),
        line("D", "13:00:00", "s1", 10),
    )
    .unwrap();
    assert_eq!(s.calls().len(), 4);
}

#[test]
fn lines_that_are_not_calls_are_ignored() {
    let s = Setup::new("ignored");
    let good = line("A", "10:00:00", "s1", 10);
    s.append("a.jsonl", &good);
    // written by the app, not a call
    s.append("a.jsonl", &good.replace("\"m1\"", "\"<synthetic>\""));
    let user = json!({"type": "user", "message": "the word \"assistant\""});
    s.append("a.jsonl", &format!("{user}\nnot json\n"));
    assert_eq!(s.run("calls").1, "");
    assert_eq!(s.calls(), ["3 3 10 4"]);
}

#[test]
fn lines_that_cannot_be_read_are_tried_again() {
    let s = Setup::new("retried");
    let good = line("A", "10:00:00", "s1", 10);
    let changed = good.replace("output_tokens\"", "output_tokenz\"");
    s.append("a.jsonl", &(changed + &line("B", "11:00:00", "s1", 20)));
    for _ in 0..2 {
        assert!(s.run("calls").1.contains("1 log lines could not be read"));
        assert_eq!(s.calls(), ["3 3 20 4"]);
    }
    // The same size, so only a retry can find it.
    let log = s.folder.join(CLAUDE_LOGS).join("project/a.jsonl");
    fs::write(log, good + &line("B", "11:00:00", "s1", 20)).unwrap();
    assert_eq!(s.calls(), ["3 3 10 4", "3 3 20 4"]);
    assert_eq!(s.run("calls").1, "");
}

#[test]
fn the_database_is_private_and_holds_no_text() {
    let s = Setup::new("private");
    s.append("a.jsonl", &line("A", "10:00:00", "s1", 10));
    s.run("calls");
    for file in fs::read_dir(s.folder.join("data")).unwrap() {
        let path = file.unwrap().path();
        assert_eq!(
            path.metadata().unwrap().permissions().mode() & 0o777,
            0o600,
            "{}",
            path.display()
        );
        assert!(!fs::read(&path).unwrap().windows(6).any(|w| w == b"SECRET"));
    }
}

#[test]
fn todays_end_is_predicted_from_the_last_14_days() {
    let setup = Setup::new("predict");
    let now = Utc::now();
    // A time zone where it is about noon, so that no day ends during the test.
    let zone = format!("X{}", i64::from(now.hour()) - 12);
    let on_since = |days: i64| {
        let start = now - TimeDelta::days(days) - TimeDelta::hours(2);
        let start = start.timestamp_millis();
        setup.change(&format!("UPDATE runs SET start_ms = {start}"));
    };
    let log = |days: i64, hours: i64, input: i64, output: i64| {
        let time = now - TimeDelta::days(days) + TimeDelta::hours(hours);
        let line = json!({
            "type": "assistant",
            "timestamp": time.to_rfc3339(),
            "message": {"id": format!("{days} {hours}"), "model": "m1",
                "usage": {"input_tokens": input, "output_tokens": output}},
        });
        setup.append("a.jsonl", &format!("{line}\n"));
    };
    log(0, -1, 100, 200);
    for days in 1..14 {
        log(days, -1, 100, 200);
        log(days, 1, 10 * days, 50);
    }
    let too_short = || {
        let (rows, _) = setup.run_in(&zone, "predict");
        rows[1]
            .join(" ")
            .starts_with("A prediction needs 14 days in a row")
    };
    on_since(13);
    assert!(too_short());

    // The last one is too old for today, but not for yesterday.
    on_since(15);
    for days in [14, 15] {
        log(days, -1, 100, 200);
        log(days, 1, 10 * days, 50);
    }
    let (rows, _) = setup.run_in(&zone, "predict");
    let rows: Vec<_> = rows.iter().map(|r| r.join(" ")).collect();
    // Yesterday's requests ended at 110, below the 120 to 250 that the days
    // before it suggested. Its responses ended at 250, as they did.
    assert_eq!(rows[2], "request new 100 110 to 240 0 of 1");
    assert_eq!(rows[3], "response 200 250 to 250 1 of 1");

    // Nobody knows what happened while it was off.
    setup.change(
        "UPDATE runs SET stop_ms = (unixepoch() - 5 * 86400) * 1000;
         INSERT INTO runs VALUES ((unixepoch() - 4 * 86400) * 1000, NULL)",
    );
    assert!(too_short());
}

/// Codex counts the cached tokens as part of the input.
#[test]
fn calls_of_codex_are_read_without_claude_logs() {
    let s = Setup::new("codex");
    fs::remove_dir_all(s.folder.join(CLAUDE_LOGS)).unwrap();
    let folder = s.folder.join("codex/sessions/2026/12/26");
    fs::create_dir_all(&folder).unwrap();
    let line = |kind: &str, payload: Value| {
        let time = "2026-12-26T10:00:00.000Z";
        json!({"timestamp": time, "type": kind, "payload": payload}).to_string()
            + "\n"
    };
    let call = |id: &str, model: Option<&str>| {
        line(
            "token_usage_record",
            json!({
                "response_id": id, "session_id": "s1", "thread_id": "s1",
                "model": model,
                "usage": {
                    "input_tokens": 100, "cached_input_tokens": 60,
                    "cache_write_input_tokens": 10, "output_tokens": 9,
                    "reasoning_output_tokens": 4, "total_tokens": 109,
                },
            }),
        )
    };
    let file = folder.join("rollout-1.jsonl");
    let start = line(
        "session_meta",
        json!({"cwd": "/x/proj", "originator": "codex_exec"}),
    );
    let text = json!({"role": "assistant", "content": "SECRET"});
    let start = start + &line("response_item", text);
    fs::write(&file, start.clone() + &call("resp_1", Some("gpt"))).unwrap();
    assert_eq!(s.calls(), ["40 60 9 4"]);

    // The rest of the log does not repeat the folder.
    let more = start + &call("resp_1", Some("gpt")) + &call("resp_2", None);
    fs::write(&file, more).unwrap();
    let (sessions, errors) = s.run("sessions");
    assert_eq!(errors, "");
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0][7..9], ["proj", "2"], "{sessions:?}");

    // Older versions do not log the model, but the proxy knows it.
    s.change(
        "INSERT INTO observed VALUES
             ('resp_2', 1, 'gpt', 1, 30, 10, 60, 9, 4, 1, 1, 1, 1)",
    );
    let calls = s.run("calls").0;
    assert!(calls.iter().all(|call| call[3] == "gpt"), "{calls:?}");
}
