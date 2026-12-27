//! Sends Claude Code and Codex through the proxy, by way of their own settings
//! files. This also works for sessions in the desktop apps.

use std::error::Error;
use std::fs;
use std::net::TcpStream;
use std::path::Path;
use std::thread::sleep;
use std::time::Duration;

use serde_json::{Map, Value, json};
use toml_edit::DocumentMut;

use crate::proxy::CODEX;
use crate::store::Result;

/// The setting of Codex that names its server.
const SERVER: &str = "openai_base_url";

/// The two settings: where the proxy is, and which certificate to trust.
fn ours(port: u16, certificate: &Path) -> [(&'static str, Value); 2] {
    [
        ("HTTPS_PROXY", json!(format!("http://127.0.0.1:{port}"))),
        ("NODE_EXTRA_CA_CERTS", json!(certificate)),
    ]
}

/// Changes nothing if the proxy does not answer, or if someone else already
/// uses these settings. Leaves Codex out if its folder does not exist.
pub fn connect(
    claude: &Path,
    codex: &Path,
    port: u16,
    certificate: &Path,
) -> Result<()> {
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
    let mut settings = read(claude)?;
    let env = settings.entry("env").or_insert_with(|| json!({}));
    let env = env.as_object_mut().ok_or("\"env\" is not an object")?;
    for (name, value) in ours(port, certificate) {
        if env.get(name).is_some_and(|old| *old != value) {
            return Err(taken(claude, name));
        }
        env.insert(name.into(), value);
    }
    if codex.parent().is_some_and(Path::is_dir) {
        let mut settings = read_codex(codex)?;
        let ours = codex_server(port);
        if settings
            .get(SERVER)
            .is_some_and(|old| old.as_str() != Some(&ours))
        {
            return Err(taken(codex, SERVER));
        }
        settings[SERVER] = toml_edit::value(ours);
        write(codex, &settings.to_string())?;
    }
    write_claude(claude, &settings)
}

fn taken(file: &Path, name: &str) -> Box<dyn Error> {
    format!("{} already has another {name}", file.display()).into()
}

fn codex_server(port: u16) -> String {
    format!("http://127.0.0.1:{port}{CODEX}")
}

/// Removes only what `connect` added.
pub fn disconnect(
    claude: &Path,
    codex: &Path,
    port: u16,
    certificate: &Path,
) -> Result<()> {
    // One broken file must not keep the other agent connected.
    let codex = disconnect_codex(codex, port);
    disconnect_claude(claude, port, certificate).and(codex)
}

fn disconnect_codex(file: &Path, port: u16) -> Result<()> {
    let mut settings = read_codex(file)?;
    let server = settings.get(SERVER).and_then(|s| s.as_str());
    if server != Some(&codex_server(port)) {
        return Ok(());
    }
    settings.remove(SERVER);
    write(file, &settings.to_string())
}

fn disconnect_claude(file: &Path, port: u16, certificate: &Path) -> Result<()> {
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
    write_claude(file, &settings)
}

/// Reads Codex's settings. An editor that keeps comments and the order of the
/// lines can change them.
fn read_codex(file: &Path) -> Result<DocumentMut> {
    if !file.exists() {
        return Ok(DocumentMut::new());
    }
    fs::read_to_string(file)?
        .parse()
        .map_err(|e| format!("can't read {}: {e}", file.display()).into())
}

/// The model that Codex uses, if its settings name one.
pub fn codex_model(file: &Path) -> Option<String> {
    Some(read_codex(file).ok()?.get("model")?.as_str()?.into())
}

fn read(file: &Path) -> Result<Map<String, Value>> {
    if !file.exists() {
        return Ok(Map::new());
    }
    serde_json::from_slice(&fs::read(file)?)
        .map_err(|e| format!("can't read {}: {e}", file.display()).into())
}

fn write_claude(file: &Path, settings: &Map<String, Value>) -> Result<()> {
    write(file, &(serde_json::to_string_pretty(settings)? + "\n"))
}

/// Replaces the file in one step, so that an agent never sees half of it.
fn write(file: &Path, settings: &str) -> Result<()> {
    // The file can be a link to somewhere else.
    let file = file.canonicalize().unwrap_or_else(|_| file.into());
    let new = file.with_extension("new");
    if file.exists() {
        // Keeps the permissions, because the settings can hold keys.
        fs::copy(&file, &new)?;
    }
    fs::write(&new, settings)?;
    Ok(fs::rename(new, file)?)
}
