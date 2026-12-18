//! Authenticated process-pair Inline/Shared data plane. Not compiled into iOS.
mod shared;
use super::*;
use crate::registry::RpcRoute;
use std::io::{self, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    mpsc,
};

const HELLO: u8 = 1;
const ACK: u8 = 2;
const RENDEZVOUS: u8 = 3;
pub(super) const REQUEST: u8 = 4;
pub(super) const RESPONSE: u8 = 5;
pub(super) const ERROR: u8 = 6;
pub(super) const CANCEL: u8 = 7;
pub(super) const ENDPOINT_GONE: u8 = 8;
const GOODBYE: u8 = 9;
const DEBUG_REQUEST: u8 = 15;
const DEBUG_RESPONSE: u8 = 16;
pub(super) const STREAM_OPEN: u8 = 17;
pub(super) const STREAM_READY: u8 = 18;
pub(super) const STREAM_START: u8 = 19;
pub(super) const STREAM_DATA: u8 = 20;
pub(super) const STREAM_ACCEPTED: u8 = 21;
pub(super) const STREAM_END: u8 = 22;
const SHARED_STREAM_OPEN: u8 = 23;
const SHARED_STREAM_DATA: u8 = 24;

fn max_body() -> usize {
    crate::resources::current().transport.body_bytes
}

fn max_meta() -> usize {
    crate::resources::current().transport.metadata_bytes
}

fn io_budget() -> Duration {
    Duration::from_millis(crate::resources::current().transport.io_ms as u64)
}

fn queue_bytes() -> usize {
    crate::resources::current().transport.queue_bytes
}

fn queue_count() -> usize {
    crate::resources::current().transport.queue_frames
}

fn mutex<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid RPC frame or identity")
}

pub(super) struct Frame {
    pub kind: u8,
    pub id: u64,
    pub aux: u64,
    pub meta: Vec<u8>,
    pub body: Vec<u8>,
    pub handle: Option<Arc<OwnedFd>>,
    pub view: Option<View>,
    capacity: Option<crate::memory::Ticket>,
}

impl Frame {
    pub fn attribute(&self, request: u64, context: u64, peer: u64) {
        if let Some(t) = &self.capacity {
            crate::memory::attribute(t.id(), request, context, peer);
        }
    }

    pub fn control(kind: u8, id: u64, aux: u64) -> Self {
        Self {
            kind,
            id,
            aux,
            meta: Vec::new(),
            body: Vec::new(),
            handle: None,
            view: None,
            capacity: None,
        }
    }

    pub fn payload(
        kind: u8,
        id: u64,
        aux: u64,
        meta: Vec<u8>,
        mut body: crate::data::reader::OwnedBytes,
    ) -> R<Self> {
        body._capacity
            .resize(body.bytes.capacity() + meta.capacity())?;
        body._capacity.phase(crate::memory::Phase::Sending);
        let capacity = Some(body._capacity);
        Ok(Self {
            kind,
            id,
            aux,
            meta,
            body: body.bytes,
            handle: None,
            view: None,
            capacity,
        })
    }

    pub fn into_view(mut self) -> R<View> {
        if let Some(v) = self.view.take() {
            return Ok(v);
        }
        if let Some(t) = &mut self.capacity {
            t.resize(self.body.capacity())?;
            t.phase(crate::memory::Phase::Active);
        }
        struct Bytes {
            bytes: Vec<u8>,
            _capacity: Option<crate::memory::Ticket>,
        }
        impl crate::data::reader::Storage for Bytes {
            fn ticket(&self) -> Option<u64> {
                self._capacity.as_ref().map(|t| t.id())
            }

            fn bytes(&self) -> &[u8] {
                &self.bytes
            }

            fn capacity(&self) -> usize {
                self.bytes.capacity()
            }

            fn accounted(&self) -> bool {
                self._capacity.is_some()
            }
        }
        View::storage(
            Box::new(Bytes {
                bytes: self.body,
                _capacity: self.capacity,
            }),
            crate::data::Limits::default(),
        )
        .map_err(|e| e as u32)
    }

    fn size(&self) -> usize {
        32 + self.meta.len() + self.body.len()
    }
}

fn ready(stream: &UnixStream, events: libc::c_short, end: Option<Instant>) -> io::Result<()> {
    loop {
        let ms = match end {
            Some(end) => end
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
                .map(|d| d.as_millis().clamp(1, i32::MAX as u128) as i32)
                .ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))?,
            None => -1,
        };
        let mut fd = libc::pollfd {
            fd: stream.as_raw_fd(),
            events,
            revents: 0,
        };
        let result = unsafe { libc::poll(&mut fd, 1, ms) };
        if result < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if result == 0 {
            continue;
        }
        // Drain buffered bytes even when POLLHUP is set alongside POLLIN.
        if fd.revents & events != 0 {
            return Ok(());
        }
        return Err(io::ErrorKind::ConnectionReset.into());
    }
}

// All reads use recvmsg: ancillary data on the wrong byte must be closed and
// rejected rather than silently discarded. One fd is allowed at frame byte zero.
fn recv_chunk(
    stream: &UnixStream,
    bytes: &mut [u8],
    allow_fd: bool,
) -> io::Result<(usize, Option<Arc<OwnedFd>>)> {
    let mut control = [0usize; 16];
    let mut iov = libc::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: bytes.len(),
    };
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = std::mem::size_of_val(&control) as _;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let flags = libc::MSG_CMSG_CLOEXEC;
    #[cfg(target_os = "macos")]
    let flags = 0;
    let n = unsafe { libc::recvmsg(stream.as_raw_fd(), &mut msg, flags) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut handles = Vec::new();
    let mut invalid = msg.msg_flags & libc::MSG_CTRUNC != 0;
    unsafe {
        let mut c = libc::CMSG_FIRSTHDR(&msg);
        while !c.is_null() {
            if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                let base = libc::CMSG_LEN(0) as usize;
                let len = (*c).cmsg_len as usize;
                if len < base || !(len - base).is_multiple_of(std::mem::size_of::<i32>()) {
                    invalid = true;
                    break;
                }
                for i in 0..(len - base) / std::mem::size_of::<i32>() {
                    let raw = std::ptr::read_unaligned(libc::CMSG_DATA(c).cast::<i32>().add(i));
                    let fd = OwnedFd::from_raw_fd(raw);
                    if libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
                        invalid = true;
                    }
                    handles.push(fd);
                }
            } else {
                invalid = true;
            }
            c = libc::CMSG_NXTHDR(&msg, c);
        }
    }
    if invalid || handles.len() > usize::from(allow_fd) {
        return Err(bad());
    }
    Ok((n as usize, handles.pop().map(Arc::new)))
}

