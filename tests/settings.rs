//! Changes made-up settings files of Claude Code and Codex.

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};

use rusqlite::Connection;

struct Setup {
    folder: PathBuf,
    port: String,
}

impl Setup {
    fn new(name: &str, settings: &str, port: u16) -> Setup {
        let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("settings.json"), settings).unwrap();
        fs::write(folder.join("certificate.pem"), "").unwrap();
        let port = port.to_string();
        Setup { folder, port }
    }

    fn run(&self, command: &str) -> Output {
        Command::new(env!("CARGO_BIN_EXE_token-recount"))
            .args([command, "--port", &self.port, "--settings"])
            .arg(self.folder.join("settings.json"))
            .arg("--codex-home")
            .arg(self.folder.join("codex"))
            .arg("--db")
            .arg(self.folder.join("numbers.db"))
            .output()
            .unwrap()
    }

    fn settings(&self) -> String {
        fs::read_to_string(self.folder.join("settings.json")).unwrap()
    }

    /// How often token-recount started and stopped to count.
    fn runs(&self) -> [i64; 2] {
        let db = Connection::open(self.folder.join("numbers.db")).unwrap();
        let sql = "SELECT COUNT(start_ms), COUNT(stop_ms) FROM runs";
        db.query_row(sql, [], |r| Ok([r.get(0)?, r.get(1)?]))
            .unwrap()
    }
}

#[test]
fn connecting_and_disconnecting_leaves_other_settings_alone() {
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = proxy.local_addr().unwrap().port();
    let without = "{\n  \"model\": \"opus\",\n  \"b\": [\n    1\n  ]\n}\n";
    let with = "{\n  \"z\": 1,\n  \"env\": {\n    \"A\": \"1\"\n  },\n  \
                \"b\": 2\n}\n";
    for before in [without, with] {
        let setup = Setup::new("connect", before, port);
        let file = setup.folder.join("settings.json");
        let private = fs::Permissions::from_mode(0o600);
        fs::set_permissions(&file, private).unwrap();
        for _ in 0..2 {
            assert!(setup.run("connect").status.success());
        }
        let settings = setup.settings();
        let address = format!("\"HTTPS_PROXY\": \"http://127.0.0.1:{port}\"");
        assert!(settings.contains(&address), "{settings}");
        assert!(settings.contains("connect/certificate.pem"), "{settings}");
        assert_eq!(setup.runs(), [1, 0]);

        for _ in 0..2 {
            assert!(setup.run("disconnect").status.success());
        }
        assert_eq!(setup.settings(), before);
        let mode = file.metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(setup.runs(), [1, 1]);
        assert!(setup.run("connect").status.success());
        assert_eq!(setup.runs(), [2, 1]);
    }
}

#[test]
fn settings_stay_the_same_if_connecting_is_not_safe() {
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = proxy.local_addr().unwrap().port();
    let company = r#"{"env": {"HTTPS_PROXY": "http://company:80"}}"#;
    let refused = |setup: &Setup, before: &str, reason: &str| {
        let output = setup.run("connect");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(
            !output.status.success() && error.contains(reason),
            "{error}"
        );
        assert_eq!(setup.settings(), before);
    };
    let setup = Setup::new("company", company, port);
    refused(&setup, company, "already has another HTTPS_PROXY");
    assert!(setup.run("disconnect").status.success());
    assert_eq!(setup.settings(), company);

    let setup = Setup::new("broken", "{ not json", port);
    refused(&setup, "{ not json", "can't read");

    drop(proxy);
    let setup = Setup::new("stopped", "{}", port);
    refused(&setup, "{}", "the proxy is not running");
}

#[test]
fn codex_is_connected_if_it_is_there() {
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = proxy.local_addr().unwrap().port();
    let setup = Setup::new("codex-settings", "{}", port);
    let folder = setup.folder.join("codex");
    let file = folder.join("config.toml");
    assert!(setup.run("connect").status.success());
    assert!(!folder.exists());
    assert!(setup.run("disconnect").status.success());

    fs::create_dir(&folder).unwrap();
    let ours =
        format!("openai_base_url = \"http://127.0.0.1:{port}/openai\"\n");
    let before = "# mine\nmodel = \"gpt\" # best\n\n[features]\na = true\n";
    let with = before.replace("best\n", &format!("best\n{ours}"));
    for (before, with) in [("", &*ours), (before, &with)] {
        fs::write(&file, before).unwrap();
        for _ in 0..2 {
            assert!(setup.run("connect").status.success());
            assert_eq!(fs::read_to_string(&file).unwrap(), with);
        }
        assert!(setup.run("disconnect").status.success());
        assert_eq!(fs::read_to_string(&file).unwrap(), before);
    }

    // Another server stays, and then Claude Code is not connected either.
    let settings = setup.settings();
    for (text, reason) in [
        (
            "openai_base_url = \"http://company\"\n",
            "already has another openai_base_url",
        ),
        ("not toml", "can't read"),
    ] {
        fs::write(&file, text).unwrap();
        let output = setup.run("connect");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(
            !output.status.success() && error.contains(reason),
            "{error}"
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
        assert_eq!(setup.settings(), settings);
    }
}
