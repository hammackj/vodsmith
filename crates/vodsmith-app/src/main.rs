//! `vodsmith`: the egui editor (no arguments) and the CLI (subcommands).

mod cli;
mod desktop;
mod export;
mod export_steps;
mod outro_render;
mod render_queue;
mod rough;
mod short_video;
mod text_outputs;
mod ui;

use clap::Parser;

fn main() -> std::process::ExitCode {
    let result = run();
    // The command has returned, so its project session (and lock) is gone.
    if cli::stdout::broken_pipe() {
        return std::process::ExitCode::SUCCESS;
    }
    if let Some(msg) = cli::stdout::failure() {
        eprintln!("error: {msg}");
        return std::process::ExitCode::FAILURE;
    }
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(Failure::Usage { error, json }) => {
            if json {
                print_error_json("usage", &error.render().to_string());
                std::process::ExitCode::from(2)
            } else {
                error.exit()
            }
        }
        Err(Failure::Command(e, json)) => {
            if json {
                print_error_json(&cli::error_code(&e), &cli::error_message(&e));
            } else {
                eprintln!("Error: {}", cli::error_message(&e));
            }
            std::process::ExitCode::FAILURE
        }
    }
}

fn print_error_json(code: &str, message: &str) {
    use std::io::Write;
    let body = serde_json::json!({ "error": { "code": code, "message": message.trim_end() } });
    let _ = writeln!(std::io::stdout(), "{body}");
}

enum Failure {
    /// clap rejected the arguments; `json` if `--json` is among them.
    Usage {
        error: clap::Error,
        json: bool,
    },
    Command(anyhow::Error, bool),
}

fn run() -> Result<(), Failure> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .with_writer(std::io::stderr)
        .init();
    // Episodes prepared in the background get their rough cut too.
    vodsmith_api::preparer::set_after_ready(Box::new(cli::roughcut::after_prepare));
    let args = match cli::Cli::try_parse() {
        Ok(a) => a,
        Err(error) => {
            // Help and version are not errors.
            let json = error.use_stderr()
                && std::env::args_os()
                    .skip(1)
                    .take_while(|a| a != "--")
                    .any(|a| a == "--json");
            return Err(Failure::Usage { error, json });
        }
    };
    let json = args.common.json;
    ui::fonts::register_title_font();
    // The default font of titles and captions, for the editor and
    // every command that renders.
    vodsmith_engine::timeline::set_default_font(vodsmith_media::library::default_font());
    match args.command {
        None => ui::run(args.common.project),
        Some(_) => {
            let r = cli::run(args);
            // An export's Nox card update goes out before the
            // exit (nothing without the `nox` feature).
            vodsmith_api::hooks::flush();
            r
        }
    }
    .map_err(|e| Failure::Command(e, json))
}
