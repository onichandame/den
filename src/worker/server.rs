//! Serve control requests while a single job uses the model and index.

use crate::{
    ipc::{self, DaemonError, Endpoint},
    IndexResponse,
};
use anyhow::{ensure, Context, Result};
use den::{
    database,
    models::{select_reference, ModelStore},
};
use interprocess::local_socket::tokio::{prelude::*, Listener, Stream};
use serde::Deserialize;
use std::{collections::VecDeque, path::PathBuf, sync::Arc, time::Duration};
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
    serve(listener, Arc::new(state)).await
}

async fn handle_daemon(request: DaemonRequestOwned, state: &DaemonState) -> Result<Vec<u8>> {
    if request.method == "index" {
        let options = den::index::Options {
            repo: Some(state.root.clone()),
            staged: request.staged,
            index_file: request.index_file,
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

struct DaemonState {
    model: std::sync::Arc<std::sync::Mutex<den::embedding::Bekko>>,
    root: PathBuf,
    pool: sqlx::SqlitePool,
    reference: den::models::ModelRef,
    tokenizer: PathBuf,
}

struct DaemonEncoder {
    model: std::sync::Arc<std::sync::Mutex<den::embedding::Bekko>>,
}

impl den::index::Encoder for DaemonEncoder {
    fn encode(&mut self, text: &str) -> Result<Vec<f32>> {
        self.model
            .lock()
            .unwrap()
            .embed(text)
            .map(|result| result.vector)
    }
}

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
    index_file: Option<PathBuf>,
    #[serde(default)]
    all: bool,
    #[serde(default = "default_threads")]
    threads: u16,
    #[serde(default = "default_chunk_tokens")]
    chunk_tokens: u16,
    #[serde(default = "default_overlap")]
    overlap: u16,
}

fn default_threads() -> u16 {
    1
}
fn default_max_passages() -> usize {
    3
}
fn default_chunk_tokens() -> u16 {
    240
}
fn default_overlap() -> u16 {
    32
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
