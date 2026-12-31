//! The command line: what is typed, and what is said back.

mod providers;
mod restore;
mod save;
mod sessions;
mod setup;
mod share;
mod status;

use clap::{CommandFactory, Parser, Subcommand};
use hyprwake::config::{load_config, sessions_dir, Config};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "hyprwake",
    version,
    about = "Save and restore Hyprland, sway and niri sessions",
    long_about = "Save and restore Hyprland, sway and niri sessions: which windows were open, on which \
                  workspace, which directory each terminal was in and what it was running."
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,

    /// Show per-window detail
    #[arg(short, long, global = true)]
    verbose: bool,
}

#[derive(Subcommand)]
enum Commands {
    /// Snapshot the current session, or some of its workspaces
    Save(save::SaveArgs),
    /// Reopen a saved session
    Restore(restore::RestoreArgs),
    /// Reopen what was closed in the last few minutes
    Undo(restore::UndoArgs),
    /// Open a context, beside whatever else is open
    Open(restore::OpenArgs),
    /// Save a context and close its windows
    Close(restore::CloseArgs),
    /// Close the open context and open another
    Switch(restore::SwitchArgs),
    /// Choose a session from a menu and open what is missing of it
    Pick {
        /// A command that reads lines and prints the one chosen
        #[arg(long)]
        menu: Option<String>,
        /// Choose from the desktops the default session went through
        #[arg(long)]
        history: bool,
    },
    /// List saved sessions
    List {
        #[arg(long)]
        json: bool,
    },
    /// The desktops a session went through, to go back to
    History {
        /// Session name (default: the configured default session)
        name: Option<String>,
        /// How many to show
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Compare a saved session with the current desktop
    Diff {
        /// Session name (default: the configured default session)
        name: Option<String>,
        /// Compare it as it was at a time: 17:00, "yesterday 17:00", 2h
        #[arg(long, value_name = "TIME")]
        at: Option<String>,
        /// … with how it was at another, instead of the current desktop
        #[arg(long, value_name = "TIME", requires = "at")]
        with: Option<String>,
    },
    /// Score how closely the desktop matches a saved session
    Verify {
        /// Session name (default: the configured default session)
        name: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Edit a saved session in $EDITOR
    Edit {
        /// Session name (default: the configured default session)
        name: Option<String>,
    },
    /// Delete a saved session
    Delete { name: String },
    /// Write a session to take to another machine, encrypted
    Export(share::ExportArgs),
    /// Store a session that comes from another machine
    Import(share::ImportArgs),
    /// Store a session on another machine, over ssh
    Send(share::SendArgs),
    /// Print the public key others encrypt to, making the key if there is none
    Key,
    /// Show or create the config file
    Config {
        /// Write a config seeded from this machine
        #[arg(long)]
        init: bool,
        /// Overwrite an existing config
        #[arg(long)]
        force: bool,
    },
    /// Save whenever the window layout settles (event-driven)
    Watch {
        /// Session name (default: the configured default session)
        name: Option<String>,
        /// Stop a watcher that is already running and take over
        #[arg(long)]
        replace: bool,
    },
    /// Save on a fixed interval
    Daemon {
        /// Session name (default: the configured default session)
        name: Option<String>,
    },
    /// Timestamped snapshots on a systemd timer
    Autosave {
        /// Snapshot now and rotate old autosaves
        #[arg(long)]
        now: bool,
        #[arg(long)]
        install: bool,
        #[arg(long)]
        uninstall: bool,
    },
    /// Wire restore and autosave into the desktop
    Install {
        /// Age beyond which a session is not restored at boot
        #[arg(long, default_value = "7d")]
        max_age: String,
    },
    /// Remove the desktop wiring
    Uninstall,
    /// Show whether automatic session restoration is ready
    Status {
        #[arg(long)]
        json: bool,
        /// One line for a Waybar custom module
        #[arg(long, conflicts_with = "json")]
        waybar: bool,
    },
    /// Write a sanitized diagnostic report for a support request
    SupportBundle {
        /// Destination path; defaults to a timestamped file in this directory
        #[arg(short, long, value_name = "PATH")]
        output: Option<PathBuf>,
    },
    /// Show which provider handles each window class, and why
    Providers {
        /// Explain how this one window class resolves
        class: Option<String>,
    },
    /// Show which adapters there are, and which are on
    Adapters {
        #[command(subcommand)]
        command: Option<providers::AdaptersCommand>,
    },
    /// Said by a program in a terminal: how to reopen it, while it runs
    ResumeWith {
        /// The process that says so (default: the one that runs this)
        #[arg(long)]
        pid: Option<i32>,
        /// The command. None takes back what was said
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Ask before running a command; what a restored terminal shows
    #[command(hide = true)]
    Confirm {
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Wait to be told what to run; what a compositor starts for a restore
    #[command(hide = true)]
    Hold { socket: PathBuf },
    /// Check what would be saved and restored right now
    Doctor {
        /// Emit checks as JSON for scripts and compatibility reports
        #[arg(long)]
        json: bool,
    },
    /// Write the manual pages into a directory, for packages
    #[command(hide = true)]
    Man { dir: PathBuf },
    /// Print a completion script for your shell
    Completions { shell: clap_complete::Shell },
}

pub fn run() -> ExitCode {
    let cli = Cli::parse();
    let verbose = cli.verbose;
    // Needs no config, and must not mix a complaint about one into a script.
    if let Commands::Completions { shell } = cli.command {
        clap_complete::generate(
            shell,
            &mut Cli::command(),
            "hyprwake",
            &mut std::io::stdout(),
        );
        return ExitCode::SUCCESS;
    }
    if let Commands::Man { dir } = &cli.command {
        let pages = std::fs::create_dir_all(dir)
            .and_then(|()| clap_mangen::generate_to(Cli::command(), dir));
        return match pages {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => fail(e),
        };
    }
    if let Commands::Confirm { command } = &cli.command {
        return fail(hyprwake::confirm::run(command));
    }
    if let Commands::ResumeWith { pid, command } = &cli.command {
        return resume_with(*pid, command);
    }
    if let Commands::Hold { socket } = &cli.command {
        return fail(hyprwake::launcher::hold(socket));
    }
    let config = load_config();
    let config = &config;
    let dir = sessions_dir();
    let dir = dir.as_path();

    match cli.command {
        Commands::Save(args) => save::save(args, config, dir, verbose),
        Commands::Restore(args) => restore::restore(args, config, dir, verbose),
        Commands::Undo(args) => restore::undo(args, config, dir, verbose),
        Commands::Open(args) => restore::open(args, config, dir, verbose),
        Commands::Close(args) => restore::close(args, config, dir),
        Commands::Switch(args) => restore::switch(args, config, dir, verbose),
        Commands::Pick { menu, history } => restore::pick(menu, history, config, dir, verbose),
        Commands::List { json } => sessions::list(dir, json, verbose),
        Commands::History { name, limit, json } => {
            sessions::history(name, limit, json, config, dir)
        }
        Commands::Diff { name, at, with } => sessions::diff(name, at, with, config, dir),
        Commands::Verify { name, json } => sessions::verify(name, json, config, dir),
        Commands::Edit { name } => sessions::edit(name, config, dir),
        Commands::Delete { name } => sessions::delete(&name, dir, config),
        Commands::Export(args) => share::export(args, config, dir),
        Commands::Import(args) => share::import(args, config, dir),
        Commands::Send(args) => share::send(args, config, dir),
        Commands::Key => share::key(),
        Commands::Config { init, force } => setup::config(init, force, config),
        Commands::Watch { name, replace } => save::watch(name, replace, config, dir),
        Commands::Daemon { name } => save::daemon(name, config, dir),
        Commands::Autosave {
            now,
            install,
            uninstall,
        } => setup::autosave_timer(now, install, uninstall, config, dir),
        Commands::Install { max_age } => setup::install(&max_age),
        Commands::Uninstall => setup::uninstall(),
        Commands::Status { json, waybar } => status::status(config, dir, json, waybar),
        Commands::SupportBundle { output } => status::bundle(output, config, dir),
        Commands::Providers { class } => providers::show(class, config),
        Commands::Doctor { json } => status::doctor(config, dir, json),
        Commands::Adapters { command } => providers::adapters(command, config),
        Commands::Confirm { .. }
        | Commands::Hold { .. }
        | Commands::Man { .. }
        | Commands::ResumeWith { .. }
        | Commands::Completions { .. } => unreachable!("handled above"),
    }
}

fn resume_with(pid: Option<i32>, command: &[String]) -> ExitCode {
    let pid = pid.unwrap_or_else(|| std::os::unix::process::parent_id() as i32);
    let cwd = std::env::current_dir().map(|d| d.display().to_string());
    let said = cwd.and_then(|cwd| {
        let dir = hyprwake::declared::dir();
        hyprwake::declared::declare(&dir, pid, &cwd, command.to_vec())
    });
    match said {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(e),
    }
}

fn session_name(explicit: Option<String>, config: &Config) -> String {
    explicit.unwrap_or_else(|| config.general.default_session.clone())
}

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

fn fail(why: impl std::fmt::Display) -> ExitCode {
    eprintln!("hyprwake: {why}");
    ExitCode::FAILURE
}

/// The exit code of a restore that brought back some of a session, not all.
const PARTLY: u8 = 3;

fn print_json(value: &impl serde::Serialize, pretty: bool) -> ExitCode {
    let text = if pretty {
        serde_json::to_string_pretty(value)
    } else {
        serde_json::to_string(value)
    };
    match text {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => fail(format!("could not write that as JSON: {e}")),
    }
}
