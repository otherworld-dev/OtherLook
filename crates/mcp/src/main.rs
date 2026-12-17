//! otherlook-mcp: a stdio MCP server that lets Claude search, read, triage and draft mail in
//! OtherLook's local database, and work with the Nextcloud contacts, calendar and tasks
//! OtherLook keeps there. It never sends mail.
//!
//! stdout carries protocol messages only; diagnostics go to stderr.

mod dav;
mod protocol;
mod text;
mod tools;

use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "otherlook-mcp: MCP server (stdio) for OtherLook mail, contacts, calendar and tasks

Usage: otherlook-mcp [--db <path>]

  --db <path>   OtherLook database to use. Default: $OTHERLOOK_DB if set, else
                the OtherLook data folder (%APPDATA%\\OtherLook\\otherlook.db on
                Windows, ~/.local/share/OtherLook/otherlook.db on Linux).
  --version     Print the version.
  --help        Print this help.

Register it with Claude Code or Claude Desktop; see crates/mcp/README.md.";

fn main() -> ExitCode {
    let mut db: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--db" => match args.next() {
                Some(p) => db = Some(PathBuf::from(p)),
                None => {
                    eprintln!("otherlook-mcp: --db needs a path\n\n{USAGE}");
                    return ExitCode::from(2);
                }
            },
            s if s.starts_with("--db=") => db = Some(PathBuf::from(&s[5..])),
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "-V" | "--version" => {
                println!("otherlook-mcp {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("otherlook-mcp: unknown argument '{other}'\n\n{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    let db = db.unwrap_or_else(otherlook_engine::paths::default_db_path);
    eprintln!(
        "otherlook-mcp {}: database {}{}",
        env!("CARGO_PKG_VERSION"),
        db.display(),
        if db.is_file() { "" } else { " (not found yet)" }
    );

    let mut server = protocol::Server::new(tools::Mail::new(db));
    let stdin = std::io::stdin().lock();
    let stdout = std::io::stdout().lock();
    match server.run(stdin, stdout) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("otherlook-mcp: {e}");
            ExitCode::FAILURE
        }
    }
}
