//! One local endpoint per canonical repository root.

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{Client, Endpoint};

#[cfg(unix)]
pub use unix::{Client, Endpoint};
#[cfg(unix)]
mod unix {
    use interprocess::local_socket::{
        tokio::{prelude::*, Stream},
        GenericFilePath, ToFsName,
    };
    use std::{io, path::Path};

    pub type Client = Stream;
    pub struct Endpoint(std::path::PathBuf);

    impl Endpoint {
        pub fn new(root: &Path) -> io::Result<Self> {
            Ok(Self(root.join(".den/daemon.sock")))
        }

        pub async fn connect(&self) -> io::Result<Option<Client>> {
            let name = self.0.as_path().to_fs_name::<GenericFilePath>()?;
            match Stream::connect(name).await {
                Ok(stream) => Ok(Some(stream)),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                    ) =>
                {
                    Ok(None)
                }
                Err(e) => Err(e),
            }
        }

        #[cfg(any(feature = "bekko", test))]
        pub fn listen(&self) -> io::Result<interprocess::local_socket::tokio::Listener> {
            use interprocess::local_socket::ListenerOptions;
            use std::os::unix::fs::FileTypeExt;
            // Only the worker holding the repository lock can remove a stale socket.
            if let Ok(meta) = self.0.symlink_metadata() {
                if !meta.file_type().is_socket() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "daemon socket path occupied by a non-socket",
                    ));
                }
                std::fs::remove_file(&self.0)?;
            }
            ListenerOptions::new()
                .name(self.0.as_path().to_fs_name::<GenericFilePath>()?)
                .create_tokio()
        }
    }
}

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Deserialize, Serialize)]
pub struct DaemonError {
    pub error: String,
}

// Once a write starts the worker may already have committed an index update.
// Propagate any error to the caller without reconnecting or replaying it.
pub async fn exchange<T: serde::de::DeserializeOwned>(
    mut client: Client,
    request: &impl Serialize,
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

#[cfg(feature = "bekko")]
pub async fn acknowledge_shutdown(
    mut stream: interprocess::local_socket::tokio::Stream,
) -> std::io::Result<()> {
    stream.write_all(b"{\"status\":\"stopping\"}\n").await?;
    // LocalSocketStream::flush is a no-op. Drain the actual pipe buffer
    // before the worker exits so the acknowledgement survives shutdown.
    #[cfg(windows)]
    {
        let interprocess::local_socket::tokio::Stream::NamedPipe(pipe) = &stream;
        pipe.inner().flush().await?;
    }
    Ok(())
}
