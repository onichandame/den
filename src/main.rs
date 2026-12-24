mod ipc;
mod preview;
mod worker;

use anyhow::{ensure, Context, Result};
use clap::{Args, Parser, Subcommand};
#[cfg(feature = "bekko")]
use den::database;
use den::{
    models::{select_reference, ModelStore},
    search::Response as SearchResponse,
    source::repository,
};
#[cfg(any(feature = "bekko", test))]
use interprocess::local_socket::tokio::prelude::*;
#[cfg(all(windows, feature = "bekko"))]
use interprocess::local_socket::tokio::Stream as LocalSocketStream;
use ipc::{Client, Endpoint};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, Instant},
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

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

    /// Report local index state and whether it is stale relative to Git.
    Status(StatusArgs),
}

#[derive(Debug, Subcommand)]
enum DaemonCommand {
    /// Start the worker; foreground is intended for debugging and supervision.
    Start {
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[arg(long)]
        runtime: Option<PathBuf>,
        #[arg(long)]
        foreground: bool,
    },
    /// Stop the worker for this repository.
    Stop {
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Report whether the worker socket is reachable.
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
        #[cfg(unix)]
        Command::InstallHook(args) => install_hook(args)?,
        #[cfg(windows)]
        Command::InstallHook(_) => anyhow::bail!("install-hook is not yet supported on Windows"),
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
        Command::Status(args) => daemon_status(args.repo.map(PathBuf::from)).await?,
    }
    Ok(())
}

#[cfg(unix)]
fn install_hook(args: InstallHookArgs) -> Result<()> {
    let root = repository(args.repo.as_deref().map(Path::new))?;
    let hook = root.join(".git/hooks/pre-commit");
    let binary = std::env::current_exe()?;
    let marker = "# den-managed-pre-commit-v1";
    let binary = binary.to_string_lossy().replace('\'', "'\\''");
    let script = format!(
        "#!/bin/sh\nset -eu\n{marker}\nexec '{binary}' index --staged --repo \"$(git rev-parse --show-toplevel)\"\n"
    );
    if hook.exists() {
        let existing = std::fs::read_to_string(&hook).unwrap_or_default();
        if existing.contains(marker) {
            println!(
                "den pre-commit hook is already installed at {}",
                hook.display()
            );
        } else {
            println!(
                "Existing hook found at {}; add this script manually:\n\n{}",
                hook.display(),
                script
            );
        }
        return Ok(());
    }
    std::fs::create_dir_all(hook.parent().context("missing hook parent")?)?;
    std::fs::write(&hook, script)?;
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&hook)?.permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&hook, permissions)?;
    }
    println!("installed den pre-commit hook at {}", hook.display());
    Ok(())
}

async fn daemon_status(repo: Option<PathBuf>) -> Result<()> {
    let root = repository(repo.as_deref())?;
    let client = Endpoint::new(&root)?
        .connect()
        .await?
        .context("daemon is not running")?;
    check_ready(client).await?;
    println!("ready");
    Ok(())
}

async fn check_ready(client: Client) -> Result<()> {
    // Unix status historically probes by connecting and immediately closing.
    // A Windows pipe client must wait for accept before disconnecting.
    if cfg!(windows) {
        let reply: serde_json::Value = exchange(client, &DaemonRequest::control("status")).await?;
        ensure!(reply["status"] == "ready", "unexpected daemon status");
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
        all: args.all,
        threads: args.threads,
        chunk_tokens: args.chunk_tokens,
        overlap: args.overlap,
    };
    let client = worker::connect(&root, args.data_dir.as_deref(), args.runtime.as_deref()).await?;
    Ok(exchange::<IndexResponse>(client, &request).await?.summary)
}

async fn search(args: SearchArgs) -> Result<()> {
    let started = Instant::now();
    let root = repository(args.repo.as_deref())?;
    let request = DaemonRequest {
        method: "search",
        query: &args.query,
        limit: args.limit,
        max_passages: args.max_passages,
        path: args.path.clone(),
        // The worker uses this existing field to request complete merged ranges.
        // Formatting (including JSON serialization) stays in the client.
        json: args.json || args.full || args.debug,
        staged: false,
        all: false,
        threads: args.threads,
        chunk_tokens: 240,
        overlap: 32,
    };
    let client = worker::connect(&root, args.data_dir.as_deref(), args.runtime.as_deref()).await?;
    let response = exchange(client, &request).await?;
    print_response(&response, &args, started.elapsed(), &root)
}

#[derive(Deserialize, Serialize)]
struct DaemonError {
    error: String,
}

