mod check;
mod measure;
mod proxy;
mod reports;
mod settings;
mod store;
mod tokens;
mod watch;

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use chrono::Local;
use clap::{Parser, ValueEnum};
use hyper::Uri;

use reports::Period;

/// Where the database is, inside the home folder.
const DEFAULT_DB: &str = "Library/Application Support/token-recount/numbers.db";

/// Counts the tokens Claude uses, from the logs it keeps on this computer
/// and from the traffic that goes through the proxy.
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
    /// Send the same texts to Claude, at most once a day
    Check,
    /// How many characters a token stands for in your calls, and how many
    /// tokens the fixed texts cost, by day
    Rates,
    /// Print the numbers for the popup, once a second
    Watch,
    /// Run the proxy
    Serve,
    /// Send Claude Code through the proxy, also in the desktop app, and count
    /// its calls from now on
    Connect,
    /// Send Claude Code straight to its server again, and stop counting
    Disconnect,
    /// Set all numbers to zero, and count only from now on
    Reset,
}

fn run(args: Args) -> store::Result<()> {
    let home = std::env::home_dir().ok_or("can't find your home folder")?;
    let logs = args.logs.unwrap_or_else(|| home.join(".claude/projects"));
    let path = args.db.unwrap_or_else(|| home.join(DEFAULT_DB));
    let certificate = path.with_file_name("certificate.pem");
    let settings = args
        .settings
        .unwrap_or_else(|| home.join(".claude/settings.json"));
    if let Command::Connect = args.command {
        settings::connect(&settings, args.port, &certificate)?;
        return store::start(&store::open(&path)?);
    }
    if let Command::Disconnect = args.command {
        settings::disconnect(&settings, args.port, &certificate)?;
        return store::stop(&store::open(&path)?);
    }

    let mut db = store::open(&path)?;
    if let Command::Serve = args.command {
        let certificate = proxy::certificate(&certificate)?;
        return proxy::serve(db, args.port, args.server, certificate);
    }
    if let Command::Watch = args.command {
        return watch::run(&mut db, &logs, args.port);
    }
    if let Command::Reset = args.command {
        return store::reset(&mut db);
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
            let claude = claude.ok_or("can't find Claude Code")?;
            let path = path.canonicalize()?;
            let folder = path.parent().unwrap_or(&home);
            check::run(&mut db, &claude, folder, &args.server)?;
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
