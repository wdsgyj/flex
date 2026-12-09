//! Bounded bootstrap/discovery protocol. This does not carry application RPC.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::{UnixListener as StdListener, UnixStream as StdStream};
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

use socket2::{Domain, SockAddr, Socket, Type};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::timeout;

use super::*;

const BASENAME: &str = "r.sock";

fn max_frame() -> usize {
    crate::resources::current().registry.frame_bytes
}

const HELLO: u8 = 1;
const REGISTER: u8 = 2;
const LOOKUP: u8 = 3;
const UNREGISTER: u8 = 4;
const PING: u8 = 5;
const RPC_PUBLISH: u8 = 6;
const RPC_LOOKUP: u8 = 7;
const STAGE: u8 = 8;
const COMMIT: u8 = 9;
const ABORT: u8 = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SocketAddress {
    /// Absolute, existing, private directory shared by the host and clients.
    Path { directory: PathBuf },
    #[cfg(any(target_os = "linux", target_os = "android"))]
    Abstract { name: Vec<u8> },
}

impl SocketAddress {
    pub fn pathname(directory: impl Into<PathBuf>) -> Self {
        Self::Path {
            directory: directory.into(),
        }
    }

    fn path(&self) -> Option<PathBuf> {
        match self {
            Self::Path { directory } => Some(directory.join(BASENAME)),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            Self::Abstract { .. } => None,
        }
    }

    fn validate(&self) -> Result<()> {
        // Query the target layout; never truncate a platform socket address.
        // SAFETY: sockaddr_un is a C POD and zero is a valid representation.
        let capacity = unsafe { std::mem::zeroed::<libc::sockaddr_un>() }
            .sun_path
            .len();
        match self {
            Self::Path { directory } => {
                if !directory.is_absolute()
                    || directory.canonicalize().ok().as_ref() != Some(directory)
                {
                    return Err(RegistryError::new(
                        ErrorCode::InvalidConfig,
                        "socket directory must be absolute, canonical and existing",
                    ));
                }
                let path = directory.join(BASENAME);
                if path.as_os_str().as_bytes().contains(&0) {
                    return Err(RegistryError::new(
                        ErrorCode::InvalidConfig,
                        "socket address contains NUL",
                    ));
                }
                if path.as_os_str().as_bytes().len() >= capacity {
                    return Err(RegistryError::new(
                        ErrorCode::AddressTooLong,
                        "socket pathname exceeds platform byte limit",
                    ));
                }
                let metadata = fs::symlink_metadata(directory).map_err(io_error)?;
                // SAFETY: geteuid has no preconditions.
                if !metadata.is_dir()
                    || metadata.uid() != unsafe { libc::geteuid() }
                    || metadata.mode() & 0o077 != 0
                {
                    return Err(RegistryError::new(
                        ErrorCode::PermissionDenied,
                        "socket directory must be owned by this user and private",
                    ));
                }
            }
            #[cfg(any(target_os = "linux", target_os = "android"))]
            Self::Abstract { name } => {
                if name.is_empty() || name.contains(&0) {
                    return Err(RegistryError::new(
                        ErrorCode::InvalidConfig,
                        "invalid abstract name",
                    ));
                }
                if name.len() + 1 > capacity {
                    return Err(RegistryError::new(
                        ErrorCode::AddressTooLong,
                        "abstract socket name exceeds platform byte limit",
                    ));
                }
            }
        }
        Ok(())
    }

    fn sockaddr(&self) -> Result<SockAddr> {
        self.validate()?;
        match self {
            Self::Path { .. } => SockAddr::unix(self.path().unwrap()).map_err(io_error),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            Self::Abstract { name } => {
                // socket2 encodes leading-NUL names without a trailing NUL,
                // including on Android. No filesystem lookup is performed.
                let mut bytes = vec![0];
                bytes.extend_from_slice(name);
                SockAddr::unix(std::ffi::OsStr::from_bytes(&bytes)).map_err(io_error)
            }
        }
    }
}

fn io_error(error: io::Error) -> RegistryError {
    let code = match error.kind() {
        io::ErrorKind::AddrInUse | io::ErrorKind::WouldBlock => ErrorCode::AddressInUse,
        io::ErrorKind::PermissionDenied => ErrorCode::PermissionDenied,
        io::ErrorKind::TimedOut => ErrorCode::DeadlineExceeded,
        _ => ErrorCode::RegistryUnavailable,
    };
    // Do not leak paths or credentials through errors propagated to bindings.
    RegistryError::new(code, format!("registry I/O failed ({:?})", error.kind()))
}

