//! Sends Claude Code through the proxy, by way of its own settings file.
//! This also works for sessions in the Claude desktop app.

use std::fs;
use std::net::TcpStream;
use std::path::Path;
use std::thread::sleep;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::store::Result;

/// The two settings: where the proxy is, and which certificate to trust.
fn ours(port: u16, certificate: &Path) -> [(&'static str, Value); 2] {
    [
        ("HTTPS_PROXY", json!(format!("http://127.0.0.1:{port}"))),
        ("NODE_EXTRA_CA_CERTS", json!(certificate)),
    ]
}

/// Changes nothing if the proxy does not answer, or if someone else already
/// uses these settings.
pub fn connect(file: &Path, port: u16, certificate: &Path) -> Result<()> {
    // It may have started only just now.
    let answers = (0..50).any(|_| {
        let answers = TcpStream::connect(("127.0.0.1", port)).is_ok();
        if !answers {
            sleep(Duration::from_millis(100));
        }
        answers
    });
    if !answers {
        return Err("the proxy is not running".into());
    }
    if !certificate.exists() {
        return Err(format!("{} is missing", certificate.display()).into());
    }
    let mut settings = read(file)?;
    let env = settings.entry("env").or_insert_with(|| json!({}));
    let env = env.as_object_mut().ok_or("\"env\" is not an object")?;
    for (name, value) in ours(port, certificate) {
        if env.get(name).is_some_and(|old| *old != value) {
            let file = file.display();
            return Err(format!("{file} already has another {name}").into());
        }
        env.insert(name.into(), value);
    }
    write(file, &settings)
}

/// Removes only what `connect` added.
pub fn disconnect(file: &Path, port: u16, certificate: &Path) -> Result<()> {
    let mut settings = read(file)?;
    let Some(env) = settings.get_mut("env").and_then(Value::as_object_mut)
    else {
        return Ok(());
    };
    let before = env.len();
    for (name, value) in ours(port, certificate) {
        if env.get(name) == Some(&value) {
            env.shift_remove(name);
        }
    }
    if env.len() == before {
        return Ok(());
    }
    if env.is_empty() {
        settings.shift_remove("env");
    }
    write(file, &settings)
}

fn read(file: &Path) -> Result<Map<String, Value>> {
    if !file.exists() {
        return Ok(Map::new());
    }
    serde_json::from_slice(&fs::read(file)?)
        .map_err(|e| format!("can't read {}: {e}", file.display()).into())
}

/// Replaces the file in one step, so that Claude Code never sees half of it.
fn write(file: &Path, settings: &Map<String, Value>) -> Result<()> {
    // The file can be a link to somewhere else.
    let file = file.canonicalize().unwrap_or_else(|_| file.into());
    let new = file.with_extension("json.new");
    if file.exists() {
        // Keeps the permissions, because the settings can hold keys.
        fs::copy(&file, &new)?;
    }
    fs::write(&new, serde_json::to_string_pretty(settings)? + "\n")?;
    Ok(fs::rename(new, file)?)
}
