mod app;
mod client;
mod config;
mod curl;
mod editor;
mod env;
mod headless;
mod history;
mod parser;
mod response;
mod ui;
mod vars;

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

/// Minimal terminal-first HTTP client. Plain .http files, vim motions.
#[derive(Parser)]
#[command(name = "req", version, about)]
struct Cli {
    /// .http file to open (defaults to the first *.http file in the current directory)
    file: Option<PathBuf>,

    /// Environment to activate
    #[arg(long, short)]
    env: Option<String>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Send one request headlessly: body to stdout, summary to stderr
    Send {
        /// .http file containing the request
        file: PathBuf,
        /// Request to send, by `# @name` or `### title` (default: first in file)
        #[arg(long, short)]
        name: Option<String>,
        /// Environment to use (default: the only one, if exactly one exists)
        #[arg(long, short)]
        env: Option<String>,
        /// Override a variable for this send (repeatable), highest precedence
        #[arg(long = "var", value_name = "NAME=VALUE")]
        vars: Vec<String>,
        /// Include the status line and response headers in stdout
        #[arg(long, short)]
        include: bool,
        /// Exit non-zero (22) on HTTP 4xx/5xx
        #[arg(long)]
        fail: bool,
    },
    /// List request names, one per line (pipe to fzf)
    List {
        /// .http file to list (defaults to the first *.http file here)
        file: Option<PathBuf>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Some(Command::Send {
            file,
            name,
            env,
            vars,
            include,
            fail,
        }) => {
            let code = headless::send(headless::SendArgs {
                file,
                name,
                env,
                vars,
                include,
                fail,
            })?;
            std::process::exit(code);
        }
        Some(Command::List { file }) => {
            let file = match file {
                Some(f) => f,
                None => default_http_file()?,
            };
            return headless::list(&file);
        }
        None => {}
    }

    let file = match cli.file {
        Some(f) => f,
        None => default_http_file()?,
    };

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to start async runtime")?;

    // Build the app before touching the terminal so errors print normally.
    let mut app = app::App::new(file, cli.env)?;

    let mut terminal = ratatui::init();
    // The kitty keyboard protocol tells ctrl-i from Tab and ctrl-enter from
    // Enter. Terminals without it ignore the request, so it is sent without
    // first querying support (the query can stall on silent terminals). The
    // flags live on the alternate screen and drop when ratatui leaves it.
    let _ = crossterm::execute!(
        std::io::stdout(),
        crossterm::event::EnableBracketedPaste,
        crossterm::event::PushKeyboardEnhancementFlags(
            crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
        )
    );

    let result = app.run(&mut terminal, runtime.handle().clone());

    let _ = crossterm::execute!(
        std::io::stdout(),
        crossterm::event::PopKeyboardEnhancementFlags,
        crossterm::event::DisableBracketedPaste
    );
    ratatui::restore();
    result
}

/// With no file argument, open the first .http file in the current directory,
/// or a fresh buffer named requests.http if there is none.
fn default_http_file() -> Result<PathBuf> {
    let mut candidates: Vec<PathBuf> = std::fs::read_dir(".")
        .context("cannot read current directory")?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .is_some_and(|ext| ext == "http" || ext == "rest")
        })
        .collect();
    candidates.sort();
    Ok(candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from("requests.http")))
}