fn operation_error(operation: &'static str, error: io::Error) -> RegistryError {
    let mut result = io_error(error);
    result.message = format!("{operation}: {}", result.message);
    result
}

/// A pathname lease is kept in the I/O thread until all accepted sockets close.
/// The flock inode is intentionally persistent: unlinking it could split locks.
struct SocketLease {
    _lock: Option<File>,
    owned_path: Option<(PathBuf, u64, u64)>,
}

// Field order also protects cleanup if spawning the I/O thread itself fails:
// close the listener before removing its pathname and releasing its lock.
struct BoundListener {
    listener: StdListener,
    lease: SocketLease,
}

impl Drop for SocketLease {
    fn drop(&mut self) {
        if let Some((path, dev, ino)) = &self.owned_path
            && let Ok(metadata) = fs::symlink_metadata(path)
            && metadata.file_type().is_socket()
            && metadata.dev() == *dev
            && metadata.ino() == *ino
        {
            let _ = fs::remove_file(path);
        }
        // Release explicitly after cleanup. A concurrent fork may temporarily
        // inherit the fd before exec even with CLOEXEC; close alone can leave
        // that shared lock held in the child until it execs.
        if let Some(file) = &self._lock {
            // SAFETY: file owns the fd and this lease owns the acquired flock.
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        }
    }
}

fn bind(address: &SocketAddress) -> Result<(StdListener, SocketLease)> {
    address.validate()?;
    let mut lease = SocketLease {
        _lock: None,
        owned_path: None,
    };
    #[allow(irrefutable_let_patterns)] // Only Path exists on Darwin.
    if let SocketAddress::Path { directory } = address {
        let lockfile = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(directory.join("r.lock"))
            .map_err(io_error)?;
        let metadata = lockfile.metadata().map_err(io_error)?;
        // SAFETY: geteuid has no preconditions.
        if !metadata.is_file()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.nlink() != 1
            || metadata.mode() & 0o077 != 0
        {
            return Err(RegistryError::new(
                ErrorCode::PermissionDenied,
                "unsafe registry lock file",
            ));
        }
        // SAFETY: fd is valid for the lifetime of lockfile.
        if unsafe { libc::flock(lockfile.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(operation_error("lock registry", io::Error::last_os_error()));
        }
        lease._lock = Some(lockfile);
        let path = address.path().unwrap();
        match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                // Even with a lease, refuse to remove regular files/symlinks or
                // a live listener belonging to software not using this lock.
                // SAFETY: geteuid has no preconditions.
                if !metadata.file_type().is_socket() || metadata.uid() != unsafe { libc::geteuid() }
                {
                    return Err(RegistryError::new(
                        ErrorCode::AddressInUse,
                        "registry address is occupied by a non-socket",
                    ));
                }
                let probe = Socket::new(Domain::UNIX, Type::STREAM, None).map_err(io_error)?;
                probe.set_nonblocking(true).map_err(io_error)?;
                match probe.connect(&address.sockaddr()?) {
                    Err(e) if e.raw_os_error() == Some(libc::ECONNREFUSED) => {}
                    Err(e) => {
                        return Err(RegistryError::new(
                            ErrorCode::AddressInUse,
                            format!("registry listener state is uncertain ({:?})", e.kind()),
                        ));
                    }
                    _ => {
                        return Err(RegistryError::new(
                            ErrorCode::AddressInUse,
                            "registry listener exists or its state is uncertain",
                        ));
                    }
                }
                let now = fs::symlink_metadata(&path).map_err(io_error)?;
                if (metadata.dev(), metadata.ino()) != (now.dev(), now.ino()) {
                    return Err(RegistryError::new(
                        ErrorCode::AddressInUse,
                        "registry address changed during recovery",
                    ));
                }
                fs::remove_file(&path).map_err(io_error)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_error(e)),
        }
    }
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None).map_err(io_error)?;
    socket.bind(&address.sockaddr()?).map_err(io_error)?;
    if let Some(path) = address.path() {
        let metadata = fs::symlink_metadata(&path).map_err(io_error)?;
        lease.owned_path = Some((path, metadata.dev(), metadata.ino()));
    }
    socket
        .listen(crate::resources::current().registry.listen_backlog as i32)
        .map_err(io_error)?;
    socket.set_nonblocking(true).map_err(io_error)?;
    Ok((StdListener::from(socket), lease))
}

pub(super) struct Worker {
    stop: watch::Sender<bool>,
    done: mpsc::Receiver<()>,
    thread: Option<thread::JoinHandle<()>>,
}

struct WorkerExit(Arc<Mutex<Catalog>>, mpsc::Sender<()>);

