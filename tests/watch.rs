//! Reads the popup's numbers while Claude's log grows.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use chrono::{TimeDelta, Utc};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

/// Logs a call with these tokens, made some `days` ago.
fn log(file: &mut File, call: [&str; 2], days: i64, tokens: [i64; 2]) {
    let [id, model] = call;
    let [input, output] = tokens;
    let time = Utc::now() - TimeDelta::days(days);
    let line = json!({
        "type": "assistant",
        "timestamp": time.to_rfc3339(),
        "sessionId": "s1",
        "message": {"id": id, "model": model, "usage": {
            "input_tokens": input,
            "cache_read_input_tokens": 7,
            "output_tokens": output,
        }},
    });
    writeln!(file, "{line}").unwrap();
}

#[test]
fn the_popup_gets_new_numbers_until_it_closes() {
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("watch");
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(folder.join("logs")).unwrap();
    let program = |command: &str| {
        let mut program = Command::new(env!("CARGO_BIN_EXE_token-recount"));
        program.arg(command);
        program.arg("--db").arg(folder.join("numbers.db"));
        program.arg("--logs").arg(folder.join("logs"));
        program.arg("--codex-home").arg(folder.join("codex"));
        program
    };
    // As if it was always on.
    assert!(program("reset").status().unwrap().success());
    let db = Connection::open(folder.join("numbers.db")).unwrap();
    db.execute("INSERT INTO runs VALUES (0, NULL)", []).unwrap();

    let mut file = File::create(folder.join("logs/a.jsonl")).unwrap();
    log(&mut file, ["m0", "sonnet"], 40, [500, 50]);
    log(&mut file, ["m1", "opus"], 0, [100, 10]);

    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = proxy.local_addr().unwrap().port().to_string();
    let mut process = program("watch")
        .args(["--port", &port])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(process.stdout.take().unwrap());
    // Reads one line per second until the popup shows what it should.
    let mut wait = |what: &str, shown: &dyn Fn(&Value) -> bool| -> Value {
        for _ in 0..15 {
            let mut line = String::new();
            output.read_line(&mut line).unwrap();
            let now = serde_json::from_str(&line).unwrap();
            if shown(&now) {
                return now;
            }
        }
        panic!("the popup never shows {what}");
    };
    wait("the first call", &|now| now["last"]["new"] == 100);

    log(&mut file, ["m2", "haiku"], 0, [40, 4]);
    let now = wait("the second call", &|now| now["last"]["new"] == 40);
    for period in now["periods"].as_array().unwrap() {
        let models = &period["models"];
        assert_eq!(models["opus"]["new"], 100, "{period}");
        assert_eq!(models["haiku"]["response"], 4, "{period}");
        assert!(models["sonnet"].is_null(), "not used in this {period}");
        // Only weeks and months look back 40 days for the busiest one.
        let (most_new, most_response) = match period["name"].as_str() {
            Some("Week" | "Month") => (500, 50),
            _ => (140, 14),
        };
        let expected = json!({
            "calls": 2, "verified": 0, "new": 140, "cached": 14,
            "response": 14, "thinking": 0,
            "most_new": most_new, "most_cached": 14,
            "most_response": most_response,
            "sent_rate": null, "received_rate": null,
        });
        assert_eq!(models[""], expected, "{period}");
    }
    assert_eq!(now["warnings"], json!([]));

    // The charts show the last 30 days, so not the call of 40 days ago.
    let days = now["days"].as_object().unwrap();
    let names: Vec<_> = days.keys().collect();
    assert_eq!(names, ["", "claude", "haiku", "opus"]);
    // The day can change between the two calls.
    let all = days[""].as_array().unwrap();
    for (kind, sum) in [("new", 140), ("cached", 14), ("response", 14)] {
        let tokens = all.iter().map(|day| day[kind].as_i64().unwrap());
        assert_eq!(tokens.sum::<i64>(), sum, "{kind}");
    }
    assert!(all[0]["received_rate"].is_null(), "the proxy saw no calls");
    assert_eq!(now["changes"], json!([]));

    // The button on the popup sets all numbers to zero.
    assert!(program("reset").status().unwrap().success());
    let now = wait("the reset", &|now| now["since"] != 0);
    assert!(now["last"].is_null());
    for period in now["periods"].as_array().unwrap() {
        let models = period["models"].as_object().unwrap();
        assert_eq!(models.len(), 1, "{period}");
        assert_eq!(models[""]["calls"], 0, "{period}");
        assert_eq!(models[""]["most_new"], 0, "{period}");
    }

    // After that, new calls count, such as this one from the proxy.
    let observe = |id: &str, model: &str| {
        db.execute(
            "INSERT INTO observed VALUES
                 (?, ?, ?, 1, 5, 0, 7, 3, 0, 20, 4, 6, 2)",
            params![id, Utc::now().timestamp_millis(), model],
        )
        .unwrap();
    };
    observe("m3", "opus");
    let now = wait("the call after it", &|now| !now["last"].is_null());
    for period in now["periods"].as_array().unwrap() {
        let all = &period["models"][""];
        // No log names the session of that call, so it is in none.
        let in_session = period["name"] == "Session";
        let (calls, new) = if in_session { (0, 0) } else { (1, 5) };
        assert_eq!((&all["calls"], &all["new"]), (&json!(calls), &json!(new)));
        assert_eq!(all["most_new"], new, "{period}");
        assert!(in_session || all["received_rate"] == 2.0, "{period}");
    }

    let days = now["days"].as_object().unwrap();
    assert_eq!(days.keys().collect::<Vec<_>>(), ["", "claude", "opus"]);
    assert_eq!(days["opus"][0]["received_rate"], 2.0);
    assert!(days["opus"][0]["sent_rate"].is_null());

    // Each agent also has a sum of its own.
    observe("resp_1", "gpt");
    let now = wait("the call of Codex", &|now| {
        now["periods"][1]["models"][""]["calls"] == 2
    });
    let models = now["periods"][1]["models"].as_object().unwrap();
    let names: Vec<_> = models.keys().collect();
    assert_eq!(names, ["", "claude", "codex", "gpt", "opus"]);
    assert_eq!(models["codex"]["calls"], 1);

    // The same text costs more than yesterday.
    let today = Utc::now().timestamp_millis();
    for (ts_ms, tokens) in [(today - 86_400_000, 100), (today, 120)] {
        db.execute(
            "INSERT INTO checks VALUES (?, 'opus', 'opus', 'code', 300, ?)",
            [ts_ms, tokens],
        )
        .unwrap();
    }
    let now = wait("the change", &|now| now["changes"] != json!([]));
    assert_eq!(now["changes"], json!([{"ts_ms": today, "model": "opus"}]));

    drop(proxy);
    wait("the warning", &|now| {
        now["warnings"].to_string().contains("proxy is not running")
    });

    drop(output); // the popup closes
    assert!(process.wait().unwrap().success());
}
