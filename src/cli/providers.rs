//! `providers` and `adapters`: how each program is brought back.

use hyprwake::config::Config;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(clap::Subcommand)]
pub enum AdaptersCommand {
    /// Take in an adapter somebody else wrote, after showing what it runs
    Add {
        /// The adapter, a TOML file
        file: PathBuf,
        /// Do not ask
        #[arg(long)]
        yes: bool,
    },
}

/// What a compatibility report needs: which mechanism applies to which class,
/// and where that was declared.
pub fn show(class: Option<String>, config: &Config) -> ExitCode {
    use hyprwake::provider::{Match, ProviderSet, ProviderSpec, GENERIC};
    let providers = ProviderSet::from_config(config);

    if let Some(class) = class {
        let r = providers.resolve(&class);
        let how = match &r.matched {
            Match::Exact => "claimed exactly".to_string(),
            Match::Pattern(p) => format!("matches the pattern \"{p}\""),
            Match::Generic => "nothing claims it, so its own argv is replayed".to_string(),
        };
        println!(
            "{class} → {} ({}, {}): {how}",
            r.key,
            r.spec.kind(),
            r.source.label()
        );
        if !r.spawn {
            println!("  recorded but never launched (spawn = false)");
        }
        if matches!(r.spec, ProviderSpec::Terminal(_)) {
            println!("  a TUI running inside it is reopened too; `hyprwake providers` lists which");
        }
        if let ProviderSpec::External(e) = r.spec {
            let helpers = std::iter::once(("capture", &e.capture))
                .chain(e.relaunch.as_ref().map(|r| ("relaunch", r)));
            for (role, command) in helpers {
                println!("  {role}: {}", command.join(" "));
                let verdict = match command.first() {
                    None => "is empty, so nothing runs".to_string(),
                    Some(program) => match hyprwake::external::trusted(program) {
                        Ok(_) => "runs".to_string(),
                        Err(why) => format!("will not run: {why}"),
                    },
                };
                println!("    {verdict}");
            }
        }
        if r.spec
            .browser()
            .is_some_and(|b| b.profile_workspaces.is_empty())
        {
            println!("  no profile_workspaces, so it is restored as an ordinary window");
        }
        return ExitCode::SUCCESS;
    }

    let rows: Vec<[String; 5]> = providers
        .providers()
        .iter()
        .map(|p| {
            [
                p.key.clone(),
                p.entry.spec.kind().to_string(),
                p.entry.classes.join(", "),
                if p.entry.spawn { "yes" } else { "no" }.to_string(),
                p.source.label().to_string(),
            ]
        })
        .chain(std::iter::once([
            GENERIC.to_string(),
            "command".to_string(),
            "(any other class)".to_string(),
            "yes".to_string(),
            "built-in".to_string(),
        ]))
        .collect();
    let header = ["KEY", "KIND", "CLASSES", "SPAWN", "SOURCE"];
    let widths: Vec<usize> = (0..4)
        .map(|i| {
            rows.iter()
                .map(|r| r[i].chars().count())
                .chain(std::iter::once(header[i].len()))
                .max()
                .unwrap_or(0)
        })
        .collect();
    let line = |r: [&str; 5]| {
        println!(
            "{:<w0$}  {:<w1$}  {:<w2$}  {:<w3$}  {}",
            r[0],
            r[1],
            r[2],
            r[3],
            r[4],
            w0 = widths[0],
            w1 = widths[1],
            w2 = widths[2],
            w3 = widths[3]
        )
    };
    line(header);
    for r in &rows {
        line([&r[0], &r[1], &r[2], &r[3], &r[4]]);
    }

    println!();
    println!("Reopened inside a terminal, resumed where the program allows it:");
    let mut programs: Vec<String> = config
        .tui_programs()
        .into_iter()
        .map(|p| match config.tui.resume.get(&p) {
            Some(rule) if rule.fd_glob.is_some() => format!("{p} (by open file)"),
            Some(_) => format!("{p} (by lookup)"),
            None => p,
        })
        .collect();
    programs.sort();
    println!("  {}", programs.join(", "));

    if !providers.problems().is_empty() {
        println!();
        println!("Problems:");
        for problem in providers.problems() {
            println!("  {problem}");
        }
    }
    ExitCode::SUCCESS
}

pub fn adapters(command: Option<AdaptersCommand>, config: &Config) -> ExitCode {
    let dir = hyprwake::adapters::dir(&hyprwake::config::config_path());
    match command {
        Some(AdaptersCommand::Add { file, yes }) => add(&file, yes, &dir, config),
        None => list(&dir, config),
    }
}

fn add(file: &Path, yes: bool, dir: &Path, config: &Config) -> ExitCode {
    let offer = match hyprwake::adapters::offer(file, dir) {
        Ok(offer) => offer,
        Err(e) => return super::fail(hyprwake::adapters::shown(&e)),
    };
    let to = offer.file();
    println!("{}", offer.describe());
    let on = config.adapters.enable.iter().any(|n| n == offer.name());
    if to.exists() {
        println!("It replaces {}.", to.display());
    }
    if !yes {
        print!("Add it? [y/N] ");
        let _ = std::io::stdout().flush();
        let mut answer = String::new();
        let _ = std::io::stdin().lock().read_line(&mut answer);
        if !matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
            return super::fail("nothing was added");
        }
    }
    if let Err(e) = offer.add() {
        return super::fail(format!("{}: {e}", to.display()));
    }
    println!("Added as {}.", to.display());
    if on {
        println!("It is on, because your config names it.");
    } else {
        println!("It is off. Turn it on by naming it in your config:");
        println!("  [adapters]\n  enable = [\"{}\"]", offer.name());
    }
    ExitCode::SUCCESS
}

fn list(dir: &Path, config: &Config) -> ExitCode {
    let found = hyprwake::adapters::find(dir);
    let listed = found.list(config);
    let width = listed.iter().map(|a| a.name.len()).max().unwrap_or(0);
    for a in &listed {
        println!(
            "{}  {:<width$}  v{}  {}{}",
            if a.enabled { "on " } else { "off" },
            a.name,
            a.version,
            a.description,
            match &a.file {
                Some(file) => format!("  ({})", file.display()),
                None => String::new(),
            }
        );
    }
    println!();
    println!("Turn one on with [adapters] enable = [\"tmux\"], or add your own to");
    println!("{}/", dir.display());
    println!("One that somebody else wrote: hyprwake adapters add FILE");
    for problem in &found.problems {
        eprintln!("hyprwake: not used: {problem}");
    }
    if found.problems.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
