//! Shared startup path for CLI requests. Retry connection establishment only.

#[cfg(feature = "bekko")]
mod server;

use crate::{
    ipc::{exchange, Client, Endpoint},
    DaemonRequest,
};
use anyhow::{bail, Context, Result};
use std::{
    fs::{self, File, TryLockError},
    io::{Read, Seek},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const RETRY: Duration = Duration::from_millis(50);
const STARTUP: Duration = Duration::from_secs(600);

#[cfg(windows)]
fn isolate_worker_stdio() -> std::io::Result<()> {
    use std::{io, os::windows::io::AsRawHandle};
    use windows_sys::Win32::Foundation::{
        SetHandleInformation, ERROR_INVALID_HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
    };

    // Command redirects the worker's standard streams but CreateProcessW
    // also copies *every* inheritable handle. A stray copy of a CLI pipe
    // writer would delay EOF in the caller until the worker shuts down.
    for handle in [
        io::stdin().as_raw_handle(),
        io::stdout().as_raw_handle(),
        io::stderr().as_raw_handle(),
    ] {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            continue;
        }
        // SAFETY: only change the inherit flag on a process standard handle.
        // Command creates separate inheritable handles at spawn time.
        if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
            let error = io::Error::last_os_error();
            // A launcher may have already closed this standard stream.
            if error.raw_os_error() != Some(ERROR_INVALID_HANDLE as i32) {
                return Err(error);
            }
        }
    }
    Ok(())
}

const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Status {
    Ready,
    Busy,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Reply {
    status: Status,
    // Older workers only returned status.
    #[serde(default)]
    compatibility: Option<String>,
}

// Bump the protocol if requests or responses change incompatibly. A model
// upgrade must reach the new worker before the index fingerprint is checked.
fn compatibility() -> String {
    use den::models::{DEFAULT_REVISION, TOKENIZER_SHA256, WEIGHTS_SHA256};
    format!(
        "1:{}:{DEFAULT_REVISION}:{WEIGHTS_SHA256}:{TOKENIZER_SHA256}:{}",
        env!("CARGO_PKG_VERSION"),
        den::index::ENCODING
    )
}

async fn probe(client: Client) -> Result<Reply> {
    // A full control request is interpreted as a search by old Unix workers.
    // Omit the query fields so they reject this probe without doing inference.
    exchange(client, &serde_json::json!({"method":"status"}))
        .await
        .context("invalid daemon status response. For an older worker, run `den daemon stop` and restart")
}

async fn probe_existing(endpoint: &Endpoint) -> Result<Option<Reply>> {
    tokio::time::timeout(PROBE_TIMEOUT, async {
        match endpoint.connect().await? {
            Some(client) => probe(client).await.map(Some),
            None => Ok(None),
        }
    })
    .await
    .context("daemon status timed out")?
}

pub async fn status(root: &Path, json: bool) -> Result<()> {
    let reply = probe_existing(&Endpoint::new(root)?)
        .await?
        .context("daemon is not running")?;
    if json {
        println!("{}", serde_json::json!({"status":reply.status}));
    } else {
        println!(
            "{}",
            match reply.status {
                Status::Ready => "ready",
                Status::Busy => "busy",
            }
        );
    }
    Ok(())
}

pub async fn start(root: PathBuf, foreground: bool) -> Result<()> {
    if foreground {
        #[cfg(feature = "bekko")]
        return server::run(root).await;
        #[cfg(not(feature = "bekko"))]
        bail!("starting the daemon requires building den with the bekko feature");
    }
    let client = connect(&root).await?;
    tokio::time::timeout(PROBE_TIMEOUT, probe(client))
        .await
        .context("daemon status timed out")??;
    Ok(())
}

// Called only under daemon.lock. Recheck after taking the lock so concurrent
// upgraders never shut down a worker another client has just started.
async fn reuse_or_stop(root: &Path, endpoint: &Endpoint) -> Result<bool> {
    let Some(reply) = probe_existing(endpoint).await? else {
        return Ok(false);
    };
    if reply.compatibility.as_deref() == Some(&compatibility()) {
        return Ok(true);
    }
    stop(root).await.context("retire incompatible den worker")?;
    Ok(false)
}

pub async fn stop(root: &Path) -> Result<()> {
    let endpoint = Endpoint::new(root)?;
    let client = endpoint.connect().await?.context("daemon is not running")?;
    let reply: serde_json::Value = exchange(client, &DaemonRequest::control("shutdown")).await?;
    anyhow::ensure!(
        reply["status"] == "stopping",
        "daemon did not acknowledge shutdown"
    );
    // Older Unix workers can acknowledge before closing the listener.
    for _ in 0..100 {
        if endpoint.connect().await?.is_none() {
            return Ok(());
        }
        tokio::time::sleep(RETRY).await;
    }
    bail!("daemon acknowledged shutdown but remained ready")
}

async fn startup_lock(root: &Path, name: &str) -> Result<File> {
    let dir = root.join(".den");
    fs::create_dir_all(&dir)?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(name))?;
    let deadline = Instant::now() + STARTUP;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                tokio::time::sleep(RETRY).await;
            }
            Err(e) => return Err(e).context("wait for daemon startup lock"),
        }
    }
}

