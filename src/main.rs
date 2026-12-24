#[cfg(any(unix, test))]
mod preview;

#[cfg(unix)]
use anyhow::Context;
use anyhow::Result;
use clap::{Args, Parser, Subcommand};
use den::models::{select_reference, ModelStore};
#[cfg(unix)]
use den::{database, search::Response as SearchResponse, source::repository};
#[cfg(unix)]
use interprocess::local_socket::{
    tokio::{prelude::*, Stream as LocalSocketStream},
    GenericFilePath, ListenerOptions, ToFsName,
};
#[cfg(unix)]
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::{
    path::Path,
    process::{Command as ProcessCommand, Stdio},
    time::{Duration, Instant},
};
use std::{path::PathBuf, process::ExitCode};
#[cfg(unix)]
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
        #[cfg(unix)]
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
        #[cfg(unix)]
        Command::Search(args) => search(args).await?,
        #[cfg(unix)]
        Command::Daemon { command } => daemon(command).await?,
        #[cfg(unix)]
        Command::Status(args) => daemon_status(args.repo.map(PathBuf::from)).await?,
        #[cfg(not(unix))]
        _ => anyhow::bail!(
            "this build supports only model commands. Indexing, search, hooks and daemon commands require a Unix daemon"
        ),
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

#[cfg(unix)]
async fn daemon_status(repo: Option<PathBuf>) -> Result<()> {
    let root = repository(repo.as_deref())?;
    LocalSocketStream::connect(socket_name(&socket_path(&root))?)
        .await
        .context("daemon is not running")?;
    println!("ready");
    Ok(())
}

