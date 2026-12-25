#[cfg(feature = "codex")]
mod codex;
mod ipc;
mod preview;
mod worker;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};
use den::{
    models::{select_reference, Bundle, ModelStore, DEFAULT_REVISION},
    search::Response as SearchResponse,
    source::repository,
};

use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, Instant},
};

#[derive(Debug, Parser)]
#[command(
    name = "den",
    version,
    about = "Local-first semantic search for Git worktrees",
    long_about = "Den refreshes the local semantic index on each search. Select worktree files, including untracked drafts, with the den-knowledge Git attribute.",
    arg_required_else_help = true,
    disable_help_subcommand = false
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Manage the optional user-level Codex skill and startup hint.
    #[cfg(feature = "codex")]
    Codex(codex::Args),

    /// Download or list persistent, commit-pinned local models.
    Model {
        #[command(subcommand)]
        command: ModelCommand,
    },
    /// Refresh the worktree index and print ranked document excerpts.
    Search(SearchArgs),

    /// Run the persistent local embedding worker.
    Daemon {
        #[command(subcommand)]
        command: DaemonCommand,
    },

    /// Check whether the repository worker responds and report ready or busy.
    Status(StatusArgs),
}

#[derive(Debug, Subcommand)]
enum DaemonCommand {
    /// Start the repository worker in the background and wait for a response.
    Start {
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[arg(long)]
        runtime: Option<PathBuf>,
        /// Run in the foreground for diagnostics or process supervision.
        #[arg(long)]
        foreground: bool,
    },
    /// Stop the worker for this repository.
    Stop {
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Check whether the repository worker responds and report ready or busy.
    Status {
        #[arg(long)]
        repo: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum ModelCommand {
    /// Verify bundled assets or download the pinned model and runtime for local use.
    Fetch {
        /// Exact HF commit hash for development overrides; defaults to the built-in pin.
        #[arg(long)]
        revision: Option<String>,
        /// Store model reference in this project's .den/model.json after success.
        #[arg(long)]
        project_dir: Option<PathBuf>,
        /// Persistent den data root; defaults to $XDG_DATA_HOME/den on Linux.
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// Emit the portable model reference as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List locally prepared model versions; no network or automatic deletion.
    List {
        /// Persistent den data root; defaults to the platform user data directory.
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
struct SearchArgs {
    /// Query to match by semantic similarity.
    #[arg(value_name = "QUERY", required = true)]
    query: String,

    /// Maximum ranked files (1..4096). Defaults to 5, or 10 for compact, debug and JSON.
    #[arg(short = 'n', long, value_name = "COUNT", value_parser = parse_file_limit,
          default_value_t = 5, default_value_ifs([("compact", "true", "10"),
          ("debug", "true", "10"), ("json", "true", "10")]), hide_default_value = true)]
    limit: usize,

    /// Maximum passages per file (1..4096). Defaults to 1, or 3 for full, debug and JSON.
    #[arg(long, value_name = "COUNT", value_parser = parse_file_limit,
          default_value_t = 1, default_value_ifs([("full", "true", "3"),
          ("debug", "true", "3"), ("json", "true", "3")]), hide_default_value = true)]
    max_passages: usize,

    /// Restrict the search to a repository-relative path prefix.
    #[arg(long, value_name = "PATH")]
    path: Option<String>,

    /// List one title and the best matching path:line per file.
    #[arg(long, group = "output")]
    compact: bool,

    /// Show complete merged passages, strongest match first.
    #[arg(long, group = "output")]
    full: bool,

    /// Show complete passages with distances, hashes and source coordinates.
    #[arg(long, group = "output")]
    debug: bool,

    /// Print complete passages in source order as JSON.
    #[arg(long, group = "output")]
    json: bool,

    /// Repository root. Defaults to discovery from the current directory.
    #[arg(long, value_name = "PATH")]
    repo: Option<PathBuf>,

    /// Persistent model data root; defaults to the standard user data directory.
    #[arg(long)]
    data_dir: Option<PathBuf>,

    /// ONNX Runtime shared library override. Defaults to the bundled library.
    #[arg(long)]
    runtime: Option<PathBuf>,

    /// Maximum indexing threads (1..8). Defaults to available CPUs, up to 8.
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=den::index::MAX_THREADS as i64))]
    threads: Option<u8>,

    /// Maximum content tokens per chunk (8..510). Reuse the index setting or start at 240.
    #[arg(long, value_parser = clap::value_parser!(u16).range(8..=510))]
    chunk_tokens: Option<u16>,

    /// Chunk overlap below min(256, chunk-tokens). Reuse the index setting or start at 32.
    #[arg(long, value_parser = clap::value_parser!(u16).range(0..=255))]
    overlap: Option<u16>,
}

fn parse_file_limit(value: &str) -> Result<usize, String> {
    value
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=4096).contains(n))
        .ok_or_else(|| "expected a count between 1 and 4096".to_owned())
}

