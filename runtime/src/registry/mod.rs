//! Registry lifecycle and session-owned service catalog, not the RPC data plane.

mod catalog;
#[cfg(all(unix, not(target_os = "ios")))]
mod transport;
#[cfg(all(unix, not(target_os = "ios")))]
pub use transport::{RegistryClient, SocketAddress};

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use catalog::Catalog;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    InvalidConfig,
    ConfigurationConflict,
    AddressInUse,
    AddressTooLong,
    PermissionDenied,
    RegistryUnavailable,
    AuthenticationFailed,
    ProtocolMismatch,
    MalformedMessage,
    DuplicateService,
    ServiceNotFound,
    EndpointGone,
    ResourceExhausted,
    DeadlineExceeded,
    ShuttingDown,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryError {
    pub code: ErrorCode,
    pub message: String,
}

impl RegistryError {
    pub(crate) fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for RegistryError {}

pub type Result<T> = std::result::Result<T, RegistryError>;

/// Bootstrap credential, internal to the platform host. Never returned by debug.
#[derive(Clone, PartialEq, Eq)]
pub struct Credential([u8; 32]);

impl Credential {
    /// Import a credential delivered by the trusted platform bootstrap. This is
    /// an internal host interface, never a register/lookup parameter or log field.
    pub fn from_bootstrap_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn generate() -> Result<Self> {
        let mut bytes = [0; 32];
        getrandom::getrandom(&mut bytes)
            .map_err(|_| RegistryError::new(ErrorCode::Internal, "credential generation failed"))?;
        Ok(Self(bytes))
    }

    #[cfg(all(unix, not(target_os = "ios")))]
    fn matches(&self, candidate: &[u8]) -> bool {
        candidate.len() == 32
            && self
                .0
                .iter()
                .zip(candidate)
                .fold(0u8, |a, (b, c)| a | (b ^ c))
                == 0
    }
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credential([REDACTED])")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Backend {
    InProcess,
    #[cfg(all(unix, not(target_os = "ios")))]
    Unix(SocketAddress),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryConfig {
    pub realm: String,
    pub backend: Backend,
    pub credential: Credential,
    pub startup_timeout: Duration,
    pub handshake_timeout: Duration,
    pub shutdown_timeout: Duration,
    pub max_sessions: usize,
    pub max_endpoints: usize,
    pub max_endpoints_per_session: usize,
}

impl RegistryConfig {
    pub fn in_process(realm: impl Into<String>, credential: Credential) -> Self {
        Self {
            realm: realm.into(),
            backend: Backend::InProcess,
            credential,
            startup_timeout: Duration::from_millis(
                crate::resources::Registry::default().startup_ms as u64,
            ),
            handshake_timeout: Duration::from_millis(
                crate::resources::Registry::default().handshake_ms as u64,
            ),
            shutdown_timeout: Duration::from_millis(
                crate::resources::Registry::default().shutdown_ms as u64,
            ),
            max_sessions: crate::resources::Registry::default().sessions,
            max_endpoints: crate::resources::Registry::default().endpoints,
            max_endpoints_per_session: crate::resources::Registry::default().session_endpoints,
        }
    }

    fn validate(&self) -> Result<()> {
        validate_name(&self.realm)?;
        let now = std::time::Instant::now();
        if [
            self.startup_timeout,
            self.handshake_timeout,
            self.shutdown_timeout,
        ]
        .into_iter()
        .any(|budget| budget.is_zero() || now.checked_add(budget).is_none())
            || self.max_sessions == 0
            || self.max_endpoints == 0
            || self.max_endpoints_per_session == 0
        {
            return Err(RegistryError::new(
                ErrorCode::InvalidConfig,
                "timeouts must be positive and representable; limits must be positive",
            ));
        }
        Ok(())
    }
}

pub(crate) fn validate_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > crate::resources::current().registry.name_bytes
        || name.contains('\0')
    {
        return Err(RegistryError::new(
            ErrorCode::InvalidConfig,
            "name exceeds configured UTF-8 byte limit, is empty or contains NUL",
        ));
    }
    Ok(())
}

/// These identifiers are internal Rust protocol types, not language API fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EndpointId {
    pub epoch: [u8; 16],
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Endpoint {
    pub name: String,
    pub id: EndpointId,
}

/// Atomic discovery publication preserves the original local endpoint identity.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishedEndpoint {
    pub endpoint: Endpoint,
    pub route: Option<RpcRoute>,
}