impl Drop for WorkerExit {
    fn drop(&mut self) {
        lock(&self.0).stop();
        let _ = self.1.send(());
    }
}

impl Worker {
    pub fn start(
        address: &SocketAddress,
        config: &RegistryConfig,
        catalog: Arc<Mutex<Catalog>>,
    ) -> Result<Self> {
        Self::start_with_hook(address, config, catalog, || {})
    }

    fn start_with_hook(
        address: &SocketAddress,
        config: &RegistryConfig,
        catalog: Arc<Mutex<Catalog>>,
        hook: impl FnOnce() + Send + 'static,
    ) -> Result<Self> {
        let (listener, lease) = match bind(address) {
            Ok(pair) => pair,
            Err(error) => {
                lock(&catalog).stop();
                return Err(error);
            }
        };
        let failure_catalog = catalog.clone();
        let bound = BoundListener { listener, lease };
        let (stop, stopped) = watch::channel(false);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let (done_tx, done) = mpsc::channel();
        let config = config.clone();
        let startup_timeout = config.startup_timeout;
        let shutdown_timeout = config.shutdown_timeout;
        let thread = thread::Builder::new()
            .name("flex-registry".into())
            .spawn(move || {
                // Capture the whole owner so a failed spawn drops fields in
                // their declared order rather than closure capture order.
                let bound = bound;
                let _end = WorkerExit(catalog.clone(), done_tx);
                // SocketLease drops before End signals completion, even on unwind.
                let _lease = bound.lease;
                // Move out of the closure captures so early runtime creation
                // failure closes the listener before dropping its pathname lease.
                let listener = bound.listener;
                hook();
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(e) => {
                        let _ = ready_tx.send(Err(io_error(e)));
                        return;
                    }
                };
                runtime.block_on(async move {
                    let listener = match UnixListener::from_std(listener) {
                        Ok(listener) => listener,
                        Err(e) => {
                            let _ = ready_tx.send(Err(io_error(e)));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(()));
                    serve(listener, config, catalog, stopped).await;
                });
            })
            .map_err(|e| {
                lock(&failure_catalog).stop();
                io_error(e)
            })?;
        let mut worker = Self {
            stop,
            done,
            thread: Some(thread),
        };
        match ready_rx.recv_timeout(startup_timeout) {
            Ok(Ok(())) => Ok(worker),
            Ok(Err(e)) => {
                lock(&failure_catalog).drain();
                let _ = worker.stop(shutdown_timeout);
                Err(e)
            }
            Err(error) => {
                lock(&failure_catalog).drain();
                let _ = worker.stop(shutdown_timeout);
                Err(RegistryError::new(
                    if error == mpsc::RecvTimeoutError::Timeout {
                        ErrorCode::DeadlineExceeded
                    } else {
                        ErrorCode::Internal
                    },
                    "registry startup did not become ready",
                ))
            }
        }
    }

    pub fn stop(&mut self, budget: Duration) -> Result<()> {
        let _ = self.stop.send(true);
        match self.done.recv_timeout(budget) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(thread) = self.thread.take() {
                    thread.join().map_err(|_| {
                        RegistryError::new(ErrorCode::Internal, "registry worker failed")
                    })?;
                }
                Ok(())
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Err(RegistryError::new(
                ErrorCode::DeadlineExceeded,
                "registry shutdown still draining",
            )),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Never release pathname ownership here. The worker thread owns it.
        let _ = self.stop.send(true);
    }
}

struct SessionGuard {
    staged: Mutex<Vec<PublishedEndpoint>>,
    catalog: Arc<Mutex<Catalog>>,
    id: u64,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        lock(&self.catalog).close_session(self.id);
    }
}

async fn serve(
    listener: UnixListener,
    config: RegistryConfig,
    catalog: Arc<Mutex<Catalog>>,
    mut stopped: watch::Receiver<bool>,
) {
    let mut sessions = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = stopped.changed() => break,
            Some(_) = sessions.join_next(), if !sessions.is_empty() => {},
            accepted = listener.accept() => {
                let (stream, _) = match accepted { Ok(pair) => pair, Err(_) => break };
                // Same-user credential checks are available on Darwin/Linux/Android.
                let allowed = stream.peer_cred().map(|peer| {
                    // SAFETY: geteuid has no preconditions.
                    peer.uid() == unsafe { libc::geteuid() }
                }).unwrap_or(false);
                if !allowed { continue; }
                let id = match lock(&catalog).open_session() { Ok(id) => id, Err(_) => continue };
                let pid=stream.peer_cred().ok().and_then(|p|p.pid()).map(|p|p as u32);
                lock(&catalog).peer_pid(id,pid);
                let guard = SessionGuard { catalog: catalog.clone(), id, staged: Mutex::new(Vec::new()) };
                let config = config.clone();
                sessions.spawn(async move { let _ = handle(stream, guard, config).await; });
            },
        }
    }
    lock(&catalog).drain();
    drop(listener);
    sessions.abort_all();
    while sessions.join_next().await.is_some() {}
}