#[derive(Debug, Args)]
struct StatusArgs {
    /// Repository root. Defaults to discovery from the current directory.
    #[arg(long, value_name = "PATH")]
    repo: Option<String>,

    /// Print machine-readable JSON status.
    #[arg(long)]
    json: bool,
}

async fn run(cli: Cli) -> Result<()> {
    match cli.command {
        #[cfg(feature = "codex")]
        Command::Codex(args) => codex::run(args)?,
        Command::Model { command } => match command {
            ModelCommand::Fetch {
                revision,
                project_dir,
                data_dir,
                json,
            } => {
                let store = ModelStore::new(data_dir.as_deref())?;
                let reference =
                    select_reference(&store, project_dir.as_deref(), revision.as_deref())?;
                let bundle = Bundle::discover()?;
                let (files, location) = match &bundle {
                    Some(bundle) if reference.revision == DEFAULT_REVISION => {
                        (bundle.model()?, bundle.directory.as_path())
                    }
                    _ => (store.ensure(&reference)?, store.root()),
                };
                match bundle.as_ref() {
                    Some(bundle) => bundle.runtime()?,
                    None => store.ensure_runtime()?,
                };
                if let Some(project) = project_dir {
                    files.reference.write(&project)?;
                }
                if json {
                    println!("{}", serde_json::to_string_pretty(&files.reference)?);
                } else {
                    println!(
                        "Ready: {}@{}\nPersistent data: {}",
                        reference.model,
                        reference.revision,
                        location.display()
                    );
                }
            }
            ModelCommand::List { data_dir, json } => {
                let mut installed = ModelStore::new(data_dir.as_deref())?.installed()?;
                if let Some(bundle) = Bundle::discover()? {
                    let reference = bundle.model()?.reference;
                    bundle.runtime()?;
                    if !installed.contains(&reference) {
                        installed.push(reference);
                        installed.sort_by(|a, b| a.revision.cmp(&b.revision));
                    }
                }
                if json {
                    println!("{}", serde_json::to_string_pretty(&installed)?);
                } else {
                    for reference in installed {
                        println!("{}@{}", reference.model, reference.revision);
                    }
                }
            }
        },
        Command::Search(args) => search(args).await?,
        Command::Daemon { command } => daemon(command).await?,
        Command::Status(args) => {
            worker::status(&repository(args.repo.as_deref().map(Path::new))?, args.json).await?
        }
    }
    Ok(())
}

async fn search(args: SearchArgs) -> Result<()> {
    let started = Instant::now();
    let root = repository(args.repo.as_deref())?;
    let request = DaemonRequest {
        method: "search",
        query: &args.query,
        limit: args.limit,
        max_passages: args.max_passages,
        path: args.path.as_deref().map(den::source::search_prefix),
        // The worker uses this existing field to request complete merged ranges.
        // Formatting (including JSON serialization) stays in the client.
        json: args.json || args.full || args.debug,
        threads: args.threads,
        chunk_tokens: args.chunk_tokens,
        overlap: args.overlap,
    };
    let client = worker::connect(&root, args.data_dir.as_deref(), args.runtime.as_deref()).await?;
    let reply: SearchReply = ipc::exchange(client, &request).await?;
    anyhow::ensure!(
        reply.refreshed,
        "older daemon did not refresh the index; run `den daemon stop` and search again"
    );
    print_response(&reply.response, &args, started.elapsed(), &root)
}

async fn daemon(command: DaemonCommand) -> Result<()> {
    match command {
        DaemonCommand::Start {
            repo,
            data_dir,
            runtime,
            foreground,
        } => {
            let root = repository(repo.as_deref())?;
            worker::start(root, data_dir, runtime, foreground).await
        }
        DaemonCommand::Stop { repo } => worker::stop(&repository(repo.as_deref())?).await,
        DaemonCommand::Status { repo } => {
            worker::status(&repository(repo.as_deref())?, false).await
        }
    }
}

fn print_response(
    response: &SearchResponse,
    args: &SearchArgs,
    elapsed: Duration,
    root: &Path,
) -> Result<()> {
    use std::io::Write;

    let output = if args.json {
        let mut json = serde_json::to_string_pretty(response)?;
        json.push('\n');
        json
    } else {
        let mode = if args.compact {
            preview::Mode::Compact
        } else if args.full {
            preview::Mode::Full
        } else if args.debug {
            preview::Mode::Debug
        } else {
            preview::Mode::Preview
        };
        preview::render(response, elapsed, root, mode)
    };
    let mut stdout = std::io::stdout().lock();
    if let Err(error) = stdout
        .write_all(output.as_bytes())
        .and_then(|_| stdout.flush())
    {
        if preview::output_closed(&error) {
            return Ok(());
        }
        return Err(error.into());
    }
    if args.json {
        return Ok(());
    }
    if response.candidate_limit_reached {
        eprintln!("warning: candidate limit reached before enough matching files were found");
    }
    if !response.stale_paths.is_empty() {
        eprintln!(
            "warning: {} stale result(s) were filtered; retry the search",
            response.stale_paths.len()
        );
    }
    Ok(())
}

