mod ipc;
mod preview;
mod worker;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};
use den::{
    models::{select_reference, ModelStore},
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
    about = "Local-first semantic search and Git index management",
    long_about = "Den indexes Git-tracked knowledge files locally and provides\n\
                  semantic search for agents and users. The index is a\n\
                  rebuildable derivative; Git remains the source of truth.",
    arg_required_else_help = true,
    disable_help_subcommand = false
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Download or list persistent, commit-pinned local models.
    Model {
        #[command(subcommand)]
        command: ModelCommand,
    },
    /// Install or inspect the repository pre-commit hook.
    InstallHook(InstallHookArgs),

    /// Index tracked knowledge files from the current checkout or staged tree.
    Index(IndexArgs),

    /// Search the local index and print ranked document excerpts.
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
    /// Prepare the pinned Bekko assets.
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
struct InstallHookArgs {
    /// Repository root. Defaults to discovery from the current directory.
    #[arg(long, value_name = "PATH")]
    repo: Option<String>,

    /// Replace an existing den-managed hook instead of refusing to overwrite it.
    #[arg(long)]
    force: bool,
}

#[derive(Debug, Args)]
struct IndexArgs {
    /// Read exact staged blobs instead of worktree files.
    #[arg(long, conflicts_with = "all")]
    staged: bool,

    /// Re-index all files selected by the den Git attribute.
    #[arg(long)]
    all: bool,

    /// Repository root. Defaults to discovery from the current directory.
    #[arg(long, value_name = "PATH")]
    repo: Option<String>,

    /// Print machine-readable JSON instead of terminal progress output.
    #[arg(long)]
    json: bool,

    /// Persistent model data root; defaults to the standard user data directory.
    #[arg(long)]
    data_dir: Option<PathBuf>,

    /// ONNX Runtime shared library. If omitted, use the unique runtime under the den data directory.
    #[arg(long)]
    runtime: Option<PathBuf>,

    /// CPU inference threads.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..))]
    threads: u16,

    /// Maximum content tokens per chunk, excluding model special tokens.
    #[arg(long, default_value_t = 240, value_parser = clap::value_parser!(u16).range(8..=510))]
    chunk_tokens: u16,

    /// Target overlap budget for adjacent chunks; must be below min(256, chunk-tokens).
    #[arg(long, default_value_t = 32)]
    overlap: u16,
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

    /// ONNX Runtime shared library override. Normally downloaded automatically.
    #[arg(long)]
    runtime: Option<PathBuf>,

    /// CPU inference threads.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..))]
    threads: u16,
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
                let files = store.ensure(&reference)?;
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
                        store.root().display()
                    );
                }
            }
            ModelCommand::List { data_dir, json } => {
                let installed = ModelStore::new(data_dir.as_deref())?.installed()?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&installed)?);
                } else {
                    for reference in installed {
                        println!("{}@{}", reference.model, reference.revision);
                    }
                }
            }
        },
        Command::InstallHook(args) => {
            let root = repository(args.repo.as_deref().map(Path::new))?;
            den::hook::install(&root, args.force)?;
        }
        Command::Index(args) => {
            let json = args.json;
            let summary = index_via_daemon(args).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&summary)?);
            } else {
                println!(
                    "Indexed {} files / {} chunks ({}) in {} ms",
                    summary.files, summary.chunks, summary.source, summary.elapsed_ms
                );
                println!("Files: +{} ~{} -{}, {} unchanged | Vectors: {} encoded, {} reused | Text splitter: {} files",
                    summary.added, summary.updated, summary.deleted, summary.unchanged, summary.embedded, summary.reused, summary.text_files);
            }
        }
        Command::Search(args) => search(args).await?,
        Command::Daemon { command } => daemon(command).await?,
        Command::Status(args) => {
            worker::status(&repository(args.repo.as_deref().map(Path::new))?, args.json).await?
        }
    }
    Ok(())
}

async fn index_via_daemon(args: IndexArgs) -> Result<den::index::Summary> {
    let root = repository(args.repo.as_deref().map(Path::new))?;
    let request = DaemonRequest {
        method: "index",
        query: "",
        limit: 0,
        max_passages: 3,
        path: None,
        json: args.json,
        staged: args.staged,
        index_file: args
            .staged
            .then(|| den::source::git_path(&root, &["--git-path", "index"]))
            .transpose()?,
        all: args.all,
        threads: args.threads,
        chunk_tokens: args.chunk_tokens,
        overlap: args.overlap,
    };
    let client = worker::connect(&root, args.data_dir.as_deref(), args.runtime.as_deref()).await?;
    Ok(ipc::exchange::<IndexResponse>(client, &request)
        .await?
        .summary)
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
        staged: false,
        index_file: None,
        all: false,
        threads: args.threads,
        chunk_tokens: 240,
        overlap: 32,
    };
    let client = worker::connect(&root, args.data_dir.as_deref(), args.runtime.as_deref()).await?;
    let response = ipc::exchange(client, &request).await?;
    print_response(&response, &args, started.elapsed(), &root)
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
            "warning: {} stale result(s) were filtered; run `den index`",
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
    staged: bool,
    index_file: Option<PathBuf>,
    all: bool,
    threads: u16,
    chunk_tokens: u16,
    overlap: u16,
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
            staged: false,
            index_file: None,
            all: false,
            threads: 1,
            chunk_tokens: 240,
            overlap: 32,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct IndexResponse {
    summary: den::index::Summary,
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
    fn open_is_not_a_supported_command() {
        assert!(Cli::try_parse_from(["den", "open", "decisions.md"]).is_err());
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