async fn read_frame(stream: &mut UnixStream, budget: Duration) -> io::Result<Vec<u8>> {
    // Idle long-lived sessions are valid; once the first byte arrives a partial
    // header/body must finish within the frame budget (no slow-drip reset).
    let first = stream.read_u8().await?;
    timeout(budget, async {
        let length = u16::from_be_bytes([first, stream.read_u8().await?]) as usize;
        if length == 0 || length > max_frame() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid frame size",
            ));
        }
        let mut bytes = vec![0; length];
        stream.read_exact(&mut bytes).await?;
        Ok(bytes)
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "partial frame expired"))?
}

async fn write_frame(stream: &mut UnixStream, body: &[u8]) -> io::Result<()> {
    if body.len() > max_frame() || body.len() > u16::MAX as usize {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "registry frame exceeds configured limit",
        ));
    }
    stream.write_u16(body.len() as u16).await?;
    stream.write_all(body).await
}

async fn handle(
    mut stream: UnixStream,
    guard: SessionGuard,
    config: RegistryConfig,
) -> io::Result<()> {
    let authenticated = timeout(config.handshake_timeout, async {
        let hello = read_frame(&mut stream, config.handshake_timeout).await?;
        let result = authenticate(&hello, &config);
        let success = result.is_ok();
        let reply = match result {
            Ok(()) => {
                let mut b = vec![0];
                b.extend_from_slice(&lock(&guard.catalog).snapshot().epoch);
                b
            }
            Err(error) => error_reply(&error),
        };
        write_frame(&mut stream, &reply).await?;
        Ok::<_, io::Error>(success)
    })
    .await;
    if !matches!(authenticated, Ok(Ok(true))) {
        return Ok(());
    }
    loop {
        let request = read_frame(&mut stream, config.handshake_timeout).await?;
        let reply = dispatch(&guard, &request);
        timeout(config.handshake_timeout, write_frame(&mut stream, &reply))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "reply stalled"))??;
    }
}

fn authenticate(hello: &[u8], config: &RegistryConfig) -> Result<()> {
    if hello.first() != Some(&HELLO) || hello.len() < 36 {
        return Err(RegistryError::new(
            ErrorCode::MalformedMessage,
            "invalid registry handshake",
        ));
    }
    if hello[1..3] != 1u16.to_be_bytes() {
        return Err(RegistryError::new(
            ErrorCode::ProtocolMismatch,
            "unsupported registry protocol version",
        ));
    }
    if !config.credential.matches(&hello[3..35]) || &hello[35..] != config.realm.as_bytes() {
        return Err(RegistryError::new(
            ErrorCode::AuthenticationFailed,
            "registry authentication failed",
        ));
    }
    Ok(())
}

fn config_stage_limit() -> usize {
    let r = crate::resources::current();
    r.registry.endpoints.min(r.registry.session_endpoints)
}

fn dispatch(guard: &SessionGuard, request: &[u8]) -> Vec<u8> {
    let result = (|| {
        let mut catalog = lock(&guard.catalog);
        match request.first().copied() {
            Some(STAGE) => {
                let entry: PublishedEndpoint =
                    serde_json::from_slice(&request[1..]).map_err(|_| malformed())?;
                let mut staged = lock(&guard.staged);
                if staged.len() >= config_stage_limit() {
                    return Err(RegistryError::new(
                        ErrorCode::ResourceExhausted,
                        "publication batch capacity exhausted",
                    ));
                }
                staged.push(entry);
                Ok(vec![0])
            }
            Some(COMMIT) if request.len() == 1 => {
                let entries = std::mem::take(&mut *lock(&guard.staged));
                catalog.publish_batch(guard.id, entries)?;
                Ok(vec![0])
            }
            Some(ABORT) if request.len() == 1 => {
                lock(&guard.staged).clear();
                Ok(vec![0])
            }
            Some(REGISTER | LOOKUP) => {
                let name = std::str::from_utf8(&request[1..]).map_err(|_| malformed())?;
                let endpoint = if request[0] == REGISTER {
                    catalog.register(guard.id, name)?
                } else {
                    catalog.lookup(guard.id, name)?
                };
                Ok(endpoint_reply(&endpoint))
            }
            Some(RPC_PUBLISH) => {
                let (endpoint, route): (Endpoint, RpcRoute) =
                    serde_json::from_slice(&request[1..]).map_err(|_| malformed())?;
                catalog.set_rpc_route(guard.id, &endpoint, route)?;
                Ok(vec![0])
            }
            Some(RPC_LOOKUP) => {
                let name = std::str::from_utf8(&request[1..]).map_err(|_| malformed())?;
                let route = catalog.lookup_rpc(guard.id, name)?;
                let mut reply = vec![0];
                reply.extend(serde_json::to_vec(&route).map_err(|_| malformed())?);
                Ok(reply)
            }
            Some(UNREGISTER) if request.len() >= 25 => {
                let endpoint = decode_endpoint(&request[1..])?;
                catalog.unregister(guard.id, &endpoint)?;
                Ok(vec![0])
            }
            Some(PING) if request.len() == 1 => {
                if catalog.snapshot().phase != Phase::Ready {
                    return Err(RegistryError::new(
                        ErrorCode::ShuttingDown,
                        "registry is shutting down",
                    ));
                }
                Ok(vec![0])
            }
            _ => Err(malformed()),
        }
    })();
    result.unwrap_or_else(|error| error_reply(&error))
}

