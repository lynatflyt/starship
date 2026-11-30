use crate::engine::{CommandUpdate, SharedState};
use starship_protocol::vehicle_ipc::{checked_length, decode, encode, Request, Response};
use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        io::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        net::{UnixListener, UnixStream},
    },
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::Sender,
        Arc,
    },
    thread,
    time::Duration,
};

const FEED_TIMEOUT: Duration = Duration::from_secs(3);

pub struct WakeSignal {
    read_fd: OwnedFd,
    write_fd: OwnedFd,
}

impl WakeSignal {
    pub fn new() -> io::Result<Self> {
        let mut fds = [-1 as libc::c_int; 2];
        let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            read_fd: unsafe { OwnedFd::from_raw_fd(fds[0]) },
            write_fd: unsafe { OwnedFd::from_raw_fd(fds[1]) },
        })
    }

    pub fn read_fd(&self) -> RawFd {
        self.read_fd.as_raw_fd()
    }

    pub fn notify(&self) {
        let byte: u8 = 1;
        unsafe {
            libc::write(self.write_fd.as_raw_fd(), (&byte as *const u8).cast(), 1);
        }
    }

    pub fn drain(&self) {
        let mut buf = [0u8; 64];
        loop {
            let n =
                unsafe { libc::read(self.read_fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
        }
    }
}

pub fn run_vehicle_watcher(path: &Path, shared: Arc<SharedState>, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::Relaxed) {
        let error = subscribe_once(path, &shared, &stop).err();
        shared.set_vehicle_state(None, error);
        if stop.load(Ordering::Relaxed) {
            break;
        }
        thread::sleep(Duration::from_millis(250));
    }
}

fn subscribe_once(path: &Path, shared: &SharedState, stop: &AtomicBool) -> Result<(), String> {
    let mut stream = UnixStream::connect(path).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(FEED_TIMEOUT))
        .map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(1)))
        .map_err(|e| e.to_string())?;
    let payload = encode(&Request::Subscribe).map_err(|e| e.to_string())?;
    stream.write_all(&payload).map_err(|e| e.to_string())?;

    while !stop.load(Ordering::Relaxed) {
        let mut hdr = [0u8; 4];
        if let Err(err) = stream.read_exact(&mut hdr) {
            if err.kind() == io::ErrorKind::UnexpectedEof {
                return Err("Vehicled closed the IPC connection. Check its UID policy.".to_owned());
            }
            return Err(err.to_string());
        }
        let len = checked_length(u32::from_be_bytes(hdr)).map_err(|e| e.to_string())?;
        let mut body = vec![0u8; len];
        stream.read_exact(&mut body).map_err(|e| e.to_string())?;
        match decode::<Response>(&body).map_err(|e| e.to_string())? {
            Response::State { state } => {
                shared.set_vehicle_state(Some(state), None);
            }
            Response::Heartbeat => {}
            Response::Denied => {
                return Err("Vehicled denied state access for this account".to_owned());
            }
            Response::CommandResult { .. } => {}
        }
    }
    Ok(())
}

pub fn run_control_server(
    control_path: &Path,
    cmd_tx: Sender<CommandRequest>,
    wake: Arc<WakeSignal>,
    stop: Arc<AtomicBool>,
) {
    if let Ok(meta) = fs::symlink_metadata(control_path) {
        if meta.file_type().is_socket() {
            let _ = fs::remove_file(control_path);
        } else {
            return;
        }
    }
    let listener = match UnixListener::bind(control_path) {
        Ok(l) => l,
        Err(_) => return,
    };
    let _ = fs::set_permissions(control_path, fs::Permissions::from_mode(0o600));
    let _ = listener.set_nonblocking(true);

    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                handle_control_client(stream, &cmd_tx, &wake);
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(_) => break,
        }
    }
    let _ = fs::remove_file(control_path);
}

pub struct CommandRequest {
    pub update: CommandUpdate,
    pub reply: Sender<Result<(), String>>,
}

fn handle_control_client(stream: UnixStream, cmd_tx: &Sender<CommandRequest>, wake: &WakeSignal) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let mut write_stream = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let response = match reader.read_line(&mut line) {
        Ok(0) | Err(_) => serde_json::json!({"ok": false, "error": "failed to read update"}),
        Ok(_) => match serde_json::from_str::<CommandUpdate>(&line) {
            Ok(update) => {
                let (reply_tx, reply_rx) = std::sync::mpsc::channel();
                if cmd_tx
                    .send(CommandRequest {
                        update,
                        reply: reply_tx,
                    })
                    .is_ok()
                {
                    wake.notify();
                    match reply_rx.recv_timeout(Duration::from_secs(2)) {
                        Ok(Ok(())) => serde_json::json!({"ok": true}),
                        Ok(Err(err)) => serde_json::json!({"ok": false, "error": err}),
                        Err(_) => serde_json::json!({"ok": false, "error": "simulator timeout"}),
                    }
                } else {
                    serde_json::json!({"ok": false, "error": "simulator stopped"})
                }
            }
            Err(err) => serde_json::json!({"ok": false, "error": err.to_string()}),
        },
    };
    if let Ok(mut bytes) = serde_json::to_vec(&response) {
        bytes.push(b'\n');
        let _ = write_stream.write_all(&bytes);
    }
}
