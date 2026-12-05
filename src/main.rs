//! tinycli — a general local-inference CLI.
//!
//! A small model server holds a model in memory; pluggable tasks use it.
//! The server is task-agnostic (prompt in, text out). This binary is both
//! client and server: the subcommand decides the mode.

mod diff;
mod eval;
mod git;
mod ipc;
mod model;
mod server;
mod task;
mod tasks;
mod ui;

use crate::task::Task;
use clap::{CommandFactory, Parser, Subcommand};
use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "tinycli",
    version,
    about = "A tiny local-inference CLI. Small models, local tasks."
)]
struct Cli {
    /// Print model location and server status, then exit.
    #[arg(short = 'i', long = "info")]
    info: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Download, verify and cache a model (first-run setup).
    Init {
        /// Model to use: a local .gguf path, a Hugging Face id
        /// (owner/repo/file.gguf), or an Ollama model name.
        #[arg(long)]
        model: Option<String>,
    },
    /// Run the model server (foreground), or manage the background server.
    Serve {
        #[command(subcommand)]
        action: Option<ServeAction>,
    },
    /// List available tasks.
    Tasks,
    /// Task: generate a commit message from the staged diff (Locommit-style).
    Commit {
        /// Show the proposal without committing anything.
        #[arg(long)]
        dry_run: bool,
        /// Print the proposal without asking to confirm. Requires
        /// --dry-run; exists so scripts and benchmarks can run the
        /// task without a terminal.
        #[arg(long)]
        no_confirm: bool,
        /// After the first generation, ask the model to argue against
        /// its own message; a FLAWED verdict regenerates it once.
        /// Tinycli-only experiment, not Locommit parity.
        #[arg(long)]
        critic: bool,
        /// Print the processed diff sent to the model.
        #[arg(long)]
        diff: bool,
        /// Verbose llama.cpp logging.
        #[arg(long)]
        debug: bool,
        /// Show the model's reasoning (thinking models only).
        #[arg(long)]
        reasoning: bool,
    },
    /// Print the commit prompt template (no model call).
    Prompt {
        /// Print as JSON (template + sampling params).
        #[arg(long)]
        json: bool,
    },
    /// Task: check grammar (not yet implemented).
    Grammar {
        /// File to check; reads stdin when piped and no file is given.
        file: Option<PathBuf>,
        /// Show corrections as a diff instead of full text.
        #[arg(long)]
        diff: bool,
        /// Write corrections back to the file.
        #[arg(long)]
        in_place: bool,
    },
    /// Manage cached models.
    Model {
        #[command(subcommand)]
        action: ModelAction,
    },
}

#[derive(Subcommand)]
enum ServeAction {
    /// Stop the background server.
    Stop,
}

#[derive(Subcommand)]
enum ModelAction {
    /// List cached models and which one is active.
    List,
    /// Make a cached model (or a new spec) the active one.
    Use {
        /// Model name, local .gguf path, or Hugging Face id.
        name: String,
    },
}

fn main() -> ExitCode {
    // Locommit spells the flag `-info` (Go-style single dash). clap
    // parses that as bundled short flags, so rewrite it to `--info`
    // before parsing. `--info` and `-i` work as-is.
    let args: Vec<std::ffi::OsString> = std::env::args_os()
        .map(|a| if a == "-info" { "--info".into() } else { a })
        .collect();
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(e) => e.exit(),
    };

    if cli.info {
        return match print_info() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => report(e),
        };
    }

    let Some(command) = cli.command else {
        // No subcommand: show help, like any CLI would.
        let _ = Cli::command().print_help();
        println!();
        return ExitCode::from(2);
    };

    let result: anyhow::Result<ExitCode> = (|| match command {
        Command::Init { model } => cmd_init(model),
        Command::Serve { action } => match action {
            None => server::run_server(),
            Some(ServeAction::Stop) => cmd_serve_stop(),
        },
        Command::Tasks => cmd_tasks(),
        Command::Commit {
            dry_run,
            no_confirm,
            critic,
            diff,
            debug,
            reasoning,
        } => cmd_commit(dry_run, no_confirm, critic, diff, debug, reasoning),
        Command::Prompt { json } => cmd_prompt(json),
        Command::Grammar {
            file,
            diff,
            in_place,
        } => cmd_grammar(file, diff, in_place),
        Command::Model { action } => match action {
            ModelAction::List => cmd_model_list(),
            ModelAction::Use { name } => cmd_model_use(name),
        },
    })();

    match result {
        Ok(code) => code,
        Err(e) => report(e),
    }
}

