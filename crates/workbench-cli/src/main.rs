//! `workbench check`: fail CI when code drifts from the intent in `.workbench/graph.json`.
#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use workbench_check::config::Mode;
use workbench_check::{EXIT_CONFIG, Options, Scope, report};
use workbench_llm::{Anthropic, Model};

#[derive(Parser)]
#[command(name = "workbench", version, about = "Workbench intent ledger tools")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check that the code still matches the committed intent graph.
    ///
    /// Exit codes: 0 clean (or warn mode), 1 drift, 2 usage or config error,
    /// 3 the model could not be reached and on_llm_error = "fail".
    Check(CheckArgs),
}

#[derive(clap::Args)]
struct CheckArgs {
    /// Repository root.
    #[arg(long, default_value = ".")]
    repo: PathBuf,
    /// Branch or commit to compare with (its merge base with HEAD is used).
    /// Defaults to origin/$GITHUB_BASE_REF in pull requests, otherwise HEAD~1.
    #[arg(long)]
    base: Option<String>,
    /// Overrides `mode` in .workbench/check.toml.
    #[arg(long, value_enum)]
    mode: Option<ModeArg>,
    #[arg(long, value_enum, default_value = "text")]
    format: Format,
    /// Also write the Markdown report (for a PR comment) to this file.
    #[arg(long)]
    md_out: Option<PathBuf>,
    /// Check every node, not only the ones this change touched.
    #[arg(long)]
    all: bool,
    /// Run only the checks that need no model (structure and description lint).
    #[arg(long)]
    no_llm: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum ModeArg {
    Warn,
    Fail,
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Text,
    Md,
    Json,
}

fn default_base() -> String {
    match std::env::var("GITHUB_BASE_REF") {
        Ok(branch) if !branch.is_empty() => format!("origin/{branch}"),
        _ => "HEAD~1".into(),
    }
}

fn main() -> ExitCode {
    let Command::Check(args) = Cli::parse().command;
    let opts = Options {
        root: args.repo.clone(),
        base: args.base.clone().unwrap_or_else(default_base),
        scope: if args.all { Scope::All } else { Scope::Changed },
        use_llm: !args.no_llm,
        mode: args.mode.map(|m| match m {
            ModeArg::Warn => Mode::Warn,
            ModeArg::Fail => Mode::Fail,
        }),
    };
    let connect =
        |config: &workbench_check::config::Config| -> Result<Box<dyn Model>, String> { Ok(Box::new(Anthropic::from_env(&config.model, &config.effort)?)) };
    let report = match workbench_check::run(&opts, connect) {
        Ok(report) => report,
        Err(e) => {
            eprintln!("workbench check: {e}");
            return ExitCode::from(EXIT_CONFIG as u8);
        }
    };
    let rendered = match args.format {
        Format::Text => report::text(&report),
        Format::Md => report::markdown(&report),
        Format::Json => report::json(&report),
    };
    print!("{rendered}");
    if let Some(path) = &args.md_out
        && let Err(e) = std::fs::write(path, report::markdown(&report))
    {
        eprintln!("workbench check: could not write {}: {e}", path.display());
        return ExitCode::from(EXIT_CONFIG as u8);
    }
    ExitCode::from(report.exit_code() as u8)
}