fn endpoint_reply(endpoint: &Endpoint) -> Vec<u8> {
    let mut reply = vec![0];
    reply.extend_from_slice(&endpoint.id.epoch);
    reply.extend_from_slice(&endpoint.id.sequence.to_be_bytes());
    reply.extend_from_slice(endpoint.name.as_bytes());
    reply
}

fn decode_endpoint(bytes: &[u8]) -> Result<Endpoint> {
    if bytes.len() < 25 {
        return Err(malformed());
    }
    let name = std::str::from_utf8(&bytes[24..]).map_err(|_| malformed())?;
    validate_name(name)?;
    Ok(Endpoint {
        name: name.into(),
        id: EndpointId {
            epoch: bytes[..16].try_into().unwrap(),
            sequence: u64::from_be_bytes(bytes[16..24].try_into().unwrap()),
        },
    })
}

fn malformed() -> RegistryError {
    RegistryError::new(ErrorCode::MalformedMessage, "invalid registry message")
}

fn code(error: ErrorCode) -> u8 {
    match error {
        ErrorCode::InvalidConfig => 1,
        ErrorCode::ConfigurationConflict => 2,
        ErrorCode::AddressInUse => 3,
        ErrorCode::AddressTooLong => 4,
        ErrorCode::PermissionDenied => 5,
        ErrorCode::RegistryUnavailable => 6,
        ErrorCode::AuthenticationFailed => 7,
        ErrorCode::ProtocolMismatch => 8,
        ErrorCode::MalformedMessage => 9,
        ErrorCode::DuplicateService => 10,
        ErrorCode::ServiceNotFound => 11,
        ErrorCode::EndpointGone => 12,
        ErrorCode::ResourceExhausted => 13,
        ErrorCode::DeadlineExceeded => 14,
        ErrorCode::ShuttingDown => 15,
        ErrorCode::Internal => 16,
    }
}

fn error_reply(error: &RegistryError) -> Vec<u8> {
    let mut reply = vec![code(error.code)];
    reply.extend_from_slice(error.message.as_bytes());
    reply
}

fn check_reply(reply: &[u8]) -> Result<&[u8]> {
    let Some(status) = reply.first() else {
        return Err(malformed());
    };
    if *status == 0 {
        return Ok(&reply[1..]);
    }
    let codes = [
        ErrorCode::InvalidConfig,
        ErrorCode::ConfigurationConflict,
        ErrorCode::AddressInUse,
        ErrorCode::AddressTooLong,
        ErrorCode::PermissionDenied,
        ErrorCode::RegistryUnavailable,
        ErrorCode::AuthenticationFailed,
        ErrorCode::ProtocolMismatch,
        ErrorCode::MalformedMessage,
        ErrorCode::DuplicateService,
        ErrorCode::ServiceNotFound,
        ErrorCode::EndpointGone,
        ErrorCode::ResourceExhausted,
        ErrorCode::DeadlineExceeded,
        ErrorCode::ShuttingDown,
        ErrorCode::Internal,
    ];
    let error_code = codes
        .get(*status as usize - 1)
        .copied()
        .ok_or_else(malformed)?;
    let message = std::str::from_utf8(&reply[1..]).map_err(|_| malformed())?;
    Err(RegistryError::new(error_code, message))
}

/// Blocking internal client for bootstrap workers/tests. Language register and
/// lookup APIs must schedule these operations off Dart/UI threads.
pub struct RegistryClient {
    stream: StdStream,
    timeout: Duration,
}

