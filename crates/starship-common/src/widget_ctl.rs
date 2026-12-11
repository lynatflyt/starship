//! Minimal FD-passing helpers and compositor control protocol for ephemeral cluster widgets
//! and containerized infotainment apps.

use std::{
    collections::VecDeque,
    io, mem,
    os::fd::{FromRawFd, OwnedFd, RawFd},
    ptr,
};

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompositorCtlCmd {
    /// Followed by 1 Wayland client socket FD via SCM_RIGHTS.
    AttachWidget = 1,
    /// Unmap and disconnect any currently attached ClusterWidget client.
    DetachWidget = 2,
    /// Attach a MainContent app (`[3, len, app_id...]` + 1 Wayland socket FD via SCM_RIGHTS).
    AttachApp = 3,
    /// Make the named attached app the active foreground MainContent surface (`[4, len, app_id...]`).
    SetActiveApp = 4,
    /// Disconnect and unmap the named MainContent app (`[5, len, app_id...]`).
    DetachApp = 5,
    /// Record the OS PID for an attached MainContent app (`[6, u32_be(pid), len, app_id...]`).
    SetAppPid = 6,
}

impl CompositorCtlCmd {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::AttachWidget),
            2 => Some(Self::DetachWidget),
            3 => Some(Self::AttachApp),
            4 => Some(Self::SetActiveApp),
            5 => Some(Self::DetachApp),
            6 => Some(Self::SetAppPid),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DecodedCtlCmd {
    AttachWidget,
    DetachWidget,
    AttachApp { app_id: String },
    SetActiveApp { app_id: String },
    DetachApp { app_id: String },
    SetAppPid { app_id: String, pid: u32 },
}

pub fn encode_app_pid_cmd(app_id: &str, pid: u32) -> io::Result<Vec<u8>> {
    let bytes = app_id.as_bytes();
    if bytes.is_empty() || bytes.len() > 200 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "app_id length must be 1..=200 bytes",
        ));
    }
    let mut out = Vec::with_capacity(6 + bytes.len());
    out.push(CompositorCtlCmd::SetAppPid as u8);
    out.extend_from_slice(&pid.to_be_bytes());
    out.push(bytes.len() as u8);
    out.extend_from_slice(bytes);
    Ok(out)
}

pub fn encode_app_ctl_cmd(cmd: CompositorCtlCmd, app_id: &str) -> io::Result<Vec<u8>> {
    let bytes = app_id.as_bytes();
    if bytes.is_empty() || bytes.len() > 200 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "app_id length must be 1..=200 bytes",
        ));
    }
    let mut out = Vec::with_capacity(2 + bytes.len());
    out.push(cmd as u8);
    out.push(bytes.len() as u8);
    out.extend_from_slice(bytes);
    Ok(out)
}

/// Consume as many complete commands as possible from `buf`, leaving any partial tail intact.
pub fn drain_ctl_commands(buf: &mut Vec<u8>, out: &mut VecDeque<DecodedCtlCmd>) -> io::Result<()> {
    let mut pos = 0usize;
    while pos < buf.len() {
        let opcode = buf[pos];
        match CompositorCtlCmd::from_u8(opcode) {
            Some(CompositorCtlCmd::AttachWidget) => {
                out.push_back(DecodedCtlCmd::AttachWidget);
                pos += 1;
            }
            Some(CompositorCtlCmd::DetachWidget) => {
                out.push_back(DecodedCtlCmd::DetachWidget);
                pos += 1;
            }
            Some(
                cmd @ (CompositorCtlCmd::AttachApp
                | CompositorCtlCmd::SetActiveApp
                | CompositorCtlCmd::DetachApp),
            ) => {
                if pos + 2 > buf.len() {
                    break;
                }
                let len = buf[pos + 1] as usize;
                if len == 0 || len > 200 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid app_id length in compositor ctl command",
                    ));
                }
                if pos + 2 + len > buf.len() {
                    break;
                }
                let app_id = std::str::from_utf8(&buf[pos + 2..pos + 2 + len])
                    .map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidData, "invalid UTF-8 app_id")
                    })?
                    .to_owned();
                let decoded = match cmd {
                    CompositorCtlCmd::AttachApp => DecodedCtlCmd::AttachApp { app_id },
                    CompositorCtlCmd::SetActiveApp => DecodedCtlCmd::SetActiveApp { app_id },
                    CompositorCtlCmd::DetachApp => DecodedCtlCmd::DetachApp { app_id },
                    _ => unreachable!(),
                };
                out.push_back(decoded);
                pos += 2 + len;
            }
            Some(CompositorCtlCmd::SetAppPid) => {
                if pos + 6 > buf.len() {
                    break;
                }
                let pid = u32::from_be_bytes([
                    buf[pos + 1],
                    buf[pos + 2],
                    buf[pos + 3],
                    buf[pos + 4],
                ]);
                let len = buf[pos + 5] as usize;
                if len == 0 || len > 200 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid app_id length in SetAppPid command",
                    ));
                }
                if pos + 6 + len > buf.len() {
                    break;
                }
                let app_id = std::str::from_utf8(&buf[pos + 6..pos + 6 + len])
                    .map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidData, "invalid UTF-8 app_id")
                    })?
                    .to_owned();
                out.push_back(DecodedCtlCmd::SetAppPid { app_id, pid });
                pos += 6 + len;
            }
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unknown compositor ctl opcode {opcode}"),
                ));
            }
        }
    }
    if pos > 0 {
        buf.drain(..pos);
    }
    Ok(())
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WidgetDropCause {
    CommitFlood = 1,
    ProtocolViolation = 2,
}

