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