#[cfg(all(unix, feature = "bekko"))]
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
    if let Ok(summary) = try_daemon_index(&socket_path(&root), &request).await {
        return Ok(summary);
    }
    let current = std::env::current_exe()?;
    let mut command = ProcessCommand::new(current);
    command
        .args(["daemon", "start", "--foreground", "--repo"])
        .arg(&root)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .stdin(Stdio::null());
    if let Some(data_dir) = &args.data_dir {
        command.args(["--data-dir"]).arg(data_dir);
    }
    if let Some(runtime) = &args.runtime {
        command.args(["--runtime"]).arg(runtime);
    }
    let _child = command.spawn().context("start den daemon")?;
    for _ in 0..600 {
        if let Ok(summary) = try_daemon_index(&socket_path(&root), &request).await {
            return Ok(summary);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    anyhow::bail!(
        "daemon did not become ready at {}; run `den daemon start --foreground` for diagnostics",
        socket_path(&root).display()
    )
}

#[cfg(all(unix, not(feature = "bekko")))]
async fn index_via_daemon(_: IndexArgs) -> Result<den::index::Summary> {
    anyhow::bail!("index encoding requires building den with the bekko feature")
}

#[cfg(all(unix, feature = "bekko"))]
async fn search(args: SearchArgs) -> Result<()> {
    let started = Instant::now();
    let root = repository(args.repo.as_deref())?;
    let socket = socket_path(&root);
    if let Ok(response) = try_daemon_search(&root, &args).await {
        return print_response(&response, &args, started.elapsed(), &root);
    }
    let current = std::env::current_exe()?;
    let mut command = ProcessCommand::new(current);
    command
        .args(["daemon", "start", "--foreground", "--repo"])
        .arg(&root)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .stdin(Stdio::null());
    if let Some(data_dir) = &args.data_dir {
        command.args(["--data-dir"]).arg(data_dir);
    }
    if let Some(runtime) = &args.runtime {
        command.args(["--runtime"]).arg(runtime);
    }
    let _child = command.spawn().context("start den daemon")?;
    // Model/session loading can take several seconds on the first request.
    for _ in 0..600 {
        if let Ok(response) = try_daemon_search(&root, &args).await {
            return print_response(&response, &args, started.elapsed(), &root);
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    anyhow::bail!(
        "daemon did not become ready at {}; run `den daemon start --foreground` for diagnostics",
        socket.display()
    )
}

#[cfg(unix)]
async fn try_daemon_search(root: &Path, args: &SearchArgs) -> Result<SearchResponse> {
    let mut stream = LocalSocketStream::connect(socket_name(&socket_path(root))?).await?;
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
    stream
        .write_all(serde_json::to_string(&request)?.as_bytes())
        .await?;
    stream.write_all(b"\n").await?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).await?;
    Ok(serde_json::from_str(&line)?)
}

#[cfg(unix)]
async fn try_daemon_index(
    socket: &Path,
    request: &DaemonRequest<'_>,
) -> Result<den::index::Summary> {
    let mut stream = LocalSocketStream::connect(socket_name(socket)?).await?;
    stream
        .write_all(serde_json::to_string(request)?.as_bytes())
        .await?;
    stream.write_all(b"\n").await?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).await?;
    Ok(serde_json::from_str::<IndexResponse>(&line)?.summary)
}

#[cfg(unix)]
async fn daemon(command: DaemonCommand) -> Result<()> {
    match command {
        DaemonCommand::Start {
            repo,
            data_dir,
            runtime,
            ..
        } => daemon_start(repo, data_dir, runtime).await,
        DaemonCommand::Stop { repo } => {
            daemon_send(
                repo,
                DaemonRequest {
                    method: "shutdown",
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
                },
            )
            .await
        }
        DaemonCommand::Status { repo } => daemon_status(repo).await,
    }
}

#[cfg(unix)]
async fn daemon_start(
    repo: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    runtime: Option<PathBuf>,
) -> Result<()> {
    let root = repository(repo.as_deref())?;
    let socket = socket_path(&root);
    if LocalSocketStream::connect(socket_name(&socket)?)
        .await
        .is_ok()
    {
        return Ok(());
    }
    if socket.exists() {
        std::fs::remove_file(&socket)?;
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
    let listener = ListenerOptions::new()
        .name(socket_name(&socket)?)
        .try_overwrite(true)
        .create_tokio()?;
    let state = std::sync::Arc::new(DaemonState {
        model: std::sync::Arc::new(std::sync::Mutex::new(model)),
        root,
        pool,
        reference: files.reference,
        tokenizer: files.tokenizer,
    });
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::mpsc::unbounded_channel();
    let (activity_tx, mut activity_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut idle_deadline = Instant::now() + Duration::from_secs(30 * 60);
    loop {
        let idle_wait = idle_deadline.saturating_duration_since(Instant::now());
        tokio::select! {
            result = listener.accept() => {
                let stream = result?;
                let state = state.clone();
                let shutdown_tx = shutdown_tx.clone();
                let activity_tx = activity_tx.clone();
                let _ = handle_daemon(stream, state, shutdown_tx, activity_tx).await;
            }
            Some(()) = shutdown_rx.recv() => break,
            Some(()) = activity_rx.recv() => {
                idle_deadline = Instant::now() + Duration::from_secs(30 * 60);
            }
            _ = tokio::time::sleep(idle_wait) => break,
        }
    }
    let _ = std::fs::remove_file(&socket);
    Ok(())
}

#[cfg(unix)]
async fn daemon_send(repo: Option<PathBuf>, request: DaemonRequest<'_>) -> Result<()> {
    let root = repository(repo.as_deref())?;
    let socket = socket_path(&root);
    let mut stream = LocalSocketStream::connect(socket_name(&socket)?).await?;
    stream
        .write_all(serde_json::to_string(&request)?.as_bytes())
        .await?;
    stream.write_all(b"\n").await?;
    let mut response = String::new();
    BufReader::new(stream).read_line(&mut response).await?;
    if request.method == "shutdown" {
        for _ in 0..100 {
            if LocalSocketStream::connect(socket_name(&socket)?)
                .await
                .is_err()
            {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        anyhow::bail!(
            "daemon acknowledged shutdown but socket remained ready at {}",
            socket.display()
        );
    }
    Ok(())
}

#[cfg(unix)]
async fn handle_daemon(
    stream: LocalSocketStream,
    state: std::sync::Arc<DaemonState>,
    shutdown_tx: tokio::sync::mpsc::UnboundedSender<()>,
    activity_tx: tokio::sync::mpsc::UnboundedSender<()>,
) -> Result<()> {
    let (reader, mut writer) = tokio::io::split(stream);
    let mut line = String::new();
    BufReader::new(reader).read_line(&mut line).await?;
    let request: DaemonRequestOwned = serde_json::from_str(&line)?;
    let _ = activity_tx.send(());
    if request.method == "shutdown" {
        writer.write_all(b"{\"status\":\"stopping\"}\n").await?;
        let _ = shutdown_tx.send(());
        return Ok(());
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
        let output = serde_json::to_string(&IndexResponse { summary })?;
        writer.write_all(output.as_bytes()).await?;
        writer.write_all(b"\n").await?;
        return Ok(());
    }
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
    let output = serde_json::to_string(&response)?;
    writer.write_all(output.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    Ok(())
}

#[cfg(unix)]
struct DaemonState {
    model: std::sync::Arc<std::sync::Mutex<den::embedding::Bekko>>,
    root: PathBuf,
    pool: sqlx::SqlitePool,
    reference: den::models::ModelRef,
    tokenizer: PathBuf,
}

#[cfg(unix)]
struct DaemonEncoder {
    model: std::sync::Arc<std::sync::Mutex<den::embedding::Bekko>>,
}

#[cfg(unix)]
impl den::index::Encoder for DaemonEncoder {
    fn encode(&mut self, text: &str) -> Result<Vec<f32>> {
        self.model
            .lock()
            .unwrap()
            .embed(text)
            .map(|result| result.vector)
    }
}

#[cfg(unix)]
fn socket_path(root: &Path) -> PathBuf {
    root.join(".den/daemon.sock")
}

#[cfg(unix)]
fn socket_name(path: &Path) -> Result<interprocess::local_socket::Name<'static>> {
    path.to_str()
        .context("daemon socket path is not UTF-8")?
        .to_owned()
        .to_fs_name::<GenericFilePath>()
        .context("create local socket name")
}

#[cfg(unix)]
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

#[cfg(all(unix, not(feature = "bekko")))]
async fn search(_: SearchArgs) -> Result<()> {
    anyhow::bail!("search requires building den with the bekko feature")
}

#[cfg(unix)]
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

#[cfg(unix)]
#[derive(Debug, Deserialize)]
struct DaemonRequestOwned {
    method: String,
    query: String,
    limit: usize,
    #[serde(default = "default_max_passages")]
    max_passages: usize,
    path: Option<String>,
    #[allow(dead_code)]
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

#[cfg(unix)]
fn default_threads() -> u16 {
    1
}
#[cfg(unix)]
fn default_max_passages() -> usize {
    3
}
#[cfg(unix)]
fn default_chunk_tokens() -> u16 {
    240
}
#[cfg(unix)]
fn default_overlap() -> u16 {
    32
}

#[cfg(unix)]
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