impl WidgetDropCause {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::CommitFlood),
            2 => Some(Self::ProtocolViolation),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompositorCtlEvent {
    Presented(u32),
    Disconnected,
    Dropped(WidgetDropCause),
    AppPresented(u32),
}

impl CompositorCtlEvent {
    pub fn encode(self) -> [u8; 5] {
        match self {
            Self::Presented(pid) => {
                let p = pid.to_be_bytes();
                [1, p[0], p[1], p[2], p[3]]
            }
            Self::Disconnected => [2, 0, 0, 0, 0],
            Self::Dropped(cause) => [3, cause as u8, 0, 0, 0],
            Self::AppPresented(pid) => {
                let p = pid.to_be_bytes();
                [4, p[0], p[1], p[2], p[3]]
            }
        }
    }

    pub fn decode(bytes: &[u8; 5]) -> io::Result<Self> {
        match bytes[0] {
            1 => Ok(Self::Presented(u32::from_be_bytes([
                bytes[1], bytes[2], bytes[3], bytes[4],
            ]))),
            2 => Ok(Self::Disconnected),
            3 => WidgetDropCause::from_u8(bytes[1])
                .map(Self::Dropped)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unknown drop cause")),
            4 => Ok(Self::AppPresented(u32::from_be_bytes([
                bytes[1], bytes[2], bytes[3], bytes[4],
            ]))),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unknown compositor ctl event",
            )),
        }
    }
}

pub fn socketpair_stream() -> io::Result<(OwnedFd, OwnedFd)> {
    socketpair_kind(libc::SOCK_STREAM | libc::SOCK_CLOEXEC)
}

pub fn socketpair_seqpacket() -> io::Result<(OwnedFd, OwnedFd)> {
    socketpair_kind(libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC)
}