pub async fn connect(root: &Path) -> Result<Client> {
    let endpoint = Endpoint::new(root)?;
    if probe_existing(&endpoint)
        .await?
        .is_some_and(|r| r.compatibility.as_deref() == Some(&compatibility()))
    {
        if let Some(client) = endpoint.connect().await? {
            return Ok(client);
        }
    }
    anyhow::ensure!(
        cfg!(feature = "bekko"),
        "starting the daemon requires building den with the bekko feature"
    );

    // Keep automatic starts serialized until the new worker listens. A
    // concurrent foreground start owns only daemon.lock during initialization.
    let _launch = startup_lock(root, "daemon-start.lock").await?;
    let initializing = startup_lock(root, "daemon.lock").await?;
    if reuse_or_stop(root, &endpoint).await? {
        if let Some(client) = endpoint.connect().await? {
            return Ok(client);
        }
    }
    drop(initializing);
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["daemon", "start", "--foreground", "--repo"])
        .arg(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};
        isolate_worker_stdio().context("disable daemon inheritance of CLI standard streams")?;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe and needs no post-fork locks.
        // The worker must not receive terminal hangups or the client's Ctrl-C.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    // Never keep the launcher's terminal or pipes open. Still preserve a
    // child's early diagnostics until the launching command can report them.
    let mut diagnostics = tempfile::tempfile()?;
    command.stderr(diagnostics.try_clone()?);

    let deadline = Instant::now() + STARTUP;
    let mut child = command.spawn().context("start den daemon")?;
    loop {
        if let Some(client) = endpoint.connect().await? {
            return Ok(client);
        }
        if let Some(status) = child.try_wait()? {
            let mut message = Vec::new();
            diagnostics.rewind()?;
            diagnostics.take(8192).read_to_end(&mut message)?;
            bail!("daemon exited before becoming ready ({status}). {}\nRun `den daemon start --foreground` for diagnostics", String::from_utf8_lossy(&message).trim());
        }
        if Instant::now() >= deadline {
            bail!("daemon startup timed out. Run `den daemon start --foreground` for diagnostics");
        }
        tokio::time::sleep(RETRY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use interprocess::local_socket::tokio::prelude::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[tokio::test]
    async fn legacy_worker_is_retired_before_search() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join(".den")).unwrap();
        let endpoint = Endpoint::new(tmp.path()).unwrap();
        let listener = endpoint.listen().unwrap();
        let legacy = async move {
            for (method, status) in [("status", "busy"), ("shutdown", "stopping")] {
                let mut stream = listener.accept().await.unwrap();
                let mut request = String::new();
                BufReader::new(&mut stream)
                    .read_line(&mut request)
                    .await
                    .unwrap();
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&request).unwrap()["method"],
                    method
                );
                stream
                    .write_all(format!("{{\"status\":\"{status}\"}}\n").as_bytes())
                    .await
                    .unwrap();
            }
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(reuse_or_stop(tmp.path(), &endpoint), legacy)
        })
        .await
        .unwrap();
        assert!(!result.unwrap());
    }

    #[tokio::test]
    async fn probe_requires_a_valid_status_reply_and_never_sends_a_search() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join(".den")).unwrap();
        let endpoint = Endpoint::new(tmp.path()).unwrap();
        let listener = endpoint.listen().unwrap();
        for (reply, expected) in [
            ("{\"status\":\"ready\"}\n", Some(Status::Ready)),
            ("{\"status\":\"busy\"}\n", Some(Status::Busy)),
            ("{\"status\":\"stopping\"}\n", None),
            ("{\"results\":[]}\n", None),
            ("{\"status\":\"ready\"}", None),
            // Older workers reject probes with missing query fields by
            // closing the stream without a response.
            ("", None),
        ] {
            let server = async {
                let mut stream = listener.accept().await.unwrap();
                let mut request = String::new();
                BufReader::new(&mut stream)
                    .read_line(&mut request)
                    .await
                    .unwrap();
                assert_eq!(request, "{\"method\":\"status\"}\n");
                stream.write_all(reply.as_bytes()).await.unwrap();
            };
            let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(probe_existing(&endpoint), server)
            })
            .await
            .unwrap();
            match expected {
                Some(status) => assert_eq!(result.unwrap().unwrap().status, status),
                None => assert!(result.unwrap_err().to_string().contains("den daemon stop")),
            }
        }
    }
}
