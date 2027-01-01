//! `parcel` — the Parcel command-line client.
//!
//! Publishes HTML pages (and their supporting files) to a Parcel server,
//! reads and manages existing parcels, and installs the bundled agent skill.
//! See `parcel --help`, and `skills/parcel/` for how agents are taught to use it.

mod cli;
mod client;
mod commands;
mod config;
mod credential;
mod error;
mod files;
mod git;
mod interrupt;
mod output;
mod sign_in;
mod skill;

use std::process::ExitCode;

use clap::{CommandFactory, Parser};

fn main() -> ExitCode {
    let cli = match cli::Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            // Recover the parsed command prefix without echoing an unknown
            // skill subcommand (which might contain a credential).
            if err.exit_code() != 2 || !is_skill_command() {
                err.exit();
            }
            let message = match err.kind() {
                clap::error::ErrorKind::ArgumentConflict => {
                    "conflicting flags for parcel skill install, see --help"
                }
                _ => "invalid parcel skill arguments, see parcel skill --help",
            };
            return failure(
                error::usage(message),
                std::env::args_os().any(|arg| arg == "--json"),
            );
        }
    };
    let json = match &cli.command {
        cli::Command::Skill { command } => match command {
            Some(cli::SkillCommand::Install(args)) => args.json,
            Some(cli::SkillCommand::Status(args)) => args.json,
            Some(cli::SkillCommand::Uninstall(args)) => args.json,
            _ => false,
        },
        _ => false,
    };
    match commands::run(cli) {
        Ok(()) => ExitCode::from(error::EXIT_OK),
        Err(err) if error::is_broken_pipe(&err) => ExitCode::from(error::EXIT_OK),
        Err(err) => failure(err, json),
    }
}

fn is_skill_command() -> bool {
    cli::Cli::command()
        .ignore_errors(true)
        .try_get_matches()
        .is_ok_and(|args| args.subcommand_name() == Some("skill"))
}

fn failure(err: anyhow::Error, json: bool) -> ExitCode {
    let code = error::exit_code(&err);
    let message = error::format_error(&err);
    if json {
        let kind = if code == error::EXIT_USAGE {
            "usage"
        } else {
            "internal"
        };
        let body = serde_json::json!({"error": {"kind": kind, "message": message}});
        let _ = output::print(&format!("{body}\n"));
    } else {
        eprintln!("error: {}", output::printable(&message));
    }
    ExitCode::from(code)
}