impl RegistryClient {
    pub fn connect(
        address: &SocketAddress,
        realm: &str,
        credential: &Credential,
        budget: Duration,
    ) -> Result<Self> {
        validate_name(realm)?;
        if budget.is_zero() || Instant::now().checked_add(budget).is_none() {
            return Err(RegistryError::new(
                ErrorCode::InvalidConfig,
                "connect timeout must be positive",
            ));
        }
        let started = Instant::now();
        let socket = Socket::new(Domain::UNIX, Type::STREAM, None).map_err(io_error)?;
        socket
            .connect_timeout(&address.sockaddr()?, budget)
            .map_err(|e| operation_error("connect registry", e))?;
        let mut client = Self {
            stream: StdStream::from(socket),
            timeout: budget,
        };
        client.stream.set_nonblocking(true).map_err(io_error)?;
        require_peer_uid(&client.stream)?;
        let mut hello = vec![HELLO, 0, 1];
        hello.extend_from_slice(&credential.0);
        hello.extend_from_slice(realm.as_bytes());
        let remaining = budget
            .checked_sub(started.elapsed())
            .filter(|t| !t.is_zero())
            .ok_or_else(|| {
                RegistryError::new(ErrorCode::DeadlineExceeded, "registry connect expired")
            })?;
        let hello_ack = client.exchange_budget(&hello, remaining)?;
        if hello_ack.len() != 16 {
            return Err(malformed());
        }
        Ok(client)
    }

    pub fn register(&mut self, name: &str) -> Result<Endpoint> {
        self.named(REGISTER, name)
    }

    pub fn lookup(&mut self, name: &str) -> Result<Endpoint> {
        self.named(LOOKUP, name)
    }

    fn named(&mut self, op: u8, name: &str) -> Result<Endpoint> {
        validate_name(name)?;
        let mut request = vec![op];
        request.extend_from_slice(name.as_bytes());
        decode_endpoint(&self.exchange(&request)?)
    }

    pub fn unregister(&mut self, endpoint: &Endpoint) -> Result<()> {
        validate_name(&endpoint.name)?;
        let mut request = endpoint_reply(endpoint);
        request[0] = UNREGISTER;
        self.exchange(&request).map(|_| ())
    }

    pub fn set_rpc_route(&mut self, endpoint: &Endpoint, route: RpcRoute) -> Result<()> {
        let mut request = vec![RPC_PUBLISH];
        request.extend(serde_json::to_vec(&(endpoint, route)).map_err(|_| malformed())?);
        self.exchange(&request).map(|_| ())
    }

    pub fn lookup_rpc(&mut self, name: &str) -> Result<(Endpoint, RpcRoute)> {
        validate_name(name)?;
        let mut request = vec![RPC_LOOKUP];
        request.extend_from_slice(name.as_bytes());
        serde_json::from_slice(&self.exchange(&request)?).map_err(|_| malformed())
    }

    pub fn publish_batch(&mut self, entries: Vec<PublishedEndpoint>) -> Result<()> {
        for entry in entries {
            let mut request = vec![STAGE];
            request.extend(serde_json::to_vec(&entry).map_err(|_| malformed())?);
            if let Err(e) = self.exchange(&request) {
                let _ = self.exchange(&[ABORT]);
                return Err(e);
            }
        }
        self.exchange(&[COMMIT]).map(|_| ())
    }

    pub fn ping(&mut self) -> Result<()> {
        self.exchange(&[PING]).map(|_| ())
    }

    fn exchange(&mut self, request: &[u8]) -> Result<Vec<u8>> {
        self.exchange_budget(request, self.timeout)
    }

    fn exchange_budget(&mut self, request: &[u8], budget: Duration) -> Result<Vec<u8>> {
        let deadline = Instant::now()
            .checked_add(budget)
            .ok_or_else(|| RegistryError::new(ErrorCode::InvalidConfig, "timeout is too large"))?;
        if request.len() > max_frame() || request.len() > u16::MAX as usize {
            return Err(RegistryError::new(
                ErrorCode::ResourceExhausted,
                "registry frame exceeds configured limit",
            ));
        }
        let result = (|| {
            let mut outgoing = (request.len() as u16).to_be_bytes().to_vec();
            outgoing.extend_from_slice(request);
            self.write_deadline(&outgoing, deadline)?;
            let mut header = [0; 2];
            self.read_deadline(&mut header, deadline)?;
            let size = u16::from_be_bytes(header) as usize;
            if size == 0 || size > max_frame() {
                return Err(malformed());
            }
            let mut reply = vec![0; size];
            self.read_deadline(&mut reply, deadline)?;
            Ok(reply)
        })();
        let reply = match result {
            Ok(reply) => reply,
            Err(error) => {
                // A partial request/response must never be retried on a now
                // misaligned byte stream. Connection failure ends ownership.
                let _ = self.stream.shutdown(std::net::Shutdown::Both);
                return Err(error);
            }
        };
        check_reply(&reply).map(|body| body.to_vec())
    }

