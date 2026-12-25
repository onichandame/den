//! Optional user-level Codex integration. No Git hooks or daemon RPCs.
mod install;

use anyhow::{Context, Result};
use clap::Subcommand;
use serde::Deserialize;
use serde_json::json;
use std::{env, io, path::PathBuf};

#[derive(Debug, clap::Args)]
pub struct Args {
    /// Codex user directory (defaults to ~/.codex).
    #[arg(long, global = true)]
    codex_home: Option<PathBuf>,
    #[command(subcommand)]
    action: Action,
}

#[derive(Debug, Subcommand)]
enum Action {
    /// Install or update the skill and SessionStart hook for this user.
    Install,
    /// Inspect the skill, hook and den on PATH without changing them.
    Status,
    /// Remove the managed integration and keep edited files.
    Uninstall,
    #[command(hide = true)]
    SessionStart,
}

#[derive(Deserialize)]
struct Event {
    hook_event_name: String,
    source: String,
    cwd: PathBuf,
}

// The hook uses an absolute path, but the skill invokes den by name.
fn on_path() -> bool {
    let Ok(binary) = env::current_exe().and_then(|p| p.canonicalize()) else {
        return false;
    };
    let path = env::var_os("PATH").unwrap_or_default();
    let name = format!("den{}", env::consts::EXE_SUFFIX);
    env::split_paths(&path)
        .map(|dir| dir.join(&name))
        .find(|p| p.is_file())
        .and_then(|p| p.canonicalize().ok())
        == Some(binary)
}

fn should_hint() -> Result<bool> {
    let event: Event = serde_json::from_reader(io::stdin().lock())?;
    Ok(event.hook_event_name == "SessionStart"
        && event.source == "startup"
        && event.cwd.is_absolute()
        && on_path()
        && den::source::has_document_candidate(&event.cwd)?)
}

pub fn run(cli: Args) -> Result<()> {
    let home = cli
        .codex_home
        .or_else(|| dirs::home_dir().map(|p| p.join(".codex")));
    if matches!(cli.action, Action::SessionStart) {
        // Only advertise the installed skill. The path comes from the trusted
        // hook definition, never from the worktree or the event payload.
        let Some(home) = home else { return Ok(()) };
        let skill = home.join("skills/den/SKILL.md");
        if skill.is_file() && should_hint().unwrap_or(false) {
            let hint = format!(
                "For exact strings use rg -F directly, without den. For project decisions, conventions or rationale, read the den skill at {} and use `den search`. Verify cited lines in the worktree.",
                skill.display()
            );
            let output = json!({"hookSpecificOutput": {
                "hookEventName": "SessionStart",
                "additionalContext": hint
            }});
            serde_json::to_writer(io::stdout().lock(), &output)?;
        }
        return Ok(());
    }
    let home = home.context("cannot find home directory, pass --codex-home")?;
    install::manage(&std::path::absolute(home)?, cli.action)
}