/// Private discovery data. Never included in resource snapshots or public API.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RpcRoute {
    pub instance: [u8; 16],
    pub address: String,
    pub secret: [u8; 32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Ready,
    Draining,
    Stopped,
}

#[derive(Debug, Clone)]
pub struct RegistrySnapshot {
    pub phase: Phase,
    pub epoch: [u8; 16],
    pub sessions: usize,
    pub session_ids: Vec<u64>,
    pub session_pids: BTreeMap<u64, Option<u32>>,
    pub endpoints: Vec<Endpoint>,
    /// Endpoint -> owning registry session, diagnostic identifiers only.
    pub ownership: BTreeMap<String, u64>,
}

pub struct Registry {
    config: RegistryConfig,
    catalog: Arc<Mutex<Catalog>>,
    #[cfg(all(unix, not(target_os = "ios")))]
    worker: Mutex<Option<transport::Worker>>,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Never silently continue operating a poisoned catalog/lifecycle.
    mutex
        .lock()
        .expect("registry invariant failure: poisoned lock")
}

impl Registry {
    fn start(config: RegistryConfig, progress: &mut StartupProgress) -> Result<Self> {
        progress.stage = "validate";
        config.validate()?;
        progress.stage = "catalog";
        let catalog = Arc::new(Mutex::new(Catalog::new(&config)?));
        progress.catalog = Some(catalog.clone());
        #[cfg(all(unix, not(target_os = "ios")))]
        let worker = match &config.backend {
            Backend::Unix(address) => {
                progress.stage = "listener-worker-readiness";
                Some(transport::Worker::start(address, &config, catalog.clone())?)
            }
            Backend::InProcess => None,
        };
        progress.stage = "ready";
        progress.catalog = None;
        Ok(Self {
            config,
            catalog,
            #[cfg(all(unix, not(target_os = "ios")))]
            worker: Mutex::new(worker),
        })
    }

    pub fn open_local_session(self: &Arc<Self>) -> Result<LocalSession> {
        let id = lock(&self.catalog).open_session()?;
        Ok(LocalSession {
            registry: self.clone(),
            id,
        })
    }

    pub fn snapshot(&self) -> RegistrySnapshot {
        lock(&self.catalog).snapshot()
    }

    fn shutdown(&self) -> Result<()> {
        // Establish the rejection point before asking I/O tasks to stop.
        lock(&self.catalog).drain();
        #[cfg(all(unix, not(target_os = "ios")))]
        {
            let mut worker = lock(&self.worker);
            if let Some(running) = worker.as_mut() {
                running.stop(self.config.shutdown_timeout)?;
                *worker = None;
            }
        }
        lock(&self.catalog).stop();
        Ok(())
    }
}

impl Drop for Registry {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

/// Session drop only withdraws discovery entries. It does not invalidate RPC
/// connections or data views (those belong to separate runtime components).
pub struct LocalSession {
    registry: Arc<Registry>,
    id: u64,
}

impl LocalSession {
    pub(crate) fn debug_identity(&self) -> ([u8; 16], u64) {
        (lock(&self.registry.catalog).epoch, self.id)
    }

    pub fn register(&self, name: &str) -> Result<Endpoint> {
        lock(&self.registry.catalog).register(self.id, name)
    }

    pub fn lookup(&self, name: &str) -> Result<Endpoint> {
        lock(&self.registry.catalog).lookup(self.id, name)
    }

    pub fn set_rpc_route(&self, endpoint: &Endpoint, route: RpcRoute) -> Result<()> {
        lock(&self.registry.catalog).set_rpc_route(self.id, endpoint, route)
    }

    pub fn lookup_rpc(&self, name: &str) -> Result<(Endpoint, RpcRoute)> {
        lock(&self.registry.catalog).lookup_rpc(self.id, name)
    }

    #[cfg(all(unix, not(target_os = "ios")))]
    pub(crate) fn published(&self) -> Vec<PublishedEndpoint> {
        lock(&self.registry.catalog).published(self.id)
    }

