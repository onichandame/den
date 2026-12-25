//! Serve control requests while a single job uses the model and index.

use crate::{
    ipc::{self, DaemonError, Endpoint},
    SearchReply,
};
use anyhow::{ensure, Context, Result};
use den::{
    database,
    embedding::Bekko,
    index::{RefreshOptions, MAX_THREADS},
    models::{select_reference, Bundle, ModelStore, DEFAULT_REVISION},
    source::DocumentCache,
};
use interprocess::local_socket::tokio::{prelude::*, Listener, Stream};
use rayon::{ThreadPool, ThreadPoolBuilder};
use serde::Deserialize;
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    task::JoinSet,
    time::Instant,
};

pub(super) async fn run(
    root: PathBuf,
    data_dir: Option<PathBuf>,
    runtime: Option<PathBuf>,
) -> Result<()> {
    let endpoint = Endpoint::new(&root)?;
    // A manual foreground start can race an automatic start. Only the
    // lock owner may load a model and reclaim a stale Unix socket.
    let initializing = super::startup_lock(&root, "daemon.lock").await?;
    if super::probe_existing(&endpoint).await?.is_some() {
        return Ok(());
    }
    let store = ModelStore::new(data_dir.as_deref())?;
    let reference = select_reference(&store, Some(&root), None)?;
    eprintln!("Preparing pinned model and tokenizer");
    let bundle = Bundle::discover()?;
    let files = match &bundle {
        Some(bundle) if reference.revision == DEFAULT_REVISION => bundle.model()?,
        _ => store.local(&reference)?,
    };
    eprintln!("Preparing ONNX Runtime");
    let runtime = match runtime {
        Some(path) => path,
        None => match &bundle {
            Some(bundle) => bundle.runtime()?,
            None => store
                .runtime()
                .context("install the full den archive or run `den model fetch`")?,
        },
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
        model,
        workers: Mutex::new(None),
        documents: Arc::default(),
        root,
        pool,
        reference: files.reference,
        model_sha256: files.model_sha256,
    };
    serve(listener, Arc::new(state)).await
}

async fn handle_daemon(request: DaemonRequestOwned, state: &DaemonState) -> Result<Vec<u8>> {
    ensure!(request.method == "search", "unsupported daemon request");
    let workers = state.workers(request.threads)?;
    let mut snapshot = den::index::refresh(
        &state.pool,
        &state.root,
        &state.reference,
        RefreshOptions {
            model_sha256: Some(&state.model_sha256),
            workers: workers.as_deref(),
            chunk_tokens: request.chunk_tokens,
            overlap: request.overlap,
        },
        |tokens, overlap| state.model.chunker(tokens, overlap),
        |text| {
            let embedding = state.model.embed(text)?;
            ensure!(!embedding.truncated, "embedding input was truncated");
            Ok(embedding.vector)
        },
    )
    .await?;
    snapshot.cache = Some(state.documents.clone());
    let embedding = state.model.embed(&request.query)?;
    let response = den::search::search_with_options(
        &state.pool,
        &snapshot,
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
    if !response.stale_paths.is_empty() {
        den::index::invalidate_refresh(&state.pool).await?;
    }
    Ok(serde_json::to_vec(&SearchReply {
        refreshed: true,
        response,
    })?)
}

struct DaemonState {
    model: Bekko,
    documents: Arc<Mutex<DocumentCache>>,
    workers: Mutex<Option<Arc<ThreadPool>>>,
    root: PathBuf,
    pool: sqlx::SqlitePool,
    reference: den::models::ModelRef,
    model_sha256: String,
}

impl DaemonState {
    // Worker count is per request. Resizing the CPU pool does not invalidate
    // the session, tokenizer or the index.
    fn workers(&self, requested: Option<u8>) -> Result<Option<Arc<ThreadPool>>> {
        let count = requested.map(usize::from).unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map_or(1, usize::from)
                .min(MAX_THREADS)
        });
        ensure!(
            (1..=MAX_THREADS).contains(&count),
            "threads must be 1..={MAX_THREADS}"
        );
        if count == 1 {
            return Ok(None);
        }
        let mut workers = self.workers.lock().unwrap();
        if workers
            .as_ref()
            .is_none_or(|pool| pool.current_num_threads() != count)
        {
            *workers = Some(Arc::new(
                ThreadPoolBuilder::new().num_threads(count).build()?,
            ));
        }
        Ok(workers.clone())
    }
}

