//! Shared startup path for CLI requests. Retry connection establishment only.

use crate::ipc::{Client, Endpoint};
use anyhow::{bail, Context, Result};
use std::{
    fs::{self, File, TryLockError},
    io::{Read, Seek},
    path::Path,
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

pub async fn startup_lock(root: &Path, name: &str) -> Result<File> {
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

pub async fn connect(
    root: &Path,
    data_dir: Option<&Path>,
    runtime: Option<&Path>,
) -> Result<Client> {
    let endpoint = Endpoint::new(root)?;
    if let Some(client) = endpoint.connect().await? {
        return Ok(client);
    }

    anyhow::ensure!(
        cfg!(feature = "bekko"),
        "starting the daemon requires building den with the bekko feature"
    );

    // Keep automatic starts serialized until the new worker listens. A
    // concurrent foreground start owns only daemon.lock during initialization.
    let _launch = startup_lock(root, "daemon-start.lock").await?;
    let initializing = startup_lock(root, "daemon.lock").await?;
    if let Some(client) = endpoint.connect().await? {
        return Ok(client);
    }
    drop(initializing);
    let mut command = Command::new(std::env::current_exe()?);
    command
        // A partial commit may have a temporary Git index. Each staged
        // request supplies its own index, even when the worker stays warm.
        .env_remove("GIT_INDEX_FILE")
        .args(["daemon", "start", "--foreground", "--repo"])
        .arg(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    if let Some(path) = data_dir {
        command.arg("--data-dir").arg(path);
    }
    if let Some(path) = runtime {
        command.arg("--runtime").arg(path);
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};
        isolate_worker_stdio().context("disable daemon inheritance of CLI standard streams")?;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    // Inheriting a pipe here can keep a calling program waiting for EOF
    // until the worker exits. An anonymous file survives only as long as
    // these processes hold it. Keep interactive Unix startup progress.
    use std::io::IsTerminal;
    let mut diagnostics = None;
    if cfg!(unix) && std::io::stderr().is_terminal() {
        command.stderr(Stdio::inherit());
    } else {
        let file = tempfile::tempfile()?;
        command.stderr(file.try_clone()?);
        diagnostics = Some(file);
    }

    let deadline = Instant::now() + STARTUP;
    let mut child = command.spawn().context("start den daemon")?;
    loop {
        if let Some(client) = endpoint.connect().await? {
            return Ok(client);
        }
        if let Some(status) = child.try_wait()? {
            let mut message = Vec::new();
            if let Some(mut file) = diagnostics {
                file.rewind()?;
                file.take(8192).read_to_end(&mut message)?;
            }
            bail!("daemon exited before becoming ready ({status}). {}\nRun `den daemon start --foreground` for diagnostics", String::from_utf8_lossy(&message).trim());
        }
        if Instant::now() >= deadline {
            bail!("daemon startup timed out. Run `den daemon start --foreground` for diagnostics");
        }
        tokio::time::sleep(RETRY).await;
    }
}
