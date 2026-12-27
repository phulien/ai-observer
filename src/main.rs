mod check;
mod measure;
mod proxy;
mod reports;
mod settings;
mod store;
mod tokens;
mod watch;
mod websocket;

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use chrono::Local;
use clap::{Parser, ValueEnum};
use hyper::Uri;

use check::Agent;
use reports::Period;

/// Where the database is, inside the home folder.
const DEFAULT_DB: &str = "Library/Application Support/token-recount/numbers.db";

/// Counts the tokens that Claude Code and Codex use, from the logs they keep
/// on this computer and from the traffic that goes through the proxy.
#[derive(Parser)]
#[command(version)]
struct Args {
    command: Command,
    /// How many lines to show in a list
    #[arg(short = 'n', default_value_t = 14)]
    #[arg(value_parser = clap::value_parser!(u32).range(1..))]
    lines: u32,
    #[arg(long, help = format!("Database file [default: ~/{DEFAULT_DB}]"))]
    db: Option<PathBuf>,
    /// Folder with Claude's logs [default: ~/.claude/projects]
    #[arg(long)]
    logs: Option<PathBuf>,
    /// Claude Code's settings [default: ~/.claude/settings.json]
    #[arg(long)]
    settings: Option<PathBuf>,
    /// Claude Code, for the daily check [default: the installed one]
    #[arg(long)]
    claude: Option<PathBuf>,
    /// Folder with Codex's logs, settings and login [default: ~/.codex]
    #[arg(long)]
    codex_home: Option<PathBuf>,
    /// Codex, for the daily check [default: the installed one]
    #[arg(long)]
    codex: Option<PathBuf>,
    /// Port for the proxy
    #[arg(long, default_value_t = 8787)]
    port: u16,
    /// Where the proxy sends the traffic. Only tests change it.
    #[arg(long, hide = true, value_parser = proxy::parse_server)]
    #[arg(default_value = "https://api.anthropic.com")]
    server: Uri,
}

#[derive(Clone, Copy, ValueEnum)]
enum Command {
    /// This week's total, by model
    Week,
    /// This month's total, by model
    Month,
    /// One line per day
    Days,
    /// One line per week
    Weeks,
    /// One line per month
    Months,
    /// Largest sessions
    Sessions,
    /// Latest calls
    Calls,
    /// Our own count, the server's and the log's, side by side
    Compare,
    /// Where today is likely to end
    Predict,
    /// Send the same texts to each agent, at most once a day
    Check,
    /// How many characters a token stands for in your calls, and how many
    /// tokens the fixed texts cost, by day
    Rates,
    /// Print the numbers for the popup, once a second
    Watch,
    /// Run the proxy
    Serve,
    /// Send Claude Code and Codex through the proxy, also in the desktop apps,
    /// and count their calls from now on
    Connect,
    /// Send them straight to their servers again, and stop counting
    Disconnect,
    /// Set all numbers to zero, and count only from now on
    Reset,
}

fn run(args: Args) -> store::Result<()> {
    let home = std::env::home_dir().ok_or("can't find your home folder")?;
    let codex_home = args.codex_home.unwrap_or_else(|| home.join(".codex"));
    let codex_settings = codex_home.join("config.toml");
    let path = args.db.unwrap_or_else(|| home.join(DEFAULT_DB));
    let certificate = path.with_file_name("certificate.pem");
    let settings = args
        .settings
        .unwrap_or_else(|| home.join(".claude/settings.json"));
    if let Command::Connect = args.command {
        settings::connect(&settings, &codex_settings, args.port, &certificate)?;
        return store::start(&store::open(&path)?);
    }
    if let Command::Disconnect = args.command {
        settings::disconnect(
            &settings,
            &codex_settings,
            args.port,
            &certificate,
        )?;
        return store::stop(&store::open(&path)?);
    }

    let mut db = store::open(&path)?;
    if let Command::Serve = args.command {
        let certificate = proxy::certificate(&certificate)?;
        return proxy::serve(db, args.port, args.server, certificate);
    }
    if let Command::Reset = args.command {
        return store::reset(&mut db);
    }

    // A missing default is normal, but a path given by the user must work.
    if let Some(folder) = &args.logs {
        std::fs::read_dir(folder)
            .map_err(|e| format!("can't read {}: {e}", folder.display()))?;
    }
    let mut logs =
        vec![args.logs.unwrap_or_else(|| home.join(".claude/projects"))];
    logs.extend(Some(codex_home.join("sessions")).filter(|f| f.is_dir()));
    if let Command::Watch = args.command {
        return watch::run(&mut db, &logs, args.port);
    }
    let logs = store::find_logs(&logs)?;
    store::sync(&mut db, &logs, &mut HashMap::new())?;

    let today = Local::now().date_naive();
    let text = match args.command {
        Command::Week => reports::current(&db, Period::Week, today),
        Command::Month => reports::current(&db, Period::Month, today),
        Command::Days => reports::history(&db, Period::Day, today, args.lines),
        Command::Weeks => {
            reports::history(&db, Period::Week, today, args.lines)
        }
        Command::Months => {
            reports::history(&db, Period::Month, today, args.lines)
        }
        Command::Sessions => reports::sessions(&db, args.lines),
        Command::Calls => reports::calls(&db, args.lines),
        Command::Compare => reports::compare(&db, args.lines),
        Command::Check => {
            let claude = args.claude.or_else(|| check::find_claude(&home));
            let path = path.canonicalize()?;
            let folder = path.parent().unwrap_or(&home);
            let mut agents = Vec::new();
            if let Some(program) = claude {
                agents.push(Agent::Claude(program));
            }
            let codex = args.codex.or_else(|| check::find_codex(&home));
            if let Some(program) = codex.filter(|_| codex_home.is_dir()) {
                agents.push(Agent::Codex {
                    program,
                    home: codex_home,
                    model: settings::codex_model(&codex_settings),
                });
            }
            if agents.is_empty() {
                return Err("can't find Claude Code or Codex".into());
            }
            // If one fails, the other still counts.
            let results: Vec<_> = agents
                .iter()
                .map(|a| check::run(&mut db, a, folder, &args.server))
                .collect();
            results.into_iter().collect::<store::Result<()>>()?;
            reports::rates(&db, args.lines)
        }
        Command::Predict => reports::predict(&db),
        Command::Rates => Ok(reports::characters(&db, args.lines)?
            + "\n"
            + &reports::rates(&db, args.lines)?),
        Command::Serve
        | Command::Watch
        | Command::Connect
        | Command::Disconnect
        | Command::Reset => unreachable!("handled above"),
    }?;
    match io::stdout().write_all(text.as_bytes()) {
        // piped into `head`, for example
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {}
        result => result?,
    }

    for warning in reports::warnings(&db)? {
        eprintln!("\nWarning: {warning}");
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("token-recount: {e}");
            ExitCode::FAILURE
        }
    }
}