fn report(e: anyhow::Error) -> ExitCode {
    eprintln!("tinycli: {e:#}");
    ExitCode::FAILURE
}

fn print_info() -> anyhow::Result<()> {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    match model::active_model_path()? {
        Some(path) => {
            writeln!(out, "model: {}", path.display())?;
            if let Ok(meta) = std::fs::metadata(&path) {
                writeln!(out, "model size: {} MB", meta.len() / (1024 * 1024))?;
            }
        }
        None => writeln!(out, "model: (none — run `tinycli init`)")?,
    }
    writeln!(out, "model dir: {}", model::models_dir().display())?;
    match server::server_status()? {
        Some(pid) => writeln!(out, "server: running (pid {pid})")?,
        None => writeln!(out, "server: not running")?,
    }
    writeln!(out, "socket: {}", server::socket_path().display())?;
    Ok(())
}

fn cmd_init(spec: Option<String>) -> anyhow::Result<ExitCode> {
    let path = model::init(spec.as_deref())?;
    println!("model ready: {}", path.display());
    Ok(ExitCode::SUCCESS)
}

/// True when stdin has bytes available to read right now (a 0-timeout
/// poll). Guards the stdin read in `cmd_grammar`: without it, running
/// with an open-but-empty stdin would block forever waiting for EOF.
fn stdin_has_data() -> bool {
    let mut pfd = libc::pollfd {
        fd: 0,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: fd 0 is stdin; poll with a 0 ms timeout never blocks.
    let r = unsafe { libc::poll(&mut pfd, 1, 0) };
    r > 0 && (pfd.revents & libc::POLLIN) != 0
}

fn cmd_serve_stop() -> anyhow::Result<ExitCode> {
    if server::stop_server()? {
        println!("server stopped");
    } else {
        println!("server was not running");
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_tasks() -> anyhow::Result<ExitCode> {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for t in tasks::all() {
        writeln!(out, "{:<10} {}", t.name(), t.description())?;
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_commit(
    dry_run: bool,
    no_confirm: bool,
    critic: bool,
    show_diff: bool,
    debug: bool,
    reasoning: bool,
) -> anyhow::Result<ExitCode> {
    if no_confirm && !dry_run {
        anyhow::bail!("--no-confirm requires --dry-run (it never commits without asking)");
    }
    let task = tasks::commit::CommitTask;
    let input = task::TaskInput {
        workdir: std::env::current_dir()?,
        dry_run,
        no_confirm,
        critic,
        show_diff,
        debug,
        reasoning,
        file_arg: None,
        stdin_text: None,
    };
    run_task(&task, input)
}

fn cmd_prompt(json: bool) -> anyhow::Result<ExitCode> {
    let task = tasks::commit::CommitTask;
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    if json {
        let v = serde_json::json!({
            "task": task.name(),
            "prompt_template": tasks::commit::PROMPT_TEMPLATE,
            "sampling": task.sampling(),
        });
        writeln!(out, "{}", serde_json::to_string_pretty(&v)?)?;
    } else {
        writeln!(out, "{}", tasks::commit::PROMPT_TEMPLATE)?;
        let s = task.sampling();
        writeln!(out)?;
        writeln!(
            out,
            "# sampling: temperature={} top_k={} top_p={} max_tokens={} ctx={}",
            s.temperature, s.top_k, s.top_p, s.max_tokens, s.n_ctx
        )?;
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_grammar(file: Option<PathBuf>, diff: bool, _in_place: bool) -> anyhow::Result<ExitCode> {
    // Read piped stdin when no file is given. Only read when bytes are
    // already waiting: an open-but-empty stdin (a held-open pipe) would
    // otherwise block forever waiting for EOF.
    let stdin_text = if file.is_none() && !std::io::stdin().is_terminal() && stdin_has_data() {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        if s.trim().is_empty() {
            None
        } else {
            Some(s)
        }
    } else {
        None
    };
    let task = tasks::by_name("grammar").expect("grammar task is registered");
    let input = task::TaskInput {
        workdir: std::env::current_dir()?,
        dry_run: false,
        no_confirm: false,
        critic: false,
        show_diff: diff,
        debug: false,
        reasoning: false,
        file_arg: file,
        stdin_text,
    };
    run_task(&*task, input)
}

fn cmd_model_list() -> anyhow::Result<ExitCode> {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let active = model::active_model_path().ok().flatten();
    let models = model::list_models()?;
    if models.is_empty() {
        writeln!(out, "no cached models — run `tinycli init`")?;
    }
    for m in models {
        let marker = match &active {
            Some(a) if a == &m.path => " (active)",
            _ => "",
        };
        writeln!(out, "{}{}  {} MB", m.name, marker, m.size / (1024 * 1024))?;
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_model_use(name: String) -> anyhow::Result<ExitCode> {
    let path = model::use_model(&name)?;
    println!("active model: {}", path.display());
    Ok(ExitCode::SUCCESS)
}

/// One generation through the server. When `--reasoning` was requested,
/// a `<think>...</think>` block in the raw output is printed to stderr;
/// the returned string is the raw output, unmodified.
fn generate_with_reasoning(
    socket: &std::path::Path,
    prepared: &task::Prepared,
    reasoning: bool,
) -> anyhow::Result<String> {
    let raw = ipc::generate(socket, prepared)?;
    if reasoning {
        match task::split_thinking(&raw) {
            (Some(thinking), _) => {
                eprintln!("--- model reasoning ---\n{thinking}\n--- end reasoning ---");
            }
            (None, _) => {
                eprintln!(
                    "tinycli: --reasoning set but the model output contains no reasoning block"
                );
            }
        }
    }
    Ok(raw)
}

/// The shared task pipeline: prepare → server.generate → parse → present → act.
///
/// Every task runs through this. Tasks differ only in what their `Task`
/// impl does at each step.
fn run_task(task: &dyn task::Task, input: task::TaskInput) -> anyhow::Result<ExitCode> {
    let start = std::time::Instant::now();
    let mut prepared = match task.prepare(&input) {
        Ok(p) => p,
        Err(task::TaskError::NoInput(msg)) => {
            // Not a failure: e.g. no staged changes. Report and exit 0.
            println!("{msg}");
            return Ok(ExitCode::SUCCESS);
        }
        Err(e) => return Err(e.into()),
    };

    if input.show_diff {
        if let Some(d) = &prepared.debug_text {
            println!("{d}");
        }
    }

    // Make sure the model server is up (spawns it implicitly on first use).
    let mut socket = server::ensure_running()?;
    let model_file = model::active_model_path()?
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default();

    if input.debug {
        eprintln!("tinycli: using server at {}", socket.display());
    }

    // Generate, with one retry if the server dies mid-generation.
    let raw = match generate_with_reasoning(&socket, &prepared, input.reasoning) {
        Ok(raw) => raw,
        Err(e) => {
            eprintln!("tinycli: generation failed ({e:#}); restarting server and retrying once");
            server::stop_server().ok();
            socket = server::ensure_running()?;
            generate_with_reasoning(&socket, &prepared, input.reasoning)?
        }
    };
    // Optional critic pass (--critic, tinycli-only experiment): the model
    // argues against its own message before the user sees it. A FLAWED
    // verdict regenerates the message exactly once, with the objection
    // as context. A missing/unparseable verdict counts as FINE, and a
    // failed critic generation never blocks the turn.
    let mut output = task.parse(&raw);
    let critic_used = input.critic && task.critic_system().is_some();
    let mut critique_verdict = "none";
    let mut regenerated = false;
    if critic_used {
        let critic_system = task.critic_system().expect("checked above");
        let critic_prepared = task::Prepared {
            system: Some(critic_system.to_string()),
            prompt: format!(
                "Staged diff:\n{}\n\nProposed commit message:\n{}",
                prepared.prompt, output
            ),
            params: prepared.params,
            meta: serde_json::json!({}),
            truncated: false,
            debug_text: None,
            prompt_template: "critic.md",
        };
        match generate_with_reasoning(&socket, &critic_prepared, input.reasoning) {
            Ok(raw_critic) => {
                let (_, critic_text) = task::split_thinking(&raw_critic);
                let (verdict, objection) = task::parse_critique_verdict(critic_text);
                match verdict {
                    task::CritiqueVerdict::Flawed => {
                        critique_verdict = "flawed";
                        let regen_prepared = task::Prepared {
                            system: prepared.system.clone(),
                            prompt: format!(
                                "{}\n\nA reviewer objected: {}. Write a better message addressing it.",
                                prepared.prompt, objection
                            ),
                            params: prepared.params,
                            meta: serde_json::json!({}),
                            truncated: false,
                            debug_text: None,
                            prompt_template: prepared.prompt_template,
                        };
                        if let Ok(raw_regen) =
                            generate_with_reasoning(&socket, &regen_prepared, input.reasoning)
                        {
                            output = task.parse(&raw_regen);
                            regenerated = true;
                        }
                    }
                    task::CritiqueVerdict::Fine => critique_verdict = "fine",
                }
            }
            Err(e) => {
                eprintln!("tinycli: critic pass failed ({e:#}); keeping the original message");
            }
        }
    }
    if let serde_json::Value::Object(meta) = &mut prepared.meta {
        meta.insert("critic_used".to_string(), serde_json::json!(critic_used));
        meta.insert(
            "critique_verdict".to_string(),
            serde_json::json!(critique_verdict),
        );
        meta.insert("regenerated".to_string(), serde_json::json!(regenerated));
    }
    // Turn latency covers the first generation plus the critic pass and
    // any regeneration; the confirm loop's own regenerations are the
    // user's doing and are not counted.
    let latency_ms = start.elapsed().as_millis() as u64;

    // Confirm / edit / regenerate / cancel loop. Skipped entirely with
    // --no-confirm: the proposal is printed (dry run) without a prompt.
    let mut accepted = false;
    let mut edit = false;
    if !input.no_confirm {
        loop {
            match ui::confirm(task.confirm_label(), &output)? {
                ui::Action::Accept => {
                    accepted = true;
                    break;
                }
                ui::Action::Edit => {
                    accepted = true;
                    edit = true;
                    break;
                }
                ui::Action::Regenerate => {
                    let raw = generate_with_reasoning(&socket, &prepared, input.reasoning)?;
                    output = task.parse(&raw);
                }
                ui::Action::Cancel => break,
            }
        }
    }

    if input.dry_run {
        println!("{output}");
        eval::log_turn(
            task.name(),
            prepared.meta.clone(),
            &output,
            false,
            prepared.truncated,
            latency_ms,
            &model_file,
            &prepared.params,
            prepared.prompt_template,
        );
        return Ok(ExitCode::SUCCESS);
    }

    if accepted {
        task.act(&output, edit)?;
    } else {
        println!("Aborted.");
    }

    eval::log_turn(
        task.name(),
        prepared.meta.clone(),
        &output,
        accepted,
        prepared.truncated,
        latency_ms,
        &model_file,
        &prepared.params,
        prepared.prompt_template,
    );

    Ok(ExitCode::SUCCESS)
}