// Once a write starts the worker may already have committed an index update.
// Propagate any error to the caller without reconnecting or replaying it.
async fn exchange<T: serde::de::DeserializeOwned>(
    mut client: Client,
    request: &DaemonRequest<'_>,
) -> Result<T> {
    let mut encoded = serde_json::to_vec(request)?;
    encoded.push(b'\n');
    client.write_all(&encoded).await?;
    let mut line = String::new();
    BufReader::new(client).read_line(&mut line).await?;
    ensure!(
        line.ends_with('\n'),
        "daemon closed without a complete response"
    );
    if let Ok(e) = serde_json::from_str::<DaemonError>(&line) {
        anyhow::bail!("{}", e.error);
    }
    Ok(serde_json::from_str(&line)?)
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
            if cfg!(windows) && !foreground {
                return check_ready(
                    worker::connect(&root, data_dir.as_deref(), runtime.as_deref()).await?,
                )
                .await;
            }
            daemon_start(root, data_dir, runtime).await
        }
        DaemonCommand::Stop { repo } => {
            let root = repository(repo.as_deref())?;
            let endpoint = Endpoint::new(&root)?;
            let client = endpoint.connect().await?.context("daemon is not running")?;
            let reply: serde_json::Value =
                exchange(client, &DaemonRequest::control("shutdown")).await?;
            ensure!(
                reply["status"] == "stopping",
                "daemon did not acknowledge shutdown"
            );
            // Also wait for older Unix daemons which acknowledge before closing.
            for _ in 0..100 {
                if endpoint.connect().await?.is_none() {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            anyhow::bail!("daemon acknowledged shutdown but remained ready")
        }
        DaemonCommand::Status { repo } => daemon_status(repo).await,
    }
}

#[cfg(not(feature = "bekko"))]
async fn daemon_start(_: PathBuf, _: Option<PathBuf>, _: Option<PathBuf>) -> Result<()> {
    anyhow::bail!("starting the daemon requires building den with the bekko feature")
}

#[cfg(feature = "bekko")]
async fn daemon_start(
    root: PathBuf,
    data_dir: Option<PathBuf>,
    runtime: Option<PathBuf>,
) -> Result<()> {
    let endpoint = Endpoint::new(&root)?;
    // A manual foreground start can race an automatic start. Only the
    // lock owner may load a model and reclaim a stale Unix socket.
    let initializing = worker::startup_lock(&root, "daemon.lock").await?;
    if let Some(client) = endpoint.connect().await? {
        return check_ready(client).await;
    }
    let store = ModelStore::new(data_dir.as_deref())?;
    let reference = select_reference(&store, Some(&root), None)?;
    eprintln!("Preparing pinned model and tokenizer");
    let files = store.ensure(&reference)?;
    eprintln!("Preparing ONNX Runtime");
    let runtime = match runtime {
        Some(path) => path,
        None => store.ensure_runtime()?,
    };
    ort::init_from(
        runtime
            .canonicalize()?
            .to_str()
            .context("runtime path is not UTF-8")?,
    )
    .with_name("den-daemon")
    .commit()?;
    eprintln!("Loading embedding model");
    let model = den::embedding::Bekko::load(&files.model, &files.tokenizer, 1, 512, 384)?;
    let pool = database::open(&root.join(".den/index.sqlite")).await?;
    let listener = endpoint.listen().context("listen for daemon requests")?;
    // Only initialization requires serialization. Keeping this lock during
    // normal operation could make an immediate restart race process teardown.
    drop(initializing);
    let state = DaemonState {
        model: std::sync::Arc::new(std::sync::Mutex::new(model)),
        root,
        pool,
        reference: files.reference,
        tokenizer: files.tokenizer,
    };
    let idle = Duration::from_secs(30 * 60);
    let mut deadline = tokio::time::Instant::now() + idle;
    while let Ok(accepted) = tokio::time::timeout_at(deadline, listener.accept()).await {
        let mut stream = accepted?;
        let mut line = String::new();
        let mut reader = BufReader::new(&mut stream);
        let read = reader.read_line(&mut line);
        // A status probe on Unix closes without sending a request. Keep
        // malformed or stalled clients from taking down the listener.
        if !matches!(
            tokio::time::timeout(Duration::from_secs(15), read).await,
            Ok(Ok(_))
        ) || !line.ends_with('\n')
        {
            continue;
        }
        let Ok(request) = serde_json::from_str::<DaemonRequestOwned>(&line) else {
            continue;
        };
        if request.method == "shutdown" {
            drop(listener);
            state.pool.close().await;
            stream.write_all(b"{\"status\":\"stopping\"}\n").await?;
            // LocalSocketStream::flush is a no-op. Wait for the actual pipe
            // send buffer to drain before this process exits.
            #[cfg(windows)]
            {
                let LocalSocketStream::NamedPipe(pipe) = &stream;
                pipe.inner().flush().await?;
            }
            return Ok(());
        }
        let mut output = match handle_daemon(request, &state).await {
            Ok(output) => output,
            Err(error) => serde_json::to_vec(&DaemonError {
                error: format!("{error:#}"),
            })?,
        };
        output.push(b'\n');
        let _ = stream.write_all(&output).await;
        deadline = tokio::time::Instant::now() + idle;
    }
    Ok(())
}