#[derive(Debug, Deserialize)]
struct DaemonRequestOwned {
    method: String,
    query: String,
    limit: usize,
    max_passages: usize,
    path: Option<String>,
    json: bool,
    threads: Option<u8>,
    chunk_tokens: Option<u16>,
    overlap: Option<u16>,
}

#[derive(Deserialize)]
#[serde(tag = "method", rename_all = "lowercase")]
enum Control {
    Status,
    Shutdown,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Request {
    Control(Control),
    Job(DaemonRequestOwned),
}

const CLIENT_IO_TIMEOUT: Duration = Duration::from_secs(15);

// One request per connection. A slow or abandoned client must not prevent
// other clients from probing the worker or receiving their own results.
async fn read_request(mut stream: Stream) -> Option<(Stream, Request)> {
    let mut line = String::new();
    let mut reader = BufReader::new(&mut stream);
    tokio::time::timeout(CLIENT_IO_TIMEOUT, reader.read_line(&mut line))
        .await
        .ok()?
        .ok()?;
    if !line.ends_with('\n') {
        return None;
    }
    Some((stream, serde_json::from_str(&line).ok()?))
}

async fn write_reply(mut stream: Stream, mut output: Vec<u8>) {
    output.push(b'\n');
    let _ = tokio::time::timeout(CLIENT_IO_TIMEOUT, stream.write_all(&output)).await;
}

async fn serve(listener: Listener, state: Arc<DaemonState>) -> Result<()> {
    const IDLE: Duration = Duration::from_secs(30 * 60);
    const MAX_CLIENTS: usize = 64;
    let mut deadline = Instant::now() + IDLE;
    let mut reading = JoinSet::new();
    let mut writing = JoinSet::new();
    let mut pending = VecDeque::<(Stream, DaemonRequestOwned)>::new();
    let mut running = JoinSet::new();
    let mut shutdown = None;
    loop {
        // Only one operation at a time touches the index and model. Keep the
        // socket loop responsive while Git and ONNX run synchronous work.
        if running.is_empty() {
            if let Some((stream, request)) = pending.pop_front() {
                let state = state.clone();
                running.spawn_blocking(move || {
                    let result =
                        tokio::runtime::Handle::current().block_on(handle_daemon(request, &state));
                    (stream, result)
                });
            } else if writing.is_empty() {
                if let Some(stream) = shutdown.take() {
                    drop(listener);
                    state.pool.close().await;
                    ipc::acknowledge_shutdown(stream).await?;
                    return Ok(());
                }
            }
        }
        let clients = reading.len() + pending.len() + running.len() + writing.len();
        tokio::select! {
            biased;
            Some(done) = running.join_next() => {
                let (stream, result) = done?;
                let output = match result {
                    Ok(output) => output,
                    Err(error) => serde_json::to_vec(&DaemonError { error: format!("{error:#}") })?,
                };
                writing.spawn(write_reply(stream, output));
                deadline = Instant::now() + IDLE;
            }
            Some(done) = writing.join_next() => done?,
            _ = tokio::time::sleep_until(deadline), if running.is_empty() && shutdown.is_none() => return Ok(()),
            Some(done) = reading.join_next() => {
                let Some((stream, request)) = done? else { continue };
                match request {
                    Request::Control(Control::Status) => {
                        // Observation alone must not prevent idle expiry.
                        let status = if running.is_empty() { super::Status::Ready } else { super::Status::Busy };
                        writing.spawn(write_reply(stream, serde_json::to_vec(&super::Reply {status})?));
                    }
                    Request::Control(Control::Shutdown) => {
                        // Finish queued jobs and replies, not half-open connections.
                        shutdown = Some(stream);
                        reading.shutdown().await;
                    }
                    Request::Job(request) => pending.push_back((stream, request)),
                }
            }
            stream = listener.accept(), if shutdown.is_none() && clients < MAX_CLIENTS => {
                reading.spawn(read_request(stream?));
            }
        }
    }
}
