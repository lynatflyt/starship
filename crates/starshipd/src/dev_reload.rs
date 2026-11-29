use anyhow::{bail, ensure, Context, Result};
use std::{
    fs, io,
    os::unix::fs::{FileTypeExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::broadcast,
    time::timeout,
};

pub const DEFAULT_SOCKET_NAME: &str = "dev-reload.sock";
const IO_TIMEOUT: Duration = Duration::from_secs(2);

pub struct ReloadServer {
    path: PathBuf,
    listener: UnixListener,
    targets: broadcast::Sender<String>,
}

impl ReloadServer {
    pub fn bind(path: &Path) -> Result<Self> {
        let listener = match UnixListener::bind(path) {
            Ok(listener) => listener,
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                remove_stale_socket(path)?;
                UnixListener::bind(path)
                    .with_context(|| format!("bind dev-reload socket {}", path.display()))?
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("bind dev-reload socket {}", path.display()));
            }
        };
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("set dev-reload socket permissions for {}", path.display()))?;
        let (targets, _) = broadcast::channel(16);
        Ok(Self {
            path: path.to_owned(),
            listener,
            targets,
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<String> {
        self.targets.subscribe()
    }

    pub async fn serve(self) -> Result<()> {
        loop {
            let (stream, _) = self.listener.accept().await?;
            let targets = self.targets.clone();
            tokio::spawn(async move {
                let _ = handle_client(stream, targets).await;
            });
        }
    }
}

impl Drop for ReloadServer {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

async fn handle_client(stream: UnixStream, targets: broadcast::Sender<String>) -> Result<()> {
    let (read, mut write) = stream.into_split();
    let mut line = String::new();
    timeout(IO_TIMEOUT, BufReader::new(read).read_line(&mut line)).await??;
    let target = line.trim();
    if target.is_empty() {
        write.write_all(b"ERR empty target\n").await?;
        return Ok(());
    }
    let _ = targets.send(target.to_owned());
    write
        .write_all(format!("OK reloaded {target}\n").as_bytes())
        .await?;
    Ok(())
}

pub async fn send_reload(path: &Path, target: &str) -> Result<()> {
    let mut stream = timeout(IO_TIMEOUT, UnixStream::connect(path))
        .await
        .with_context(|| format!("connect to dev-reload socket {}", path.display()))??;
    timeout(
        IO_TIMEOUT,
        stream.write_all(format!("{target}\n").as_bytes()),
    )
    .await??;
    let mut reply = String::new();
    timeout(IO_TIMEOUT, BufReader::new(stream).read_line(&mut reply)).await??;
    let reply = reply.trim();
    if let Some(message) = reply.strip_prefix("OK") {
        println!(
            "starshipd:{}",
            if message.is_empty() { " ok" } else { message }
        );
        Ok(())
    } else {
        bail!("dev-reload failed: {reply}");
    }
}

fn remove_stale_socket(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect existing dev-reload socket {}", path.display()))?;
    ensure!(
        metadata.file_type().is_socket(),
        "refusing to replace non-socket path {}",
        path.display()
    );
    match std::os::unix::net::UnixStream::connect(path) {
        Ok(_) => bail!("dev-reload socket already in use: {}", path.display()),
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
            fs::remove_file(path)
                .with_context(|| format!("remove stale dev-reload socket {}", path.display()))?;
            Ok(())
        }
        Err(error) => Err(error)
            .with_context(|| format!("probe existing dev-reload socket {}", path.display())),
    }
}