fn send_first(stream: &UnixStream, byte: u8, fd: Option<&OwnedFd>, end: Instant) -> io::Result<()> {
    loop {
        if Instant::now() >= end {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let mut control = [0usize; 4];
        let mut byte = byte;
        let mut iov = libc::iovec {
            iov_base: (&mut byte as *mut u8).cast(),
            iov_len: 1,
        };
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        if let Some(fd) = fd {
            unsafe {
                msg.msg_control = control.as_mut_ptr().cast();
                msg.msg_controllen = libc::CMSG_SPACE(4) as _;
                let c = libc::CMSG_FIRSTHDR(&msg);
                (*c).cmsg_level = libc::SOL_SOCKET;
                (*c).cmsg_type = libc::SCM_RIGHTS;
                (*c).cmsg_len = libc::CMSG_LEN(4) as _;
                std::ptr::write_unaligned(libc::CMSG_DATA(c).cast::<i32>(), fd.as_raw_fd());
            }
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let flags = libc::MSG_NOSIGNAL;
        #[cfg(target_os = "macos")]
        let flags = 0;
        let n = unsafe { libc::sendmsg(stream.as_raw_fd(), &msg, flags) };
        if n == 1 {
            return Ok(());
        }
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        let e = io::Error::last_os_error();
        match e.kind() {
            io::ErrorKind::Interrupted => {}
            io::ErrorKind::WouldBlock => ready(stream, libc::POLLOUT, Some(end))?,
            _ => return Err(e),
        }
    }
}

fn read_until(stream: &mut UnixStream, bytes: &mut [u8], end: Instant) -> io::Result<()> {
    let mut at = 0;
    while at < bytes.len() {
        if Instant::now() >= end {
            return Err(io::ErrorKind::TimedOut.into());
        }
        match recv_chunk(stream, &mut bytes[at..], false) {
            Ok((0, _)) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok((n, _)) => at += n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                ready(stream, libc::POLLIN, Some(end))?
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn read_frame(stream: &mut UnixStream, idle: bool) -> io::Result<Frame> {
    stream.set_nonblocking(true)?;
    let mut header = [0u8; 32];
    let first_end = (!idle).then(|| Instant::now() + io_budget());
    let handle = loop {
        match recv_chunk(stream, &mut header[..1], true) {
            Ok((0, _)) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok((_, fd)) => break fd,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                ready(stream, libc::POLLIN, first_end)?
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    };
    let end = first_end.unwrap_or_else(|| Instant::now() + io_budget());
    read_until(stream, &mut header[1..], end)?;
    if &header[..4] != b"FLRP" || header[4..6] != 1u16.to_be_bytes() || header[7] != 0 {
        return Err(bad());
    }
    let meta = u32::from_be_bytes(header[24..28].try_into().unwrap()) as usize;
    let body = u32::from_be_bytes(header[28..32].try_into().unwrap()) as usize;
    if meta > max_meta() || body > max_body() || (handle.is_some() != (header[6] == shared::OFFER))
    {
        return Err(bad());
    }
    // Dedicated, tightly bounded control/debug envelope allowance. In particular
    // Ack/Drop/Cancel/Error must be readable when the data budget is exhausted.
    let data = match header[6] {
        REQUEST | RESPONSE | STREAM_OPEN | STREAM_DATA => true,
        ERROR if meta == 0 && body > 0 => true,
        HELLO | ACK | RENDEZVOUS if body == 32 => false,
        ERROR
        | CANCEL
        | GOODBYE
        | STREAM_READY
        | STREAM_START
        | STREAM_ACCEPTED
        | STREAM_END
        | shared::ACK_REGION
            if meta == 0 && body == 0 =>
        {
            false
        }
        ENDPOINT_GONE if body == 0 => false,
        shared::OFFER if meta == 0 && body == 40 => false,
        shared::DROP_EXPORT
            if meta == 0
                && body
                    <= crate::resources::current()
                        .shared
                        .return_batch
                        .saturating_mul(8)
                && body > 0
                && body.is_multiple_of(8) =>
        {
            false
        }
        shared::SHARED_REQUEST
        | shared::SHARED_RESPONSE
        | SHARED_STREAM_OPEN
        | SHARED_STREAM_DATA
            if body == 40 =>
        {
            false
        }
        DEBUG_REQUEST
            if meta == 0 && body <= crate::resources::current().diagnostics.request_bytes =>
        {
            false
        }
        DEBUG_RESPONSE
            if meta == 0 && body <= crate::resources::current().diagnostics.response_bytes =>
        {
            false
        }
        _ => return Err(bad()),
    };
    let capacity = if data {
        Some(
            crate::memory::Ticket::new(body + meta, crate::memory::Phase::Receiving, 0)
                .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?,
        )
    } else {
        None
    };
    let mut frame = Frame {
        kind: header[6],
        id: u64::from_be_bytes(header[8..16].try_into().unwrap()),
        aux: u64::from_be_bytes(header[16..24].try_into().unwrap()),
        meta: vec![0; meta],
        body: vec![0; body],
        handle,
        view: None,
        capacity,
    };
    read_until(stream, &mut frame.meta, end)?;
    read_until(stream, &mut frame.body, end)?;
    Ok(frame)
}

fn write_frame(stream: &mut UnixStream, frame: &Frame) -> io::Result<()> {
    stream.set_nonblocking(true)?;
    if frame.meta.len() > max_meta() || frame.body.len() > max_body() {
        return Err(bad());
    }
    let mut header = [0u8; 32];
    header[..4].copy_from_slice(b"FLRP");
    header[4..6].copy_from_slice(&1u16.to_be_bytes());
    header[6] = frame.kind;
    header[8..16].copy_from_slice(&frame.id.to_be_bytes());
    header[16..24].copy_from_slice(&frame.aux.to_be_bytes());
    header[24..28].copy_from_slice(&(frame.meta.len() as u32).to_be_bytes());
    header[28..32].copy_from_slice(&(frame.body.len() as u32).to_be_bytes());
    let end = Instant::now() + io_budget();
    #[cfg(target_os = "macos")]
    unsafe {
        let one = 1i32;
        libc::setsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_NOSIGPIPE,
            (&one as *const i32).cast(),
            4,
        );
    }
    send_first(stream, header[0], frame.handle.as_deref(), end)?;
    for part in [&header[1..], &frame.meta, &frame.body] {
        let mut at = 0;
        while at < part.len() {
            if Instant::now() >= end {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match stream.write(&part[at..]) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => at += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    ready(stream, libc::POLLOUT, Some(end))?
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

fn peer_uid(stream: &UnixStream) -> io::Result<()> {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    let uid = {
        let mut cred = unsafe { std::mem::zeroed::<libc::ucred>() };
        let mut len = std::mem::size_of_val(&cred) as libc::socklen_t;
        if unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        cred.uid
    };
    #[cfg(target_os = "macos")]
    let uid = {
        let mut uid = 0;
        let mut gid = 0;
        if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } != 0 {
            return Err(io::Error::last_os_error());
        }
        uid
    };
    if uid != unsafe { libc::geteuid() } {
        return Err(bad());
    }
    Ok(())
}

fn sockaddr(address: &str) -> io::Result<socket2::SockAddr> {
    if let Some(name) = address.strip_prefix('@') {
        #[cfg(any(target_os = "android", target_os = "linux"))]
        {
            let mut b = vec![0];
            b.extend_from_slice(name.as_bytes());
            return socket2::SockAddr::unix(std::ffi::OsStr::from_bytes(&b));
        }
        #[cfg(not(any(target_os = "android", target_os = "linux")))]
        {
            let _ = name;
            return Err(bad());
        }
    }
    socket2::SockAddr::unix(address)
}

struct Queue {
    debug: VecDeque<(Frame, Instant)>,
    control: VecDeque<(Frame, Instant)>,
    data: VecDeque<(Frame, Instant)>,
    bytes: usize,
}

struct Link {
    debug: bool,
    id: u64,
    route: RpcRoute,
    stream: UnixStream,
    dead: AtomicBool,
    queue: Mutex<Queue>,
    ready: Condvar,
    shared: shared::Session,
}

impl Link {
    fn enqueue(&self, frame: Frame) -> R<()> {
        if frame.meta.len() > max_meta() || frame.body.len() > max_body() {
            return Err(13);
        }
        if self.dead.load(Ordering::Acquire) {
            return Err(UNAVAILABLE);
        }
        let mut q = mutex(&self.queue);
        if self.dead.load(Ordering::Acquire) {
            return Err(UNAVAILABLE);
        }
        if frame.kind == CANCEL
            && let Some(i) = q
                .data
                .iter()
                .position(|(f, _)| matches!(f.kind, REQUEST | STREAM_OPEN) && f.id == frame.id)
        {
            let (f, _) = q.data.remove(i).unwrap();
            q.bytes -= f.size();
            return Ok(());
        }
        let debugging = matches!(frame.kind, DEBUG_REQUEST | DEBUG_RESPONSE);
        let control = (frame.kind != ERROR || frame.body.is_empty())
            && matches!(
                frame.kind,
                ERROR
                    | CANCEL
                    | ENDPOINT_GONE
                    | GOODBYE
                    | STREAM_READY
                    | STREAM_START
                    | STREAM_ACCEPTED
                    | STREAM_END
                    | shared::ACK_REGION
                    | shared::DROP_EXPORT
            );
        if (debugging
            && (q.debug.len() >= crate::resources::current().diagnostics.queue_frames
                || frame.body.len() > crate::resources::current().diagnostics.response_bytes
                || !frame.meta.is_empty()))
            || (control
                && (q.control.len() >= crate::resources::current().transport.control_frames
                    || frame.size()
                        > max_meta()
                            .saturating_add(
                                crate::resources::current()
                                    .shared
                                    .return_batch
                                    .saturating_mul(8),
                            )
                            .saturating_add(32)))
            || (!control
                && !debugging
                && (q.data.len() >= queue_count() || q.bytes + frame.size() > queue_bytes()))
        {
            crate::debug::event("queue_rejected", crate::debug::id("link", self.id), 13);
            return Err(13);
        }
        if debugging {
            q.debug.push_back((frame, Instant::now()));
        } else if control {
            q.control.push_back((frame, Instant::now()));
        } else {
            q.bytes += frame.size();
            q.data.push_back((frame, Instant::now()));
        }
        self.ready.notify_one();
        Ok(())
    }

    fn fail(&self) {
        if !self.dead.swap(true, Ordering::AcqRel) {
            let _ = self.stream.shutdown(Shutdown::Both);
            {
                let _queue = mutex(&self.queue);
                self.ready.notify_all();
            }
            self.shared.stop();
            let mut s = mutex(&manager().state);
            s.links.remove(&self.id);
            drop(s);
            let pending: Vec<_> = mutex(debug_pending())
                .keys()
                .filter(|(peer, _)| *peer == self.id)
                .copied()
                .collect();
            for key in pending {
                if let Some(tx) = mutex(debug_pending()).remove(&key) {
                    let _ = tx.send(Err(UNAVAILABLE));
                }
            }
            super::peer_lost(self.id);
        }
    }
}

struct PathLease {
    path: std::path::PathBuf,
    dev: u64,
    ino: u64,
}

impl PathLease {
    fn new(path: std::path::PathBuf) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::symlink_metadata(&path)?;
        Ok(Self {
            path,
            dev: m.dev(),
            ino: m.ino(),
        })
    }

    fn remove(&self) {
        use std::os::unix::fs::MetadataExt;
        if std::fs::symlink_metadata(&self.path)
            .is_ok_and(|m| m.dev() == self.dev && m.ino() == self.ino)
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Drop for PathLease {
    fn drop(&mut self) {
        self.remove();
    }
}

// Clean only old listeners bearing our dedicated six-character prefix. Never
// unlink an active listener, another owner's socket, a symlink or a replaced inode.
fn clean_stale(directory: &std::path::Path) {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    if let Ok(entries) = std::fs::read_dir(directory) {
        for e in entries
            .take(crate::resources::current().transport.cleanup_entries)
            .flatten()
        {
            let name = e.file_name();
            let name = name.as_bytes();
            if name.len() != 6
                || name[0] != b'p'
                || !name[1..]
                    .iter()
                    .all(|c| b"abcdefghijklmnopqrstuvwxyz234567".contains(c))
            {
                continue;
            }
            let path = e.path();
            let Ok(m) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if !m.file_type().is_socket() || m.uid() != unsafe { libc::geteuid() } {
                continue;
            }
            let Ok(socket) =
                socket2::Socket::new(socket2::Domain::UNIX, socket2::Type::STREAM, None)
            else {
                continue;
            };
            let Ok(addr) = socket2::SockAddr::unix(&path) else {
                continue;
            };
            if socket
                .connect_timeout(
                    &addr,
                    Duration::from_millis(
                        crate::resources::current().transport.cleanup_probe_ms as u64,
                    ),
                )
                .is_err_and(|e| e.kind() == io::ErrorKind::ConnectionRefused)
            {
                PathLease {
                    path,
                    dev: m.dev(),
                    ino: m.ino(),
                }
                .remove();
            }
        }
    }
}

struct Config {
    route: RpcRoute,
    credential: [u8; 32],
    stopped: AtomicBool,
    path: Option<PathLease>,
    storage: crate::memory::Config,
    directory: String,
}

#[derive(Default)]
struct Network {
    listener: Option<std::thread::JoinHandle<()>>,
    config: Option<Arc<Config>>,
    links: BTreeMap<u64, Arc<Link>>,
}

struct Manager {
    state: Mutex<Network>,
    dial: Mutex<()>,
    next: AtomicU64,
    handshakes: AtomicUsize,
}

fn manager() -> &'static Manager {
    static M: OnceLock<Manager> = OnceLock::new();
    M.get_or_init(|| Manager {
        state: Mutex::new(Network::default()),
        dial: Mutex::new(()),
        next: AtomicU64::new(1),
        handshakes: AtomicUsize::new(0),
    })
}

fn existing(instance: [u8; 16]) -> Option<u64> {
    mutex(&manager().state)
        .links
        .values()
        .find(|l| l.route.instance == instance && !l.dead.load(Ordering::Acquire))
        .map(|l| l.id)
}

fn config() -> R<Arc<Config>> {
    mutex(&manager().state)
        .config
        .clone()
        .filter(|c| !c.stopped.load(Ordering::Acquire))
        .ok_or(UNAVAILABLE)
}

pub(super) fn initialize(config: &crate::bootstrap::Config, instance: [u8; 16]) -> R<()> {
    if config.backend == "local" {
        return Ok(());
    }
    if mutex(&manager().state).config.is_some() {
        return Ok(());
    }
    let suffix: String = instance[..8].iter().map(|b| format!("{b:02x}")).collect();
    let address = if config.backend == "abstract" {
        format!("@flex.rpc.{suffix}")
    } else {
        std::path::Path::new(&config.directory)
            .canonicalize()
            .map_err(|_| 5u32)?
            .join({
                let alphabet = b"abcdefghijklmnopqrstuvwxyz234567";
                let mut n = u32::from_be_bytes(instance[..4].try_into().unwrap());
                let mut name = String::from("p");
                for _ in 0..5 {
                    name.push(alphabet[(n & 31) as usize] as char);
                    n >>= 5;
                }
                name
            })
            .to_str()
            .ok_or(1u32)?
            .to_owned()
    };
    if !address.starts_with('@')
        && let Some(dir) = std::path::Path::new(&address).parent()
    {
        clean_stale(dir);
    }
    let socket = socket2::Socket::new(socket2::Domain::UNIX, socket2::Type::STREAM, None)
        .map_err(|_| UNAVAILABLE)?;
    socket
        .bind(&sockaddr(&address).map_err(|_| 4u32)?)
        .map_err(|_| UNAVAILABLE)?;
    let path = if address.starts_with('@') {
        None
    } else {
        Some(PathLease::new(address.clone().into()).map_err(|_| UNAVAILABLE)?)
    };
    socket
        .listen(crate::resources::current().transport.listen_backlog as i32)
        .map_err(|_| UNAVAILABLE)?;
    let listener: UnixListener = socket.into();
    listener.set_nonblocking(true).map_err(|_| UNAVAILABLE)?;
    let mut secret = [0; 32];
    getrandom::getrandom(&mut secret).map_err(|_| 16u32)?;
    let mut storage = config.resources.storage.clone();
    storage.shared &= shared::Session::supported(&config.directory);
    let c = Arc::new(Config {
        route: RpcRoute {
            instance,
            address: address.clone(),
            secret,
        },
        credential: config.credential.as_slice().try_into().map_err(|_| 1u32)?,
        stopped: AtomicBool::new(false),
        path,
        storage,
        directory: config.directory.clone(),
    });
    mutex(&manager().state).config = Some(c.clone());
    let launch = std::thread::Builder::new()
        .name("flex-rpc-listen".into())
        .spawn(move || {
            while !c.stopped.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if manager().handshakes.fetch_add(1, Ordering::AcqRel)
                            >= crate::resources::current().transport.handshakes
                        {
                            manager().handshakes.fetch_sub(1, Ordering::AcqRel);
                            continue;
                        }
                        let c = c.clone();
                        std::thread::spawn(move || {
                            let _ = accept(stream, &c);
                            manager().handshakes.fetch_sub(1, Ordering::AcqRel);
                        });
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::park_timeout(Duration::from_millis(
                            crate::resources::current().transport.accept_poll_ms as u64,
                        ))
                    }
                    Err(_) => break,
                }
            }
        });
    match launch {
        Ok(thread) => mutex(&manager().state).listener = Some(thread),
        Err(_) => {
            shutdown();
            return Err(16);
        }
    }
    Ok(())
}

pub(super) fn route(instance: [u8; 16]) -> RpcRoute {
    config().map(|c| c.route.clone()).unwrap_or(RpcRoute {
        instance,
        address: "local".into(),
        secret: [0; 32],
    })
}

fn hello(c: &Config, kind: u8) -> io::Result<Frame> {
    Ok(Frame {
        kind,
        id: 0,
        aux: if c.storage.shared { 7 } else { 5 },
        meta: serde_json::to_vec(&c.route).map_err(|_| bad())?,
        body: c.credential.to_vec(),
        handle: None,
        view: None,
        capacity: None,
    })
}

fn authenticate(stream: &UnixStream, f: &Frame, c: &Config) -> io::Result<RpcRoute> {
    peer_uid(stream)?;
    if f.id != 0
        || f.aux & 1 == 0
        || f.aux & !7 != 0
        || f.body.len() != 32
        || f.body
            .iter()
            .zip(c.credential)
            .fold(0u8, |a, (b, c)| a | (b ^ c))
            != 0
    {
        return Err(bad());
    }
    let r: RpcRoute = serde_json::from_slice(&f.meta).map_err(|_| bad())?;
    if r.instance == c.route.instance
        || r.address.is_empty()
        || r.address.len()
            >= unsafe { std::mem::zeroed::<libc::sockaddr_un>() }
                .sun_path
                .len()
        || r.address.contains('\0')
        || r.address == "local"
    {
        return Err(bad());
    }
    Ok(r)
}

fn accept(mut stream: UnixStream, c: &Arc<Config>) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    let f = read_frame(&mut stream, false)?;
    let route = authenticate(&stream, &f, c)?;
    match f.kind {
        HELLO if route.instance < c.route.instance => {
            // Only the lexicographically smaller instance initiates a data link.
            write_frame(&mut stream, &hello(c, ACK)?)?;
            install(stream, route, c, f.aux & 2 != 0, f.aux & 4 != 0).map_err(|_| bad())?;
        }
        RENDEZVOUS if c.route.instance < route.instance => {
            dial(&route, c).map_err(|_| bad())?;
            write_frame(&mut stream, &hello(c, ACK)?)?;
        }
        _ => return Err(bad()),
    }
    Ok(())
}

fn open(route: &RpcRoute) -> io::Result<UnixStream> {
    let s = socket2::Socket::new(socket2::Domain::UNIX, socket2::Type::STREAM, None)?;
    s.connect_timeout(&sockaddr(&route.address)?, io_budget())?;
    let stream: UnixStream = s.into();
    stream.set_nonblocking(false)?;
    Ok(stream)
}

fn dial(route: &RpcRoute, c: &Arc<Config>) -> R<u64> {
    let _gate = mutex(&manager().dial);
    if let Some(id) = existing(route.instance) {
        return Ok(id);
    }
    let mut stream = open(route).map_err(|_| UNAVAILABLE)?;
    write_frame(&mut stream, &hello(c, HELLO).map_err(|_| UNAVAILABLE)?)
        .map_err(|_| UNAVAILABLE)?;
    let f = read_frame(&mut stream, false).map_err(|_| UNAVAILABLE)?;
    let actual = authenticate(&stream, &f, c).map_err(|_| 7u32)?;
    if f.kind != ACK || actual != *route {
        return Err(7);
    }
    install(stream, route.clone(), c, f.aux & 2 != 0, f.aux & 4 != 0)
}

pub(super) fn prepare(route: &RpcRoute) -> R<u64> {
    let c = config()?;
    if let Some(id) = existing(route.instance) {
        let actual = mutex(&manager().state)
            .links
            .get(&id)
            .map(|l| l.route.clone());
        return if actual.as_ref() == Some(route) {
            Ok(id)
        } else {
            Err(7)
        };
    }
    if c.route.instance < route.instance {
        return dial(route, &c);
    }
    let mut s = open(route).map_err(|_| UNAVAILABLE)?;
    write_frame(&mut s, &hello(&c, RENDEZVOUS).map_err(|_| UNAVAILABLE)?)
        .map_err(|_| UNAVAILABLE)?;
    let f = read_frame(&mut s, false).map_err(|_| UNAVAILABLE)?;
    if f.kind != ACK || authenticate(&s, &f, &c).map_err(|_| 7u32)? != *route {
        return Err(7);
    }
    let end = Instant::now() + io_budget();
    loop {
        if let Some(id) = existing(route.instance) {
            return Ok(id);
        }
        if Instant::now() >= end {
            return Err(UNAVAILABLE);
        }
        std::thread::sleep(Duration::from_millis(
            crate::resources::current().transport.progress_poll_ms as u64,
        ));
    }
}

fn install(
    stream: UnixStream,
    route: RpcRoute,
    c: &Arc<Config>,
    shared: bool,
    debug: bool,
) -> R<u64> {
    let mut state = mutex(&manager().state);
    if c.stopped.load(Ordering::Acquire)
        || state.links.len() >= crate::resources::current().transport.links
    {
        return Err(13);
    }
    if let Some(l) = state
        .links
        .values()
        .find(|l| l.route.instance == route.instance)
    {
        return if l.route == route { Ok(l.id) } else { Err(7) };
    }
    let id = manager().next.fetch_add(1, Ordering::Relaxed);
    let writer = stream.try_clone().map_err(|_| UNAVAILABLE)?;
    let mut reader = stream.try_clone().map_err(|_| UNAVAILABLE)?;
    let link = Arc::new(Link {
        debug,
        id,
        route,
        stream,
        dead: AtomicBool::new(false),
        queue: Mutex::new(Queue {
            debug: VecDeque::new(),
            control: VecDeque::new(),
            data: VecDeque::new(),
            bytes: 0,
        }),
        ready: Condvar::new(),
        shared: shared::Session::new(
            id,
            c.directory.clone(),
            shared && c.storage.shared,
            c.storage.inline_bytes,
        ),
    });
    crate::debug::event("link_open", crate::debug::id("link", id), 0);
    state.links.insert(id, link.clone());
    drop(state);
    let w = link.clone();
    std::thread::spawn(move || write_loop(writer, w));
    std::thread::spawn(move || {
        // Dispatch is bounded separately so a synchronous handler cannot block the reader,
        // cancellation, replies or the other direction of a full-duplex call.
        let mut high = 0u64;
        while let Ok(mut f) = read_frame(&mut reader, true) {
            if matches!(f.kind, DEBUG_REQUEST | DEBUG_RESPONSE) {
                if !link.debug || debug_frame(&link, f).is_err() {
                    break;
                }
                continue;
            }
            if matches!(
                f.kind,
                shared::OFFER | shared::ACK_REGION | shared::DROP_EXPORT
            ) {
                match link.shared.control(f) {
                    Ok(Some(ack)) => {
                        if link.enqueue(ack).is_err() {
                            break;
                        }
                    }
                    Ok(None) => {}
                    Err(_) => break,
                }
                continue;
            }
            if matches!(
                f.kind,
                shared::SHARED_REQUEST
                    | shared::SHARED_RESPONSE
                    | SHARED_STREAM_OPEN
                    | SHARED_STREAM_DATA
            ) {
                if !link.shared.enabled {
                    break;
                }
                match link.shared.import(&f.body) {
                    Ok(v) => f.view = Some(v),
                    Err(_) => break,
                }
                f.body.clear();
                f.kind = match f.kind {
                    shared::SHARED_REQUEST => REQUEST,
                    shared::SHARED_RESPONSE => RESPONSE,
                    SHARED_STREAM_OPEN => STREAM_OPEN,
                    _ => STREAM_DATA,
                };
            }
            if !matches!(f.kind, REQUEST..=GOODBYE | STREAM_OPEN..=STREAM_END) {
                break;
            }
            if f.kind == GOODBYE {
                if f.id != 0 || f.aux != 0 || !f.meta.is_empty() || !f.body.is_empty() {
                    break;
                }
                break;
            }
            if matches!(f.kind, REQUEST | STREAM_OPEN) {
                if f.id <= high {
                    break;
                }
                high = f.id;
                match super::receive(id, f) {
                    Ok(signals) => {
                        if dispatch(signals).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            } else {
                match super::receive(id, f) {
                    Ok(signals) => {
                        if dispatch(signals).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        }
        link.fail();
    });
    Ok(id)
}

fn write_loop(mut writer: UnixStream, link: Arc<Link>) {
    loop {
        let mut q = mutex(&link.queue);
        while q.control.is_empty()
            && q.debug.is_empty()
            && q.data.is_empty()
            && !link.dead.load(Ordering::Acquire)
        {
            q = link.ready.wait(q).unwrap_or_else(|e| e.into_inner());
        }
        if link.dead.load(Ordering::Acquire) {
            q.data.clear();
            q.control.clear();
            q.debug.clear();
            q.bytes = 0;
            break;
        }
        let (mut f, at) = if let Some(f) = q.control.pop_front() {
            f
        } else if let Some(f) = q.debug.pop_front() {
            f
        } else {
            let f = q.data.pop_front().unwrap();
            q.bytes -= f.0.size();
            f
        };
        drop(q);
        if matches!(f.kind, REQUEST | STREAM_OPEN) && f.aux != 0 {
            let elapsed = at.elapsed().as_millis().min(u64::MAX as u128) as u64;
            if elapsed >= f.aux {
                continue;
            }
            f.aux -= elapsed;
        }
        if matches!(f.kind, REQUEST | RESPONSE | STREAM_OPEN | STREAM_DATA)
            && link.shared.enabled
            && f.body.len() >= link.shared.threshold
        {
            let (offer, descriptor) = match link.shared.export(&f.body) {
                Ok(pair) => pair,
                Err(code) => {
                    if f.kind == STREAM_DATA {
                        super::reject_incoming_stream(link.id, f.id, code);
                    } else if f.kind == RESPONSE {
                        if write_frame(&mut writer, &Frame::control(ERROR, f.id, code as u64))
                            .is_err()
                        {
                            break;
                        }
                    } else {
                        super::reject_outgoing(link.id, f.id, code);
                    }
                    continue;
                }
            };
            link.shared
                .attribute(offer.id, f.capacity.as_ref().map(|t| t.id()));
            let export = offer.id;
            if write_frame(&mut writer, &offer).is_err() {
                break;
            }
            // Publishing the descriptor commits the export even if a partial write
            // subsequently fails. Only DropExport or retirement can end its hold.
            link.shared.commit(export);
            f.kind = match f.kind {
                REQUEST => shared::SHARED_REQUEST,
                RESPONSE => shared::SHARED_RESPONSE,
                STREAM_OPEN => SHARED_STREAM_OPEN,
                _ => SHARED_STREAM_DATA,
            };
            f.body = descriptor.body;
            f.capacity = None;
        }
        if write_frame(&mut writer, &f).is_err() || f.kind == GOODBYE {
            break;
        }
    }
    link.fail();
}

fn dispatch(signals: Vec<Signal>) -> R<()> {
    let (dart, signals): (Vec<_>, Vec<_>) = signals.into_iter().partition(|s| s.dart);
    super::send(dart);
    if signals.is_empty() {
        return Ok(());
    }
    let mut pool = mutex(dispatch_pool());
    let jobs = pool.get_or_insert_with(|| {
        let (tx, rx) = mpsc::sync_channel::<Vec<Signal>>(
            crate::resources::current().transport.dispatch_batches,
        );
        let rx = Arc::new(Mutex::new(rx));
        for _ in 0..crate::resources::current().transport.dispatch_workers {
            let rx = rx.clone();
            std::thread::spawn(move || {
                loop {
                    let job = mutex(&rx).recv();
                    let Ok(signals) = job else {
                        break;
                    };
                    super::send(signals);
                }
            });
        }
        tx
    });
    if signals.is_empty() {
        return Ok(());
    }
    jobs.try_send(signals).map_err(|_| 13u32)
}

fn dispatch_pool() -> &'static Mutex<Option<mpsc::SyncSender<Vec<Signal>>>> {
    static POOL: OnceLock<Mutex<Option<mpsc::SyncSender<Vec<Signal>>>>> = OnceLock::new();
    POOL.get_or_init(Mutex::default)
}

fn debug_pool() -> &'static Mutex<Option<mpsc::SyncSender<DebugJob>>> {
    static POOL: OnceLock<Mutex<Option<mpsc::SyncSender<DebugJob>>>> = OnceLock::new();
    POOL.get_or_init(Mutex::default)
}

pub(super) fn alive(peer: u64) -> bool {
    mutex(&manager().state)
        .links
        .get(&peer)
        .is_some_and(|l| !l.dead.load(Ordering::Acquire))
}

pub(super) fn send(peer: u64, frame: Frame) -> R<()> {
    let l = mutex(&manager().state)
        .links
        .get(&peer)
        .cloned()
        .ok_or(UNAVAILABLE)?;
    l.enqueue(frame)
}

fn return_export(peer: u64, export: u64) {
    let link = mutex(&manager().state).links.get(&peer).cloned();
    if let Some(l) = link {
        let mut q = mutex(&l.queue);
        if let Some((f, _)) = q.control.iter_mut().find(|(f, _)| {
            f.kind == shared::DROP_EXPORT
                && f.body.len()
                    <= crate::resources::current()
                        .shared
                        .return_batch
                        .saturating_sub(1)
                        .saturating_mul(8)
        }) {
            f.body.extend_from_slice(&export.to_be_bytes());
            l.ready.notify_one();
            return;
        }
        drop(q);
        let mut f = Frame::control(shared::DROP_EXPORT, 0, 0);
        f.body.extend_from_slice(&export.to_be_bytes());
        if l.enqueue(f).is_err() {
            let _ = l.stream.shutdown(Shutdown::Both);
        }
    }
}

pub(super) fn interrupt(peer: u64) {
    let l = mutex(&manager().state).links.get(&peer).cloned();
    if let Some(l) = l {
        let _ = l.stream.shutdown(Shutdown::Both);
    }
}

pub(super) fn terminate(peer: u64) {
    let l = mutex(&manager().state).links.get(&peer).cloned();
    if let Some(l) = l {
        l.fail();
    }
}

pub(super) fn broadcast_gone(endpoint: &str) {
    let links: Vec<_> = mutex(&manager().state).links.keys().copied().collect();
    for id in links {
        let mut f = Frame::control(ENDPOINT_GONE, 0, 0);
        f.meta = endpoint.as_bytes().to_vec();
        if send(id, f).is_err() {
            terminate(id);
        }
    }
}

pub(super) fn shutdown() {
    let (config, listener, links) = {
        let mut s = mutex(&manager().state);
        let config = s.config.take();
        if let Some(c) = &config {
            // install takes this same lock and checks stopped, so no handshake
            // can publish a new link after the shutdown snapshot.
            c.stopped.store(true, Ordering::Release);
        }
        (
            config,
            s.listener.take(),
            s.links.values().cloned().collect::<Vec<_>>(),
        )
    };
    if let Some(listener) = listener {
        listener.thread().unpark();
        let _ = listener.join();
    }
    if let Some(c) = config
        && let Some(p) = &c.path
    {
        p.remove();
    }
    for l in &links {
        if l.enqueue(Frame::control(GOODBYE, 0, 0)).is_err() {
            l.fail();
        }
    }
    let end = Instant::now() + io_budget();
    while links.iter().any(|l| !l.dead.load(Ordering::Acquire)) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(
            crate::resources::current().transport.progress_poll_ms as u64,
        ));
    }
    for l in links {
        l.fail();
    }
    mutex(dispatch_pool()).take();
    mutex(debug_pool()).take();
}

pub(super) fn snapshot() -> Value {
    let s = mutex(&manager().state);
    json!({"listener":s.config.is_some(),"handshakes":manager().handshakes.load(Ordering::Relaxed),"links":s.links.len(),
        "queued_bytes":s.links.values().map(|l|mutex(&l.queue).bytes).sum::<usize>(),
        "owners":s.links.values().take(crate::resources::current().diagnostics.snapshot_rows).map(|l|{let q=mutex(&l.queue);json!({"link":l.id,"instance":l.route.instance,"queued":q.data.len(),"control_queued":q.control.len(),"queued_bytes":q.bytes,"storage":l.shared.snapshot()})}).collect::<Vec<_>>()})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(kind: u8, meta: u32, body: u32) -> Vec<u8> {
        let mut h = vec![0; 32];
        h[..4].copy_from_slice(b"FLRP");
        h[4..6].copy_from_slice(&1u16.to_be_bytes());
        h[6] = kind;
        h[24..28].copy_from_slice(&meta.to_be_bytes());
        h[28..32].copy_from_slice(&body.to_be_bytes());
        h
    }

    #[test]
    fn protocol_frames_roundtrip_and_reject_mismatches() {
        let cases: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/protocol/rpc.json"))
                .unwrap();
        for case in cases.as_array().unwrap() {
            let hex = case["hex"].as_str().unwrap();
            let bytes: Vec<u8> = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                .collect();
            let (mut a, mut b) = UnixStream::pair().unwrap();
            a.write_all(&bytes).unwrap();
            a.shutdown(Shutdown::Write).unwrap();
            let parsed = read_frame(&mut b, false);
            assert_eq!(
                parsed.is_ok(),
                case["valid"].as_bool().unwrap(),
                "{}",
                case["name"]
            );
            if let Ok(frame) = parsed {
                let (mut a, mut b) = UnixStream::pair().unwrap();
                write_frame(&mut a, &frame).unwrap();
                let mut actual = vec![0; bytes.len()];
                std::io::Read::read_exact(&mut b, &mut actual).unwrap();
                assert_eq!(actual, bytes);
            }
        }
    }

    #[test]
    fn framing_partial_io_version_and_limits() {
        let (mut a, mut b) = UnixStream::pair().unwrap();
        let task = std::thread::spawn(move || {
            let mut h = header(RESPONSE, 3, 4);
            h.extend_from_slice(b"abcdata");
            for chunk in h.chunks(2) {
                a.write_all(chunk).unwrap();
                std::thread::yield_now();
            }
        });
        let f = read_frame(&mut b, true).unwrap();
        assert_eq!(f.meta, b"abc");
        assert_eq!(f.body, b"data");
        task.join().unwrap();
        for mut h in [
            header(REQUEST, 1025, 0),
            header(REQUEST, 0, (max_body() + 1) as u32),
            header(REQUEST, 0, 0),
        ] {
            if h[24..32] == [0; 8] {
                h[5] = 2;
            }
            let (mut a, mut b) = UnixStream::pair().unwrap();
            a.write_all(&h).unwrap();
            assert!(read_frame(&mut b, false).is_err());
        }
        let (mut a, mut b) = UnixStream::pair().unwrap();
        a.write_all(b"FLR").unwrap();
        drop(a);
        assert!(read_frame(&mut b, false).is_err());
    }

    #[test]
    fn ancillary_handles_are_required_only_at_offer_frame_byte_zero() {
        let (mut a, mut b) = UnixStream::pair().unwrap();
        // Sending a process-local fd number in a body is not handle delivery.
        a.write_all(&header(shared::OFFER, 0, 0)).unwrap();
        assert!(read_frame(&mut b, false).is_err());
        let fd: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        let (a, mut b) = UnixStream::pair().unwrap();
        send_first(&a, b'F', Some(&fd), Instant::now() + io_budget()).unwrap();
        (&a).write_all(&header(RESPONSE, 0, 0)[1..]).unwrap();
        assert!(read_frame(&mut b, false).is_err());
        let (mut a, mut b) = UnixStream::pair().unwrap();
        a.write_all(b"F").unwrap();
        send_first(&a, b'L', Some(&fd), Instant::now() + io_budget()).unwrap();
        a.write_all(&header(shared::OFFER, 0, 0)[2..]).unwrap();
        assert!(read_frame(&mut b, false).is_err());
    }

    #[test]
    fn partial_frame_has_one_deadline() {
        let (mut a, mut b) = UnixStream::pair().unwrap();
        a.write_all(b"F").unwrap();
        let start = Instant::now();
        assert!(read_frame(&mut b, true).is_err());
        assert!(start.elapsed() < io_budget() + Duration::from_secs(1));
    }

    pub(super) fn link() -> (Arc<Link>, UnixStream) {
        let (a, b) = UnixStream::pair().unwrap();
        (
            Arc::new(Link {
                debug: true,
                id: u64::MAX,
                route: RpcRoute {
                    instance: [1; 16],
                    address: "test".into(),
                    secret: [0; 32],
                },
                stream: a,
                dead: AtomicBool::new(false),
                queue: Mutex::new(Queue {
                    debug: VecDeque::new(),
                    control: VecDeque::new(),
                    data: VecDeque::new(),
                    bytes: 0,
                }),
                ready: Condvar::new(),
                shared: shared::Session::new(u64::MAX, String::new(), false, 4096),
            }),
            b,
        )
    }

    #[test]
    fn bounded_queue_reserves_control_and_removes_unsent_cancel() {
        let (l, _) = link();
        for id in 1..=64 {
            l.enqueue(Frame::control(REQUEST, id, 0)).unwrap();
        }
        assert_eq!(l.enqueue(Frame::control(REQUEST, 65, 0)), Err(13));
        l.enqueue(Frame::control(CANCEL, 1, 0)).unwrap();
        assert_eq!(mutex(&l.queue).data.len(), 63);
        assert!(mutex(&l.queue).control.is_empty());
        l.enqueue(Frame::control(CANCEL, 999, 0)).unwrap();
        assert_eq!(mutex(&l.queue).control.len(), 1);
        let (l, _) = link();
        for _ in 0..2 {
            let mut f = Frame::control(RESPONSE, 1, 0);
            f.body = vec![0; max_body() - 32];
            l.enqueue(f).unwrap();
        }
        assert_eq!(mutex(&l.queue).bytes, queue_bytes());
        assert_eq!(l.enqueue(Frame::control(REQUEST, 3, 0)), Err(13));
        l.enqueue(Frame::control(CANCEL, 3, 0)).unwrap();
    }

    #[test]
    fn slow_reader_cannot_keep_writer_alive_forever() {
        let (l, _reader) = link();
        let mut f = Frame::control(RESPONSE, 1, 0);
        f.body = vec![0; max_body()];
        l.enqueue(f).unwrap();
        let start = Instant::now();
        write_loop(l.stream.try_clone().unwrap(), l.clone());
        assert!(l.dead.load(Ordering::Acquire));
        assert!(start.elapsed() < io_budget() + Duration::from_secs(1));
    }

    #[test]
    fn mutual_identity_rejects_wrong_credential_instance_and_route() {
        let (a, _) = UnixStream::pair().unwrap();
        let c = Config {
            route: RpcRoute {
                instance: [1; 16],
                address: "local".into(),
                secret: [8; 32],
            },
            credential: [42; 32],
            stopped: AtomicBool::new(false),
            path: None,
            storage: crate::memory::Config::default(),
            directory: String::new(),
        };
        let other = Config {
            route: RpcRoute {
                instance: [2; 16],
                address: "/tmp/private/p123".into(),
                secret: [9; 32],
            },
            credential: [42; 32],
            stopped: AtomicBool::new(false),
            path: None,
            storage: crate::memory::Config::default(),
            directory: String::new(),
        };
        let mut f = hello(&other, HELLO).unwrap();
        assert!(authenticate(&a, &f, &c).is_ok());
        // The protocol has a fixed capability vocabulary. Optional Shared/Debug subsets
        // interoperate; unknown capabilities require a new protocol major.
        for caps in 0..=15 {
            f.aux = caps;
            assert_eq!(
                authenticate(&a, &f, &c).is_ok(),
                [1, 3, 5, 7].contains(&caps)
            );
        }
        f.aux = 7;
        f.body[0] ^= 1;
        assert!(authenticate(&a, &f, &c).is_err());
        let f = hello(&c, HELLO).unwrap();
        assert!(authenticate(&a, &f, &c).is_err());
    }
}

#[cfg(test)]
mod path_tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn stale_cleanup_preserves_active_foreign_and_replaced_paths() {
        let path = std::path::PathBuf::from(format!("/tmp/frpc-path-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        let stale = path.join("pabcde");
        drop(UnixListener::bind(&stale).unwrap());
        let active = path.join("pbcdef");
        let listener = UnixListener::bind(&active).unwrap();
        let ordinary = path.join("pcdefg");
        std::fs::write(&ordinary, b"preserve").unwrap();
        let link = path.join("pdefgh");
        symlink(&ordinary, &link).unwrap();
        let unrelated = path.join("other.sock");
        drop(UnixListener::bind(&unrelated).unwrap());
        // Stale cleanup is best effort: a 1ms probe can expire under compiler /
        // sanitizer load. Retry the probe, never broaden the unlink criterion.
        let end = Instant::now() + Duration::from_secs(1);
        while stale.exists() {
            clean_stale(&path);
            assert!(Instant::now() < end, "stale socket probe never completed");
        }
        assert!(!stale.exists());
        assert!(active.exists());
        assert!(ordinary.exists());
        assert!(link.exists());
        assert!(unrelated.exists());
        let lease = PathLease::new(active.clone()).unwrap();
        std::fs::rename(&active, path.join("moved")).unwrap();
        let replacement = UnixListener::bind(&active).unwrap();
        drop(lease);
        assert!(active.exists());
        drop(listener);
        drop(replacement);
        std::fs::remove_dir_all(path).unwrap();
    }
}

type DebugReply = R<Value>;

type DebugPending = BTreeMap<(u64, u64), std::sync::mpsc::SyncSender<DebugReply>>;

fn debug_pending() -> &'static Mutex<BTreeMap<(u64, u64), std::sync::mpsc::SyncSender<DebugReply>>>
{
    static P: OnceLock<Mutex<DebugPending>> = OnceLock::new();
    P.get_or_init(Mutex::default)
}

fn valid_debug_resource(v: &Value) -> bool {
    let text = |key: &str| {
        v[key].as_str().is_some_and(|s| {
            !s.is_empty() && s.len() <= crate::resources::current().diagnostics.id_bytes
        })
    };
    text("id")
        && text("kind")
        && text("state")
        && v["attributes"].is_object()
        && v["links"].as_array().is_some_and(|list| {
            list.len() <= crate::resources::current().diagnostics.resource_links
                && list.iter().all(|e| {
                    e["relation"].as_str().is_some_and(|s| {
                        matches!(s, "createdBy" | "managedBy" | "belongsTo" | "holds")
                    }) && e["target"].as_str().is_some_and(|s| {
                        !s.is_empty() && s.len() <= crate::resources::current().diagnostics.id_bytes
                    })
                })
        })
}

fn valid_debug_report(v: &Value, expected: &[u8; 16]) -> bool {
    let source: String = expected.iter().map(|b| format!("{b:02x}")).collect();
    if v["source"] != source
        || !v["started_us"].is_u64()
        || !v["collected_us"].is_u64()
        || v["atomic"] != false
    {
        return false;
    }
    let d = &v["data"];
    if let Some(rows) = d["resources"].as_array() {
        if rows.len()
            > crate::resources::current()
                .diagnostics
                .page_rows
                .max(crate::resources::current().diagnostics.graph_rows)
            || !rows.iter().all(valid_debug_resource)
        {
            return false;
        }
        if d.get("total").is_some() {
            return d["total"].is_u64()
                && (d["nextCursor"].is_null()
                    || d["nextCursor"].as_str().is_some_and(|s| {
                        s.len() <= crate::resources::current().diagnostics.id_bytes
                    }))
                && d["events"]["items"].as_array().is_some_and(|e| {
                    e.len() <= crate::resources::current().diagnostics.event_page
                })
                && d["events"]["errors"].is_object();
        }
        return d["partial"].is_boolean();
    }
    d["gone"].is_boolean() && (d["resource"].is_null() || valid_debug_resource(&d["resource"]))
}

fn debug_frame(link: &Arc<Link>, f: Frame) -> R<()> {
    if f.id == 0 || !f.meta.is_empty() {
        return Err(9);
    }
    if f.kind == DEBUG_RESPONSE {
        let result = if f.aux == 0 {
            serde_json::from_slice::<Value>(&f.body)
                .map_err(|_| 9u32)
                .and_then(|v| {
                    if valid_debug_report(&v, &link.route.instance) {
                        Ok(v)
                    } else {
                        Err(9)
                    }
                })
        } else if f.body.is_empty() && matches!(f.aux, 1 | 5 | 13 | 37) {
            Err(f.aux as u32)
        } else {
            return Err(9);
        };
        if let Some(tx) = mutex(debug_pending()).remove(&(link.id, f.id)) {
            let _ = tx.send(result);
        }
        return Ok(());
    }
    if f.aux != 0 {
        return Err(9);
    }
    if !crate::bootstrap::shared().debug_permission(true) {
        return debug_reply(link, f.id, Err(5));
    }
    // Never collect metadata on the reader: cancellation and final DropExport
    // keep draining even during a slow or saturated Debug request.
    match debug_worker().try_send((Arc::downgrade(link), f)) {
        Ok(()) => Ok(()),
        Err(std::sync::mpsc::TrySendError::Full((_, f))) => debug_reply(link, f.id, Err(13)),
        Err(_) => Err(37),
    }
}

fn debug_reply(link: &Link, id: u64, result: DebugReply) -> R<()> {
    let mut reply = Frame::control(DEBUG_RESPONSE, id, 0);
    match result {
        Ok(data) => reply.body = serde_json::to_vec(&data).unwrap(),
        Err(code) => reply.aux = code as u64,
    }
    link.enqueue(reply)
}

type DebugJob = (std::sync::Weak<Link>, Frame);

fn debug_worker() -> std::sync::mpsc::SyncSender<DebugJob> {
    mutex(debug_pool())
        .get_or_insert_with(|| {
            let (tx, rx) = std::sync::mpsc::sync_channel::<DebugJob>(
                crate::resources::current().diagnostics.worker_jobs,
            );
            let rx = Arc::new(Mutex::new(rx));
            for _ in 0..crate::resources::current().diagnostics.workers {
                let rx = rx.clone();
                std::thread::Builder::new()
                    .name("flex-debug".into())
                    .spawn(move || {
                        loop {
                            let job = mutex(&rx).recv();
                            let Ok((weak, f)) = job else {
                                break;
                            };
                            let Some(link) =
                                weak.upgrade().filter(|l| !l.dead.load(Ordering::Acquire))
                            else {
                                continue;
                            };
                            let result = serde_json::from_slice::<crate::debug::Query>(&f.body)
                                .map_err(|_| 1u32)
                                .and_then(|q| {
                                    if q.include_peers || !q.source.is_empty() {
                                        return Err(1);
                                    }
                                    if !crate::bootstrap::shared().debug_permission(true) {
                                        return Err(5);
                                    }
                                    crate::debug::local(&q)
                                });
                            if debug_reply(&link, f.id, result).is_err() {
                                let _ = link.stream.shutdown(Shutdown::Both);
                            }
                        }
                    })
                    .expect("Debug worker");
            }
            tx
        })
        .clone()
}

pub(super) fn debug_peers(q: &crate::debug::Query) -> R<(Vec<Value>, Vec<Value>)> {
    if !crate::bootstrap::shared().debug_permission(true) {
        return Ok((
            vec![],
            vec![json!({"source":if q.source.is_empty(){"peers"}else{&q.source},"code":5})],
        ));
    }
    let peers: Vec<_> = mutex(&manager().state)
        .links
        .values()
        .map(|l| {
            (
                l.id,
                l.route
                    .instance
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>(),
                l.debug,
            )
        })
        .filter(|(_, name, _)| q.source.is_empty() || q.source == *name)
        .collect();
    let mut missing = Vec::new();
    let mut waiting = Vec::new();
    let mut sources = Vec::new();
    if peers.is_empty() && !q.source.is_empty() {
        missing.push(json!({"source":q.source,"code":37}));
    }
    let end = Instant::now() + Duration::from_millis(q.timeout_ms);
    let mut query = q.clone();
    query.source.clear();
    query.include_peers = false;
    let body = serde_json::to_vec(&query).unwrap();
    static NEXT: AtomicU64 = AtomicU64::new(1);
    for (peer, source, capable) in peers {
        if !capable {
            missing.push(json!({"source":source,"code":8}));
            continue;
        }
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        {
            let mut p = mutex(debug_pending());
            if p.len() >= crate::resources::current().diagnostics.pending {
                missing.push(json!({"source":source,"code":13}));
                continue;
            }
            p.insert((peer, id), tx);
        }
        let mut frame = Frame::control(DEBUG_REQUEST, id, 0);
        frame.body = body.clone();
        if let Err(code) = send(peer, frame) {
            mutex(debug_pending()).remove(&(peer, id));
            missing.push(json!({"source":source,"code":code}));
        } else {
            waiting.push((peer, id, source, rx));
        }
    }
    for (peer, id, source, rx) in waiting {
        match rx
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .unwrap_or(Err(14))
        {
            Ok(data) => sources.push(data),
            Err(code) => missing.push(json!({"source":source,"code":code})),
        }
        mutex(debug_pending()).remove(&(peer, id));
    }
    Ok((sources, missing))
}

pub(super) fn catalog(out: &mut crate::debug::Collector) {
    use crate::debug::{edge, id, record};
    let s = mutex(&manager().state);
    for l in s.links.values() {
        let q = mutex(&l.queue);
        out.push(record(id("link",l.id),"link",if l.dead.load(Ordering::Acquire){"retired"}else{"open"},json!({"source":l.route.instance.iter().map(|b|format!("{b:02x}")).collect::<String>(),"queued":q.data.len(),"queued_bytes":q.bytes,"queue_capacity":queue_count(),"queue_bytes_capacity":queue_bytes(),"control_queued":q.control.len(),"control_capacity":crate::resources::current().transport.control_frames,"debug_queued":q.debug.len(),"debug_capacity":crate::resources::current().diagnostics.queue_frames,"shared":l.shared.enabled}),vec![edge("belongsTo","process:0".into())]));
    }
}

#[cfg(test)]
mod p8_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn cleanup_envelopes_remain_readable_at_full_data_budget() {
        const FLAG: &str = "FLEX_FULL_BUDGET_CONTROL_TEST";
        if std::env::var_os(FLAG).is_none() {
            assert!(std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact","rpc::remote::p8_tests::cleanup_envelopes_remain_readable_at_full_data_budget"]).env(FLAG,"1").status().unwrap().success());
            return;
        }
        let config = crate::memory::Config {
            budget_bytes: 1,
            session_bytes: 1,
            idle_bytes: 0,
            ..Default::default()
        };
        let _config = crate::memory::configure(&config).unwrap();
        let _full = crate::memory::Ticket::new(1, crate::memory::Phase::Active, 0).unwrap();
        for (kind, body) in [
            (CANCEL, vec![]),
            (ERROR, vec![]),
            (shared::ACK_REGION, vec![]),
            (shared::DROP_EXPORT, 1u64.to_be_bytes().to_vec()),
            (DEBUG_RESPONSE, vec![b' '; 12000]),
        ] {
            let (mut a, mut b) = UnixStream::pair().unwrap();
            let mut f = Frame::control(kind, 1, 0);
            f.body = body;
            std::thread::scope(|scope| {
                scope.spawn(|| write_frame(&mut a, &f).unwrap());
                let r = read_frame(&mut b, false).unwrap();
                assert!(r.capacity.is_none());
            });
        }
        let (mut a, mut b) = UnixStream::pair().unwrap();
        let mut f = Frame::control(REQUEST, 1, 0);
        f.body = vec![0];
        write_frame(&mut a, &f).unwrap();
        assert!(read_frame(&mut b, false).is_err());
        let (mut a, mut b) = UnixStream::pair().unwrap();
        let mut f = Frame::control(CANCEL, 1, 0);
        f.body = vec![0; 64];
        write_frame(&mut a, &f).unwrap();
        assert!(read_frame(&mut b, false).is_err());
    }

    #[test]
    fn bounded_frame_mutation_corpus_never_panics_or_waits_for_missing_bytes() {
        let mut seed = 0x517cc1b727220a95u64;
        for n in 0..6000 {
            let (mut tx, mut rx) = UnixStream::pair().unwrap();
            let mut bytes = vec![0; n % 96];
            for b in &mut bytes {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                *b = seed as u8;
            }
            if bytes.len() >= 32 && n % 2 == 0 {
                bytes[..6].copy_from_slice(b"FLRP\0\x01");
                bytes[6] = (n % 18) as u8;
                bytes[7] = 0;
                bytes[24..28].copy_from_slice(&((n % 32) as u32).to_be_bytes());
                bytes[28..32].copy_from_slice(&((n % 64) as u32).to_be_bytes());
            }
            tx.write_all(&bytes).unwrap();
            tx.shutdown(Shutdown::Write).unwrap();
            let _ = read_frame(&mut rx, false);
        }
    }

    #[test]
    fn malformed_debug_reports_cannot_escape_into_language_bindings() {
        let mut report = json!({"source":"01010101010101010101010101010101","started_us":0,"collected_us":1,"atomic":false,"data":{"gone":true,"resource":null}});
        assert!(valid_debug_report(&report, &[1; 16]));
        assert!(!valid_debug_report(&report, &[2; 16]));
        report["data"] = json!({"resources":[{}],"total":1,"events":{}});
        assert!(!valid_debug_report(&report, &[1; 16]));
        report["data"] = json!({"resources":[],"partial":false});
        assert!(valid_debug_report(&report, &[1; 16]));
        report["data"]["resources"] = json!([{"id":"x:1","kind":"x","state":"open","attributes":{},"links":[{"target":3,"relation":"holds"}]}]);
        assert!(!valid_debug_report(&report, &[1; 16]));
    }

    #[test]
    fn debug_timeouts_end_pending_entries_and_do_not_replay() {
        // A deliberately unresponsive authenticated-link stand-in. The Debug
        // collector times out without holding the Link or retrying a request.
        let (link, _rx) = super::tests::link();
        let id = link.id;
        mutex(&manager().state).links.insert(id, link.clone());
        let bootstrap = crate::bootstrap::shared();
        let config = serde_json::json!({"realm":"debug.timeout","role":"host","backend":"local","credential":vec![51;32],"debug":{"enabled":true,"remote":true}});
        let host = bootstrap
            .execute(1, 0, config.to_string().as_bytes())
            .unwrap()
            .handle;
        let q = crate::debug::Query {
            source: link
                .route
                .instance
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
            timeout_ms: 10,
            ..Default::default()
        };
        let before = Instant::now();
        let (sources, missing) = debug_peers(&q).unwrap();
        assert!(sources.is_empty());
        assert_eq!(missing[0]["code"], 14);
        assert!(before.elapsed() < Duration::from_secs(1));
        assert!(mutex(debug_pending()).is_empty());
        assert_eq!(mutex(&link.queue).debug.len(), 1);
        mutex(&manager().state).links.remove(&id);
        bootstrap.execute(7, host, b"").unwrap();
    }
}

#[cfg(test)]
mod resource_tests {
    use super::*;
    static ENTERED: AtomicUsize = AtomicUsize::new(0);
    static GATE: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

    unsafe extern "C" fn blocked(_: u64, _: u64) {
        ENTERED.fetch_add(1, Ordering::AcqRel);
        let mut gate = mutex(&GATE.0);
        while !*gate {
            gate = GATE.1.wait(gate).unwrap();
        }
    }

    fn signal() -> Vec<Signal> {
        vec![Signal {
            callback: blocked as *const () as usize,
            user: 0,
            dart: false,
            request: 0,
        }]
    }

    #[test]
    fn configured_transport_queues_workers_and_shared_regions() {
        const FLAG: &str = "FLEX_RESOURCE_TRANSPORT_TEST";
        if std::env::var_os(FLAG).is_none() {
            assert!(std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact","rpc::remote::resource_tests::configured_transport_queues_workers_and_shared_regions"]).env(FLAG,"1").status().unwrap().success());
            return;
        }
        let config:crate::resources::Config=serde_json::from_value(json!({
            "transport":{"queue_frames":1,"queue_bytes":100,"control_frames":1,"body_bytes":16081,"metadata_bytes":16,"dispatch_workers":2,"dispatch_batches":1},
            "shared":{"exports":1,"offers":1,"return_batch":1},
            "diagnostics":{"queue_frames":1,"response_bytes":64}
        })).unwrap();
        assert!(config.valid());
        let _policy = crate::resources::configure(&config);
        let (link, _) = tests::link();
        link.enqueue(Frame::control(REQUEST, 1, 0)).unwrap();
        assert_eq!(link.enqueue(Frame::control(REQUEST, 2, 0)), Err(13));
        link.enqueue(Frame::control(ERROR, 1, 0)).unwrap();
        assert_eq!(link.enqueue(Frame::control(ERROR, 2, 0)), Err(13));
        link.enqueue(Frame::control(DEBUG_RESPONSE, 1, 0)).unwrap();
        assert_eq!(link.enqueue(Frame::control(DEBUG_RESPONSE, 2, 0)), Err(13));
        // Separate byte admission from frame-count admission.
        let mut wider = config.clone();
        wider.transport.queue_frames = 10;
        {
            let _policy = crate::resources::configure(&wider);
            let (link, _) = tests::link();
            let mut f = Frame::control(RESPONSE, 1, 0);
            f.body = vec![0; 64];
            link.enqueue(f).unwrap();
            assert_eq!(link.enqueue(Frame::control(RESPONSE, 2, 0)), Err(13));
        }
        // The receiver permits alignment padding, while the logical payload is bounded.
        let bytes = crate::data::build_map(crate::data::Limits::default(), |m| {
            m.put_bytes("payload", &vec![7; 16000])
        })
        .unwrap()
        .wire_bytes()
        .to_vec();
        let directory = std::env::temp_dir().to_str().unwrap().to_owned();
        let tx = shared::Session::new(100, directory.clone(), true, 1);
        let rx = shared::Session::new(101, directory, true, 1);
        let (offer, descriptor) = tx.export(&bytes).unwrap();
        assert!(offer.aux > max_body() as u64);
        assert!(matches!(tx.export(&bytes), Err(13)));
        let (mut a, mut b) = UnixStream::pair().unwrap();
        write_frame(&mut a, &offer).unwrap();
        let ack = rx
            .control(read_frame(&mut b, false).unwrap())
            .unwrap()
            .unwrap();
        tx.control(ack).unwrap();
        tx.commit(offer.id);
        let view = rx.import(&descriptor.body).unwrap();
        assert_eq!(view.bytes(), bytes);
        // Two workers enter concurrently, then one batch fits and the next fails immediately.
        dispatch(signal()).unwrap();
        let first = Instant::now() + Duration::from_secs(2);
        while ENTERED.load(Ordering::Acquire) < 1 {
            assert!(Instant::now() < first);
            std::thread::yield_now();
        }
        dispatch(signal()).unwrap();
        let end = Instant::now() + Duration::from_secs(2);
        while ENTERED.load(Ordering::Acquire) < 2 {
            assert!(Instant::now() < end);
            std::thread::yield_now();
        }
        dispatch(signal()).unwrap();
        assert_eq!(dispatch(signal()), Err(13));
        *mutex(&GATE.0) = true;
        GATE.1.notify_all();
        shutdown();
        drop(view);
        tx.stop();
        rx.stop();
    }
}