#[derive(Debug, Serialize)]
struct DaemonRequest<'a> {
    method: &'a str,
    query: &'a str,
    limit: usize,
    max_passages: usize,
    path: Option<String>,
    json: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    threads: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    chunk_tokens: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    overlap: Option<u16>,
}

impl DaemonRequest<'static> {
    fn control(method: &'static str) -> Self {
        Self {
            method,
            query: "",
            limit: 0,
            max_passages: 3,
            path: None,
            json: false,
            threads: None,
            chunk_tokens: None,
            overlap: None,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct SearchReply {
    // A pre-refresh worker may still be listening after a binary upgrade.
    #[serde(default)]
    refreshed: bool,
    #[serde(flatten)]
    response: SearchResponse,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run(Cli::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("den: {error:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::{exchange, Endpoint};
    use clap::CommandFactory;
    use interprocess::local_socket::tokio::prelude::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[tokio::test]
    async fn daemon_errors_and_truncated_replies_are_not_replayed() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".den")).unwrap();
        let endpoint = Endpoint::new(tmp.path()).unwrap();
        let listener = endpoint.listen().unwrap();
        for (reply, expected) in [
            ("{\"error\":\"index failed\"}\n", "index failed"),
            ("{}", "daemon closed without a complete response"),
        ] {
            let client = async {
                let client = endpoint.connect().await.unwrap().unwrap();
                let result =
                    exchange::<serde_json::Value>(client, &DaemonRequest::control("status")).await;
                assert_eq!(result.unwrap_err().to_string(), expected);
            };
            let server = async {
                let mut stream = listener.accept().await.unwrap();
                let mut request = String::new();
                BufReader::new(&mut stream)
                    .read_line(&mut request)
                    .await
                    .unwrap();
                assert!(request.ends_with('\n'));
                stream.write_all(reply.as_bytes()).await.unwrap();
            };
            tokio::time::timeout(Duration::from_secs(10), async {
                tokio::join!(client, server)
            })
            .await
            .unwrap();
        }
    }

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn codex_is_optional() {
        assert_eq!(
            Cli::command().find_subcommand("codex").is_some(),
            cfg!(feature = "codex")
        );
    }

    #[test]
    fn unsupported_commands_are_rejected() {
        for name in ["open", "index", "install-hook"] {
            let error = Cli::try_parse_from(["den", name]).unwrap_err();
            assert_eq!(error.kind(), clap::error::ErrorKind::InvalidSubcommand);
        }
    }

    #[test]
    fn indexing_thread_limit_is_optional_and_bounded() {
        let Command::Search(defaults) = Cli::try_parse_from(["den", "search", "query"])
            .unwrap()
            .command
        else {
            unreachable!()
        };
        assert_eq!(defaults.threads, None);
        for n in ["0", "9", "255"] {
            assert!(Cli::try_parse_from(["den", "search", "query", "--threads", n]).is_err());
        }
        for n in ["1", "8"] {
            let Command::Search(args) =
                Cli::try_parse_from(["den", "search", "query", "--threads", n])
                    .unwrap()
                    .command
            else {
                unreachable!()
            };
            assert_eq!(args.threads, Some(n.parse().unwrap()));
        }
    }

    #[test]
    fn output_defaults_yield_to_explicit_limits() {
        for (extra, expected) in [
            (vec![], (5, 1)),
            (vec!["--compact"], (10, 1)),
            (vec!["--full"], (5, 3)),
            (vec!["--debug"], (10, 3)),
            (vec!["--json"], (10, 3)),
            (vec!["-n", "7", "--max-passages", "4"], (7, 4)),
            (vec!["-n", "7", "--compact", "--max-passages", "4"], (7, 4)),
            (
                vec!["--full", "--max-passages", "1", "--limit", "1"],
                (1, 1),
            ),
            (vec!["-n", "3", "--max-passages", "2", "--debug"], (3, 2)),
            (vec!["--max-passages", "2", "--json", "-n", "9"], (9, 2)),
        ] {
            let args = ["den", "search", "query"].into_iter().chain(extra);
            let Command::Search(args) = Cli::try_parse_from(args).unwrap().command else {
                unreachable!()
            };
            assert_eq!((args.limit, args.max_passages), expected);
        }
    }

    #[test]
    fn search_output_flags_are_mutually_exclusive() {
        let flags = ["--compact", "--full", "--debug", "--json"];
        for (i, flag) in flags.iter().enumerate() {
            for other in &flags[i + 1..] {
                let err = Cli::try_parse_from(["den", "search", "q", flag, other]).unwrap_err();
                assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
            }
        }
    }

    #[test]
    fn search_has_file_limits_and_no_placeholder_modes() {
        assert!(Cli::try_parse_from(["den", "search", "test", "--mode", "lexical"]).is_err());
        assert!(Cli::try_parse_from(["den", "search", "test", "--limit", "0"]).is_err());
        assert!(Cli::try_parse_from(["den", "search", "test", "--max-passages", "2"]).is_ok());
    }
}