fn socketpair_kind(kind: libc::c_int) -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as RawFd; 2];
    let rc = unsafe { libc::socketpair(libc::AF_UNIX, kind, 0, fds.as_mut_ptr()) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

pub fn send_with_fds(sock: RawFd, data: &[u8], fds: &[RawFd]) -> io::Result<usize> {
    assert!(!data.is_empty(), "send_with_fds requires non-empty data");
    assert!(fds.len() <= 4, "too many fds");

    let mut iov = libc::iovec {
        iov_base: data.as_ptr() as *mut libc::c_void,
        iov_len: data.len(),
    };

    let cmsg_space = if fds.is_empty() {
        0
    } else {
        unsafe { libc::CMSG_SPACE((mem::size_of_val(fds)) as u32) as usize }
    };
    let mut cbuf = vec![0u8; cmsg_space];

    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    if !fds.is_empty() {
        msg.msg_control = cbuf.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = cbuf.len() as _;
        unsafe {
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            if cmsg.is_null() {
                return Err(io::Error::other("CMSG_FIRSTHDR returned null"));
            }
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(mem::size_of_val(fds) as u32) as _;
            ptr::copy_nonoverlapping(
                fds.as_ptr() as *const u8,
                libc::CMSG_DATA(cmsg),
                mem::size_of_val(fds),
            );
        }
    }

    let n = unsafe { libc::sendmsg(sock, &msg, libc::MSG_NOSIGNAL) };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

pub fn recv_with_fds(sock: RawFd, buf: &mut [u8]) -> io::Result<(usize, Vec<OwnedFd>)> {
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr() as *mut libc::c_void,
        iov_len: buf.len(),
    };
    let cmsg_space = unsafe { libc::CMSG_SPACE((4 * mem::size_of::<RawFd>()) as u32) as usize };
    let mut cbuf = vec![0u8; cmsg_space];

    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cbuf.as_mut_ptr() as *mut libc::c_void;
    msg.msg_controllen = cbuf.len() as _;

    let n = unsafe { libc::recvmsg(sock, &mut msg, libc::MSG_CMSG_CLOEXEC) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }

    let mut fds = Vec::new();
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let data_len = (*cmsg).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                let count = data_len / mem::size_of::<RawFd>();
                let data_ptr = libc::CMSG_DATA(cmsg) as *const RawFd;
                for idx in 0..count {
                    let fd = ptr::read_unaligned(data_ptr.add(idx));
                    if fd >= 0 {
                        fds.push(OwnedFd::from_raw_fd(fd));
                    }
                }
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }

    Ok((n as usize, fds))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    #[test]
    fn scm_rights_passes_fd_across_socketpair() {
        let (tx, rx) = socketpair_stream().unwrap();
        let (payload_a, payload_b) = socketpair_seqpacket().unwrap();

        let sent = send_with_fds(
            tx.as_raw_fd(),
            &[CompositorCtlCmd::AttachWidget as u8],
            &[payload_b.as_raw_fd()],
        )
        .unwrap();
        assert_eq!(sent, 1);
        drop(payload_b);

        let mut buf = [0u8; 8];
        let (n, mut fds) = recv_with_fds(rx.as_raw_fd(), &mut buf).unwrap();
        assert_eq!(n, 1);
        assert_eq!(buf[0], CompositorCtlCmd::AttachWidget as u8);
        assert_eq!(fds.len(), 1);
        let received_fd = fds.pop().unwrap();

        let msg = b"hello_seqpacket";
        let rc = unsafe {
            libc::send(
                payload_a.as_raw_fd(),
                msg.as_ptr() as *const _,
                msg.len(),
                0,
            )
        };
        assert_eq!(rc as usize, msg.len());

        let mut out = [0u8; 32];
        let rn = unsafe {
            libc::recv(
                received_fd.as_raw_fd(),
                out.as_mut_ptr() as *mut _,
                out.len(),
                0,
            )
        };
        assert_eq!(rn as usize, msg.len());
        assert_eq!(&out[..msg.len()], msg);
    }

    #[test]
    fn ctl_event_roundtrips() {
        for ev in [
            CompositorCtlEvent::Presented(4242),
            CompositorCtlEvent::Disconnected,
            CompositorCtlEvent::Dropped(WidgetDropCause::CommitFlood),
            CompositorCtlEvent::AppPresented(7777),
        ] {
            let bytes = ev.encode();
            assert_eq!(CompositorCtlEvent::decode(&bytes).unwrap(), ev);
        }
    }

    #[test]
    fn app_ctl_commands_decode_incrementally() {
        let a = encode_app_ctl_cmd(CompositorCtlCmd::AttachApp, "org.starship.music").unwrap();
        let b =
            encode_app_ctl_cmd(CompositorCtlCmd::SetActiveApp, "org.starship.examples").unwrap();
        let c = encode_app_pid_cmd("org.starship.examples", 9876).unwrap();
        let d = encode_app_ctl_cmd(CompositorCtlCmd::DetachApp, "org.starship.music").unwrap();

        let mut stream = Vec::new();
        stream.push(CompositorCtlCmd::DetachWidget as u8);
        stream.extend_from_slice(&a[..4]); // partial
        let mut out = VecDeque::new();
        drain_ctl_commands(&mut stream, &mut out).unwrap();
        assert_eq!(out.pop_front(), Some(DecodedCtlCmd::DetachWidget));
        assert!(out.is_empty());

        stream.extend_from_slice(&a[4..]);
        stream.extend_from_slice(&b);
        stream.extend_from_slice(&c);
        stream.extend_from_slice(&d);
        drain_ctl_commands(&mut stream, &mut out).unwrap();
        assert!(stream.is_empty());
        assert_eq!(
            out.pop_front(),
            Some(DecodedCtlCmd::AttachApp {
                app_id: "org.starship.music".to_owned()
            })
        );
        assert_eq!(
            out.pop_front(),
            Some(DecodedCtlCmd::SetActiveApp {
                app_id: "org.starship.examples".to_owned()
            })
        );
        assert_eq!(
            out.pop_front(),
            Some(DecodedCtlCmd::SetAppPid {
                app_id: "org.starship.examples".to_owned(),
                pid: 9876,
            })
        );
        assert_eq!(
            out.pop_front(),
            Some(DecodedCtlCmd::DetachApp {
                app_id: "org.starship.music".to_owned()
            })
        );
    }
}