    fn read_deadline(&mut self, mut buffer: &mut [u8], deadline: Instant) -> Result<()> {
        while !buffer.is_empty() {
            remaining(deadline)?;
            match self.stream.read(buffer) {
                Ok(0) => {
                    return Err(RegistryError::new(
                        ErrorCode::RegistryUnavailable,
                        "registry closed the session",
                    ));
                }
                Ok(n) => {
                    buffer = &mut buffer[n..];
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    wait_ready(&self.stream, libc::POLLIN, deadline)?
                }
                Err(e) => return Err(operation_error("read registry", e)),
            }
        }
        Ok(())
    }

    fn write_deadline(&mut self, mut buffer: &[u8], deadline: Instant) -> Result<()> {
        while !buffer.is_empty() {
            remaining(deadline)?;
            match self.stream.write(buffer) {
                Ok(0) => {
                    return Err(RegistryError::new(
                        ErrorCode::RegistryUnavailable,
                        "registry closed the session",
                    ));
                }
                Ok(n) => buffer = &buffer[n..],
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    wait_ready(&self.stream, libc::POLLOUT, deadline)?
                }
                Err(e) => return Err(operation_error("write registry", e)),
            }
        }
        Ok(())
    }
}

fn wait_ready(stream: &StdStream, events: libc::c_short, deadline: Instant) -> Result<()> {
    loop {
        let left = remaining(deadline)?;
        let millis = left
            .as_millis()
            .saturating_add(u128::from(left.subsec_nanos() % 1_000_000 != 0));
        let mut fd = libc::pollfd {
            fd: stream.as_raw_fd(),
            events,
            revents: 0,
        };
        // SAFETY: fd points to one initialized pollfd; stream owns its fd.
        let status = unsafe { libc::poll(&mut fd, 1, millis.min(i32::MAX as u128) as i32) };
        if status > 0 {
            // HUP/ERR also wake the caller to read queued data or the error.
            return Ok(());
        }
        if status < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(operation_error("wait registry", error));
            }
        }
    }
}

fn require_peer_uid(stream: &StdStream) -> Result<()> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let uid = {
        // SAFETY: buffer and size point to valid initialized C storage.
        let mut credentials = unsafe { std::mem::zeroed::<libc::ucred>() };
        let mut size = std::mem::size_of_val(&credentials) as libc::socklen_t;
        let status = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut credentials as *mut libc::ucred).cast(),
                &mut size,
            )
        };
        if status != 0 {
            return Err(operation_error(
                "get peer identity",
                io::Error::last_os_error(),
            ));
        }
        credentials.uid
    };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let uid = {
        let mut uid = 0;
        let mut gid = 0;
        // SAFETY: uid and gid are writable and stream owns a live fd.
        if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } != 0 {
            return Err(operation_error(
                "get peer identity",
                io::Error::last_os_error(),
            ));
        }
        uid
    };
    // SAFETY: geteuid has no preconditions.
    if uid != unsafe { libc::geteuid() } {
        return Err(RegistryError::new(
            ErrorCode::PermissionDenied,
            "registry peer identity is not allowed",
        ));
    }
    Ok(())
}