#[cfg(feature = "bekko")]
async fn handle_daemon(request: DaemonRequestOwned, state: &DaemonState) -> Result<Vec<u8>> {
    if request.method == "status" {
        return Ok(br#"{"status":"ready"}"#.to_vec());
    }
    if request.method == "index" {
        let options = den::index::Options {
            repo: Some(state.root.clone()),
            staged: request.staged,
            all: request.all,
            json: request.json,
            data_dir: None,
            runtime: None,
            threads: usize::from(request.threads),
            chunk_tokens: usize::from(request.chunk_tokens),
            overlap: usize::from(request.overlap),
        };
        let encoder = Box::new(DaemonEncoder {
            model: state.model.clone(),
        });
        let summary = den::index::run_with_encoder(
            options,
            state.root.clone(),
            state.pool.clone(),
            state.reference.clone(),
            state.tokenizer.clone(),
            encoder,
        )
        .await?;
        return Ok(serde_json::to_vec(&IndexResponse { summary })?);
    }
    ensure!(request.method == "search", "unsupported daemon request");
    let embedding = state.model.lock().unwrap().embed(&request.query)?;
    let response = den::search::search_with_options(
        &state.pool,
        &state.root,
        request.query,
        &embedding.vector,
        den::search::SearchOptions {
            limit: request.limit,
            max_passages: request.max_passages,
            prefix: request.path.as_deref(),
            preview: !request.json,
        },
    )
    .await?;
    Ok(serde_json::to_vec(&response)?)
}

#[cfg(feature = "bekko")]
struct DaemonState {
    model: std::sync::Arc<std::sync::Mutex<den::embedding::Bekko>>,
    root: PathBuf,
    pool: sqlx::SqlitePool,
    reference: den::models::ModelRef,
    tokenizer: PathBuf,
}

#[cfg(feature = "bekko")]
struct DaemonEncoder {
    model: std::sync::Arc<std::sync::Mutex<den::embedding::Bekko>>,
}

#[cfg(feature = "bekko")]
impl den::index::Encoder for DaemonEncoder {
    fn encode(&mut self, text: &str) -> Result<Vec<f32>> {
        self.model
            .lock()
            .unwrap()
            .embed(text)
            .map(|result| result.vector)
    }
}

fn print_response(
    response: &SearchResponse,
    args: &SearchArgs,
    elapsed: Duration,
    root: &Path,
) -> Result<()> {
    use std::io::{ErrorKind, Write};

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
        if error.kind() == ErrorKind::BrokenPipe {
            return Ok(());
        }
        #[cfg(windows)]
        if error.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_NO_DATA as i32) {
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
            all: false,
            threads: 1,
            chunk_tokens: 240,
            overlap: 32,
        }
    }
}

#[cfg(feature = "bekko")]
#[derive(Debug, Deserialize)]
struct DaemonRequestOwned {
    method: String,
    query: String,
    limit: usize,
    #[serde(default = "default_max_passages")]
    max_passages: usize,
    path: Option<String>,
    json: bool,
    #[serde(default)]
    staged: bool,
    #[serde(default)]
    all: bool,
    #[serde(default = "default_threads")]
    threads: u16,
    #[serde(default = "default_chunk_tokens")]
    chunk_tokens: u16,
    #[serde(default = "default_overlap")]
    overlap: u16,
}

#[cfg(feature = "bekko")]
fn default_threads() -> u16 {
    1
}
#[cfg(feature = "bekko")]
fn default_max_passages() -> usize {
    3
}
#[cfg(feature = "bekko")]
fn default_chunk_tokens() -> u16 {
    240
}
#[cfg(feature = "bekko")]
fn default_overlap() -> u16 {
    32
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
    use clap::CommandFactory;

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