    pub fn unregister(&self, endpoint: &Endpoint) -> Result<()> {
        lock(&self.registry.catalog).unregister(self.id, endpoint)
    }
}

impl Drop for LocalSession {
    fn drop(&mut self) {
        lock(&self.registry.catalog).close_session(self.id);
    }
}

/// Host-only lifecycle manager. Clients never call initialize to elect a host.
/// A platform bootstrap calls this on a worker, not a Dart/UI execution thread.
#[derive(Default)]
pub struct RegistryRuntime {
    current: Mutex<Option<Arc<Registry>>>,
    progress: Mutex<StartupProgress>,
}

#[derive(Default)]
struct StartupProgress {
    stage: &'static str,
    elapsed_us: u64,
    last_error: Option<RegistryError>,
    catalog: Option<Arc<Mutex<Catalog>>>,
}

#[derive(Debug, Clone)]
pub struct LifecycleDiagnostics {
    pub stage: &'static str,
    pub elapsed_us: u64,
    pub last_error: Option<RegistryError>,
    pub rollback_pending: bool,
}

impl RegistryRuntime {
    pub fn diagnostics(&self) -> LifecycleDiagnostics {
        let p = lock(&self.progress);
        LifecycleDiagnostics {
            stage: p.stage,
            elapsed_us: p.elapsed_us,
            last_error: p.last_error.clone(),
            rollback_pending: p
                .catalog
                .as_ref()
                .is_some_and(|c| lock(c).snapshot().phase != Phase::Stopped),
        }
    }

    pub(crate) fn debug_snapshot(&self) -> Option<RegistrySnapshot> {
        self.snapshot().or_else(|| {
            lock(&self.progress)
                .catalog
                .as_ref()
                .map(|c| lock(c).snapshot())
        })
    }

    pub fn snapshot(&self) -> Option<RegistrySnapshot> {
        lock(&self.current).as_ref().map(|r| r.snapshot())
    }

    pub fn initialize(&self, config: RegistryConfig) -> Result<Arc<Registry>> {
        // Serializes start/stop and conflicting multi-engine bootstrap. There
        // are no language callbacks while this lock is held.
        let mut current = lock(&self.current);
        if let Some(registry) = current.as_ref() {
            match registry.snapshot().phase {
                Phase::Ready if registry.config == config => return Ok(registry.clone()),
                Phase::Ready => {
                    return Err(RegistryError::new(
                        ErrorCode::ConfigurationConflict,
                        "runtime is initialized with different settings",
                    ));
                }
                Phase::Draining => {
                    return Err(RegistryError::new(
                        ErrorCode::ShuttingDown,
                        "previous shutdown has not completed",
                    ));
                }
                Phase::Stopped => {}
            }
        }
        let mut progress = lock(&self.progress);
        if progress
            .catalog
            .as_ref()
            .is_some_and(|c| lock(c).snapshot().phase != Phase::Stopped)
        {
            return Err(RegistryError::new(
                ErrorCode::ShuttingDown,
                "failed startup is still rolling back",
            ));
        }
        progress.catalog = None;
        let start = std::time::Instant::now();
        let result = Registry::start(config, &mut progress);
        progress.elapsed_us = start.elapsed().as_micros().min(u64::MAX as u128) as u64;
        progress.last_error = result.as_ref().err().cloned();
        let registry = Arc::new(result?);
        *current = Some(registry.clone());
        Ok(registry)
    }

    pub fn shutdown(&self) -> Result<()> {
        let mut current = lock(&self.current);
        if let Some(registry) = current.as_ref() {
            let start = std::time::Instant::now();
            let result = registry.shutdown();
            let mut progress = lock(&self.progress);
            progress.stage = if result.is_ok() {
                "stopped"
            } else {
                "draining"
            };
            progress.elapsed_us = start.elapsed().as_micros().min(u64::MAX as u128) as u64;
            progress.last_error = result.as_ref().err().cloned();
            result?;
        }
        if self.diagnostics().rollback_pending {
            return Err(RegistryError::new(
                ErrorCode::ShuttingDown,
                "failed startup is still rolling back",
            ));
        }
        *current = None;
        Ok(())
    }
}

impl Drop for RegistryRuntime {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}