fn remaining(deadline: Instant) -> Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|t| !t.is_zero())
        .ok_or_else(|| {
            RegistryError::new(ErrorCode::DeadlineExceeded, "registry operation expired")
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn startup_timeout_retains_lease_and_tracks_rollback_until_thread_exits() {
        let mut random = [0; 8];
        getrandom::getrandom(&mut random).unwrap();
        let directory = PathBuf::from(format!("/tmp/flex-start-{}", u64::from_ne_bytes(random)));
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let directory = directory.canonicalize().unwrap();
        let address = SocketAddress::pathname(&directory);
        let mut config =
            RegistryConfig::in_process("startup.test", Credential::generate().unwrap());
        config.backend = Backend::Unix(address.clone());
        config.startup_timeout = Duration::from_millis(10);
        config.shutdown_timeout = Duration::from_millis(10);
        let catalog = Arc::new(Mutex::new(Catalog::new(&config).unwrap()));
        let (resume, blocked) = mpsc::channel();
        let error = Worker::start_with_hook(&address, &config, catalog.clone(), move || {
            let _ = blocked.recv();
        })
        .err()
        .unwrap();
        assert_eq!(error.code, ErrorCode::DeadlineExceeded);
        assert_eq!(lock(&catalog).snapshot().phase, Phase::Draining);
        let runtime = RegistryRuntime::default();
        lock(&runtime.progress).catalog = Some(catalog.clone());
        assert!(runtime.diagnostics().rollback_pending);
        assert_eq!(
            runtime.shutdown().unwrap_err().code,
            ErrorCode::ShuttingDown
        );
        assert_eq!(runtime.debug_snapshot().unwrap().phase, Phase::Draining);
        assert_eq!(
            runtime.initialize(config.clone()).err().unwrap().code,
            ErrorCode::ShuttingDown
        );
        assert!(directory.join(BASENAME).exists());
        resume.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while lock(&catalog).snapshot().phase != Phase::Stopped {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        assert!(!runtime.diagnostics().rollback_pending);
        assert!(!directory.join(BASENAME).exists());
        runtime.initialize(config.clone()).unwrap();
        runtime.shutdown().unwrap();
        // An early worker panic before readiness also rolls back and signals.
        let catalog = Arc::new(Mutex::new(Catalog::new(&config).unwrap()));
        assert!(
            Worker::start_with_hook(&address, &config, catalog.clone(), || panic!(
                "injected startup fault"
            ))
            .is_err()
        );
        assert_eq!(lock(&catalog).snapshot().phase, Phase::Stopped);
        assert!(!directory.join(BASENAME).exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn shutdown_timeout_keeps_draining_and_address_owned_until_worker_exits() {
        let mut random = [0; 8];
        getrandom::getrandom(&mut random).unwrap();
        let suffix: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let directory = PathBuf::from(format!("/tmp/flex-stop-{suffix}"));
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let directory = directory.canonicalize().unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(directory.clone());
        let address = SocketAddress::pathname(&directory);
        let mut config = RegistryConfig::in_process("test.stop", Credential::generate().unwrap());
        config.backend = Backend::Unix(address.clone());
        config.shutdown_timeout = Duration::from_millis(10);
        let catalog = Arc::new(Mutex::new(Catalog::new(&config).unwrap()));
        let (listener, lease) = bind(&address).unwrap();
        let (stop, _) = watch::channel(false);
        let (done_tx, done) = mpsc::channel();
        let (resume, blocked) = mpsc::channel();
        let worker_catalog = catalog.clone();
        // Inject a stalled worker with real address ownership; no production
        // hooks and no sleep-based scheduling assumptions are needed.
        let thread = thread::spawn(move || {
            let _end = WorkerExit(worker_catalog, done_tx);
            let _lease = lease;
            let _listener = listener;
            let _ = blocked.recv();
        });
        let registry = Arc::new(Registry {
            config: config.clone(),
            catalog,
            worker: Mutex::new(Some(Worker {
                stop,
                done,
                thread: Some(thread),
            })),
        });
        let runtime = RegistryRuntime {
            current: Mutex::new(Some(registry.clone())),
            progress: Mutex::default(),
        };
        let session = registry.open_local_session().unwrap();
        session.register("test.endpoint").unwrap();
        assert_eq!(
            runtime.shutdown().unwrap_err().code,
            ErrorCode::DeadlineExceeded
        );
        assert_eq!(registry.snapshot().phase, Phase::Draining);
        assert_eq!(
            runtime.initialize(config.clone()).err().unwrap().code,
            ErrorCode::ShuttingDown
        );
        assert_eq!(
            session.register("new").unwrap_err().code,
            ErrorCode::ShuttingDown
        );
        let competitor = RegistryRuntime::default();
        assert_eq!(
            competitor.initialize(config.clone()).err().unwrap().code,
            ErrorCode::AddressInUse
        );
        assert!(directory.join(BASENAME).exists());
        resume.send(()).unwrap();
        // Allow a generous join budget after releasing the injected stall.
        lock(&registry.worker)
            .as_mut()
            .unwrap()
            .stop(Duration::from_secs(2))
            .unwrap();
        runtime.shutdown().unwrap();
        assert_eq!(registry.snapshot().phase, Phase::Stopped);
        assert_eq!(registry.snapshot().sessions, 0);
        assert!(!directory.join(BASENAME).exists());
        competitor.initialize(config).unwrap();
        drop(session);
        drop(registry); // An old owner must not unlink the replacement.
        assert!(directory.join(BASENAME).exists());
        competitor.shutdown().unwrap();
    }
}
