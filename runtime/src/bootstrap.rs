//! Internal platform bootstrap. The language business API will live above this.
mod cross;
use crate::registry::*;
use serde::Deserialize;
use serde_json::{Value, json};
#[cfg(any(target_os = "android", target_os = "linux"))]
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub realm: String,
    pub role: String,
    pub backend: String,
    #[serde(default)]
    pub directory: String,
    pub credential: Vec<u8>,
    #[serde(default)]
    pub resources: crate::resources::Config,
    #[serde(default)]
    pub debug: crate::debug::Config,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            realm: "app.flex.default".into(),
            role: "host".into(),
            backend: "local".into(),
            directory: String::new(),
            credential: Vec::new(),
            resources: crate::resources::Config::default(),
            debug: crate::debug::Config::default(),
        }
    }
}

pub(crate) fn parse_config(bytes: &[u8]) -> Result<Config> {
    serde_json::from_slice(bytes)
        .map_err(|_| invalid("invalid runtime configuration or unknown resource field"))
}

#[derive(Clone, Debug)]
pub struct Reply {
    pub handle: u64,
    pub data: Value,
}

impl Reply {
    fn empty() -> Self {
        Self {
            handle: 0,
            data: json!({}),
        }
    }
}

struct Context {
    registry_owner: Option<([u8; 16], u64)>,
    label: String,
    session: Mutex<Option<LocalSession>>,
}

struct State {
    debug: crate::debug::Config,
    config: Option<Config>,
    host: u64,
    draining: bool,
    closed: bool,
    upgrade: Option<Arc<cross::Attempt>>,
    bridge: Option<Arc<cross::Bridge>>,
    upgrade_error: Option<RegistryError>,
    next: u64,
    contexts: BTreeMap<u64, Arc<Context>>,
    events: VecDeque<Value>,
    lost_events: u64,
}

pub struct Bootstrap {
    publication: Mutex<()>,
    state: Mutex<State>,
    runtime: RegistryRuntime,
    #[cfg(all(unix, not(target_os = "ios")))]
    cross_runtime: Arc<RegistryRuntime>,
    instance: [u8; 16],
}

fn mutex<T>(v: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    v.lock().unwrap_or_else(|e| e.into_inner())
}

fn error(code: ErrorCode, message: &str) -> RegistryError {
    RegistryError::new(code, message)
}

fn invalid(message: &str) -> RegistryError {
    error(ErrorCode::InvalidConfig, message)
}

fn closed() -> RegistryError {
    error(ErrorCode::RegistryUnavailable, "context has ended")
}

fn parse<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|_| invalid("invalid bootstrap request"))
}

fn next(state: &mut State) -> Result<u64> {
    let n = state.next;
    state.next = n
        .checked_add(1)
        .ok_or_else(|| error(ErrorCode::ResourceExhausted, "handle space exhausted"))?;
    Ok(n)
}

fn credential(config: &Config) -> Result<Credential> {
    let bytes: [u8; 32] = config
        .credential
        .as_slice()
        .try_into()
        .map_err(|_| invalid("credential requires 32 bytes"))?;
    Ok(Credential::from_bootstrap_bytes(bytes))
}

#[cfg(all(unix, not(target_os = "ios")))]
fn address(config: &Config) -> Result<SocketAddress> {
    match config.backend.as_str() {
        "pathname" => {
            if config.directory.is_empty() {
                return Err(invalid("private short directory required"));
            }
            let path = std::path::Path::new(&config.directory)
                .canonicalize()
                .map_err(|_| {
                    error(
                        ErrorCode::PermissionDenied,
                        "bootstrap directory unavailable",
                    )
                })?;
            Ok(SocketAddress::pathname(path))
        }
        #[cfg(any(target_os = "android", target_os = "linux"))]
        "abstract" => {
            // Fixed short logical prefix plus realm and UID isolation. The digest
            // is a name, not an authentication credential.
            let digest = Sha256::digest(
                format!("{}:{}", unsafe { libc::geteuid() }, config.realm).as_bytes(),
            );
            let suffix: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
            Ok(SocketAddress::Abstract {
                name: format!("flex.registry.{suffix}").into_bytes(),
            })
        }
        _ => Err(invalid("unsupported socket backend")),
    }
}

fn registry_config(config: &Config) -> Result<RegistryConfig> {
    validate_name(&config.realm)?;
    if !matches!(config.role.as_str(), "host" | "client") || !config.resources.valid() {
        return Err(invalid("invalid role, timeout or context limit"));
    }
    let mut result = RegistryConfig::in_process(&config.realm, credential(config)?);
    result.startup_timeout = Duration::from_millis(config.resources.registry.startup_ms as u64);
    result.handshake_timeout = Duration::from_millis(config.resources.registry.handshake_ms as u64);
    result.shutdown_timeout = Duration::from_millis(config.resources.registry.shutdown_ms as u64);
    result.max_sessions = config.resources.registry.sessions;
    result.max_endpoints = config.resources.registry.endpoints;
    result.max_endpoints_per_session = config.resources.registry.session_endpoints;
    if config.backend == "local" {
        if config.role != "host" {
            return Err(invalid("local backend requires host role"));
        }
    } else {
        #[cfg(all(unix, not(target_os = "ios")))]
        {
            result.backend = Backend::Unix(address(config)?);
        }
        #[cfg(not(all(unix, not(target_os = "ios"))))]
        {
            return Err(invalid("this platform supports only the local backend"));
        }
    }
    Ok(result)
}

fn endpoint_json(e: &Endpoint) -> Value {
    json!({"name": e.name, "epoch": e.id.epoch, "sequence": e.id.sequence})
}

fn endpoint(bytes: &[u8]) -> Result<Endpoint> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Wire {
        name: String,
        epoch: [u8; 16],
        sequence: u64,
    }
    let w: Wire = parse(bytes)?;
    validate_name(&w.name)?;
    Ok(Endpoint {
        name: w.name,
        id: EndpointId {
            epoch: w.epoch,
            sequence: w.sequence,
        },
    })
}

impl Default for Bootstrap {
    fn default() -> Self {
        let mut instance = [0; 16];
        getrandom::getrandom(&mut instance).expect("OS randomness unavailable");
        Self {
            publication: Mutex::new(()),
            state: Mutex::new(State {
                debug: crate::debug::Config::default(),
                config: None,
                host: 0,
                draining: false,
                closed: false,
                upgrade: None,
                bridge: None,
                upgrade_error: None,
                next: 1,
                contexts: BTreeMap::new(),
                events: VecDeque::new(),
                lost_events: 0,
            }),
            runtime: RegistryRuntime::default(),
            #[cfg(all(unix, not(target_os = "ios")))]
            cross_runtime: Arc::new(RegistryRuntime::default()),
            instance,
        }
    }
}

impl Bootstrap {
    pub(crate) fn debug_permission(&self, remote: bool) -> bool {
        {
            let state = mutex(&self.state);
            state.debug.enabled && (!remote || state.debug.remote)
        }
    }

    pub(crate) fn catalog(&self, out: &mut crate::debug::Collector) {
        use crate::debug::{edge, id, record};
        let state = mutex(&self.state);
        let life = self.runtime.diagnostics();
        let snap = self.runtime.debug_snapshot();
        out.push(record("process:0".into(),"process",if state.config.is_some(){"running"}else{"uninitialized"},json!({"pid":std::process::id(),"stage":if state.upgrade_error.is_some(){"cross-process-upgrade"}else{life.stage},"last_error":state.upgrade_error.as_ref().or(life.last_error.as_ref()).map(|e|crate::abi::error_code(e.code)),"rollback_pending":life.rollback_pending,"elapsed_us":life.elapsed_us,"phase":snap.as_ref().map(|s|format!("{:?}",s.phase))}),vec![]));
        out.push(record("registry:0".into(),"registry",snap.as_ref().map(|s|format!("{:?}",s.phase)).as_deref().unwrap_or("absent"),json!({"stage":if state.upgrade_error.is_some(){"cross-process-upgrade"}else{life.stage},"last_error":state.upgrade_error.as_ref().or(life.last_error.as_ref()).map(|e|crate::abi::error_code(e.code)),"rollback_pending":life.rollback_pending}),vec![edge("managedBy","process:0".into())]));
        if let Some(attempt) = &state.upgrade {
            out.push(record(
                "upgrade:0".into(),
                "upgrade",
                "preparing",
                json!({"role":attempt.options.role,"waiters":attempt.waiters()}),
                vec![edge("managedBy", "process:0".into())],
            ));
        }
        #[cfg(all(unix, not(target_os = "ios")))]
        {
            let progress = self.cross_runtime.diagnostics();
            let snapshot = self.cross_runtime.debug_snapshot();
            out.push(record("registry:cross".into(), "registry", snapshot.as_ref().map(|s| format!("{:?}",s.phase)).as_deref().unwrap_or("absent"), json!({"stage":progress.stage,"rollback_pending":progress.rollback_pending,"sessions":snapshot.as_ref().map(|s|s.sessions),"endpoints":snapshot.as_ref().map(|s|s.endpoints.len())}), vec![edge("managedBy", "process:0".into())]));
            if let Some(s) = snapshot {
                let epoch: String = s.epoch.iter().map(|b| format!("{b:02x}")).collect();
                for e in s.endpoints {
                    let owner = s.ownership[&e.name];
                    let endpoint_epoch: String =
                        e.id.epoch.iter().map(|b| format!("{b:02x}")).collect();
                    out.push(record(
                        format!("cross_endpoint:{endpoint_epoch}:{}", e.id.sequence),
                        "endpoint",
                        "published",
                        json!({"name":e.name}),
                        vec![edge("belongsTo", format!("cross_session:{epoch}:{owner}"))],
                    ));
                }
                for n in s.session_ids {
                    out.push(record(
                        format!("cross_session:{epoch}:{n}"),
                        "session",
                        "open",
                        json!({"pid":s.session_pids.get(&n)}),
                        vec![edge("managedBy", "registry:cross".into())],
                    ));
                }
            }
            if let Some(bridge) = &state.bridge {
                out.push(record(
                    "registry_session:cross".into(),
                    "session",
                    "client_socket",
                    json!({"role":bridge.options.role}),
                    vec![edge("managedBy", "process:0".into())],
                ));
            }
        }
        for (n, c) in &state.contexts {
            if c.registry_owner.is_none() {
                out.push(record(
                    id("registry_session", *n),
                    "session",
                    "client_socket",
                    json!({"pid":std::process::id()}),
                    vec![edge("belongsTo", id("context", *n))],
                ));
            }
            out.push(record(
                id("context", *n),
                "context",
                "open",
                json!({"label":c.label}),
                vec![edge("belongsTo", "process:0".into())],
            ));
        }
        // The registry already captures authenticated session ownership. Metadata
        // includes endpoints, never method lists or private RPC routes.
        if let Some(s) = snap {
            let epoch: String = s.epoch.iter().map(|b| format!("{b:02x}")).collect();

            for e in s.endpoints {
                let owner = s.ownership[&e.name];
                let session = format!("session:{epoch}:{owner}");
                out.push(record(
                    format!("endpoint:{epoch}:{}", e.id.sequence),
                    "endpoint",
                    "published",
                    json!({"name":e.name}),
                    vec![edge("belongsTo", session)],
                ));
            }
            for n in s.session_ids {
                let context = state
                    .contexts
                    .iter()
                    .find(|(_, c)| c.registry_owner == Some((s.epoch, n)))
                    .map(|(id, _)| *id);
                let mut links = vec![edge("managedBy", "registry:0".into())];
                if let Some(c) = context {
                    links.push(edge("belongsTo", id("context", c)));
                }
                out.push(record(
                    format!("session:{epoch}:{n}"),
                    "session",
                    "open",
                    json!({"pid":s.session_pids.get(&n)}),
                    links,
                ));
            }
        }
    }

    pub(crate) fn with_context<T>(&self, id: u64, body: impl FnOnce() -> T) -> Option<T> {
        let state = mutex(&self.state);
        if !state.contexts.contains_key(&id) {
            return None;
        }
        Some(body())
    }

    pub fn instance(&self) -> [u8; 16] {
        self.instance
    }

    fn event(&self, op: u32, start: Instant, result: &Result<Reply>) {
        let mut state = mutex(&self.state);
        while state.events.len() >= crate::resources::current().bootstrap.events {
            state.events.pop_front();
            state.lost_events += 1;
        }
        state.events.push_back(json!({"operation":op,"elapsed_us":start.elapsed().as_micros().min(u64::MAX as u128) as u64,
            "error":result.as_ref().err().map(|e| format!("{:?}", e.code))}));
    }

    pub fn execute(&self, op: u32, handle: u64, bytes: &[u8]) -> Result<Reply> {
        let start = Instant::now();
        let result = self.command(op, handle, bytes);
        if op != 13 {
            self.event(op, start, &result);
            crate::debug::event(
                "bootstrap",
                crate::debug::id("context", handle),
                result
                    .as_ref()
                    .err()
                    .map_or(0, |e| crate::abi::error_code(e.code)),
            );
        }
        result
    }

    fn default_config(&self) -> Result<Config> {
        let mut credential = vec![0; 32];
        getrandom::getrandom(&mut credential)
            .map_err(|_| error(ErrorCode::Internal, "credential generation failed"))?;
        Ok(Config {
            realm: "app.flex.default".into(),
            role: "host".into(),
            backend: "local".into(),
            directory: String::new(),
            credential,
            resources: crate::resources::Config::default(),
            debug: crate::debug::Config::default(),
        })
    }

    fn ensure_local(&self, state: &mut State) -> Result<()> {
        if state.draining || state.closed {
            return Err(error(
                ErrorCode::ShuttingDown,
                "runtime is closing or closed",
            ));
        }
        if state.config.is_none() {
            self.initialize_local(state, self.default_config()?)?;
        }
        Ok(())
    }

    fn initialize_local(&self, state: &mut State, mut config: Config) -> Result<Reply> {
        if !config.resources.rpc.valid() || (config.debug.remote && !config.debug.enabled) {
            return Err(invalid("invalid RPC limits or Debug permission"));
        }
        if !config.resources.storage.valid() {
            return Err(invalid("invalid storage budgets"));
        }
        if state.draining {
            return Err(error(
                ErrorCode::ShuttingDown,
                "previous runtime is still draining",
            ));
        }
        if state.config.is_some() {
            return Err(error(
                ErrorCode::ConfigurationConflict,
                "runtime is already initialized",
            ));
        }
        if !config.resources.valid() {
            return Err(invalid("invalid resource configuration"));
        }
        if config.credential.is_empty() {
            config.credential = vec![0; 32];
            getrandom::getrandom(&mut config.credential)
                .map_err(|_| error(ErrorCode::Internal, "credential generation failed"))?;
        }
        let resource_configuration = crate::resources::configure(&config.resources);
        let rc = registry_config(&config)?;
        let storage_configuration = crate::memory::configure(&config.resources.storage)
            .ok_or_else(|| {
                error(
                    ErrorCode::ResourceExhausted,
                    "storage budget below current usage",
                )
            })?;
        self.runtime.initialize(rc)?;
        let host = next(state)?;
        crate::rpc::configure_limits(config.resources.rpc.clone());
        state.debug = config.debug.clone();
        state.config = Some(config);
        state.closed = false;
        state.upgrade_error = None;
        storage_configuration.commit();
        resource_configuration.commit();
        state.host = host;
        Ok(Reply {
            handle: host,
            data: json!({"instance":self.instance}),
        })
    }

    fn shutdown(&self, capability: Option<(u64, bool)>) -> Result<Reply> {
        let attempt = {
            let mut state = mutex(&self.state);
            if state.draining {
                return Err(error(ErrorCode::ShuttingDown, "runtime is still draining"));
            }
            if state.config.is_none() && state.upgrade.is_none() {
                state.closed = true;
                return Ok(Reply::empty());
            }
            let client = state
                .bridge
                .as_ref()
                .is_some_and(|b| b.options.role == "client")
                || state.host == 0;
            if capability.is_some_and(|(handle, detach)| {
                detach != client || (!detach && state.host != handle)
            }) {
                return Err(error(
                    ErrorCode::PermissionDenied,
                    "runtime lifecycle capability mismatch",
                ));
            }
            state.draining = true;
            state.upgrade.clone()
        };
        // A leader may not yet own publication. Join it before taking the lock,
        // so shutdown cannot return while an upgrade can still create resources.
        if let Some(attempt) = attempt {
            let _ = attempt.wait();
        }
        let publication = mutex(&self.publication);
        #[cfg(all(unix, not(target_os = "ios")))]
        if let Err(e) = self.cross_runtime.shutdown() {
            mutex(&self.state).draining = false;
            return Err(e);
        }
        if let Err(e) = self.runtime.shutdown() {
            mutex(&self.state).draining = false;
            return Err(e);
        }
        let (contexts, bridge) = {
            let mut state = mutex(&self.state);
            let contexts = std::mem::take(&mut state.contexts);
            let bridge = state.bridge.take();
            state.config = None;
            state.host = 0;
            state.closed = true;
            (contexts, bridge)
        };
        drop(bridge);
        drop(publication);
        for (id, context) in contexts {
            crate::rpc::close(id);
            mutex(&context.session).take();
        }
        crate::rpc::shutdown_remote();
        mutex(&self.state).draining = false;
        Ok(Reply::empty())
    }

    fn command(&self, op: u32, handle: u64, bytes: &[u8]) -> Result<Reply> {
        match op {
            14 => Ok(Reply {
                handle: 0,
                data: serde_json::to_value(&*crate::resources::current())
                    .expect("resource configuration serialization"),
            }),
            1 => {
                let mut config = if bytes == b"null" {
                    self.default_config()?
                } else {
                    parse_config(bytes)?
                };
                if !matches!(config.role.as_str(), "host" | "client") {
                    return Err(invalid("runtime role must be host or client"));
                }
                if !matches!(config.backend.as_str(), "local" | "pathname" | "abstract") {
                    return Err(invalid("invalid runtime backend"));
                }
                let cross = if config.backend == "local" {
                    None
                } else {
                    Some(cross::Options {
                        role: if config.role == "host" {
                            "server"
                        } else {
                            "client"
                        }
                        .into(),
                        realm: config.realm.clone(),
                        backend: config.backend.clone(),
                        directory: config.directory.clone(),
                        credential: config.credential.clone(),
                    })
                };
                if config.backend == "local" && config.role != "host" {
                    return Err(invalid("local mode has no client role"));
                }
                config.backend = "local".into();
                config.role = "host".into();
                config.directory.clear();
                // Do not queue a duplicate initialization behind socket startup.
                // initialize_local rechecks after acquiring publication.
                if mutex(&self.state).config.is_some() {
                    return Err(error(
                        ErrorCode::ConfigurationConflict,
                        "runtime is already initialized",
                    ));
                }
                let publication = mutex(&self.publication);
                let reply = self.initialize_local(&mut mutex(&self.state), config)?;
                drop(publication);
                if let Some(options) = cross {
                    self.upgrade(
                        &serde_json::to_vec(&options).expect("cross-process options serialization"),
                    )?;
                }
                Ok(reply)
            }
            15 => self.upgrade(bytes),
            16 => self.export_client(),
            17 => self.shutdown(None),
            2 => {
                let label: String = parse(bytes)?;
                validate_name(&label)?;
                let _publication = mutex(&self.publication);
                let mut state = mutex(&self.state);
                self.ensure_local(&mut state)?;
                let config = state.config.as_ref().unwrap();
                if state.contexts.len() >= config.resources.bootstrap.contexts {
                    return Err(error(ErrorCode::ResourceExhausted, "context limit reached"));
                }
                if !self
                    .runtime
                    .snapshot()
                    .is_some_and(|s| s.phase == Phase::Ready)
                {
                    return Err(error(
                        ErrorCode::RegistryUnavailable,
                        "registry has stopped; explicit shutdown and recovery required",
                    ));
                }
                let session = self
                    .runtime
                    .initialize(registry_config(config)?)?
                    .open_local_session()?;
                let registry_owner = Some(session.debug_identity());
                let id = next(&mut state)?;
                state.contexts.insert(
                    id,
                    Arc::new(Context {
                        registry_owner,
                        label,
                        session: Mutex::new(Some(session)),
                    }),
                );
                Ok(Reply {
                    handle: id,
                    data: json!({}),
                })
            }
            3 => {
                let publication = mutex(&self.publication);
                let (context, bridge) = {
                    let mut state = mutex(&self.state);
                    (state.contexts.remove(&handle), state.bridge.clone())
                };
                if let Some(context) = context {
                    let mut session = mutex(&context.session);
                    #[cfg(all(unix, not(target_os = "ios")))]
                    if let (Some(s), Some(b)) = (session.as_ref(), bridge.as_ref()) {
                        for entry in s.published() {
                            let _ = mutex(&b.client).unregister(&entry.endpoint);
                        }
                    }
                    session.take();
                }
                #[cfg(not(all(unix, not(target_os = "ios"))))]
                let _ = bridge;
                drop(publication);
                crate::rpc::close(handle);
                Ok(Reply::empty())
            }
            4..=6 | 10 | 11 => {
                // Discovery and route publication are one local transaction.
                // Business calls never acquire this management lock.
                let publication = mutex(&self.publication);
                let bridge = {
                    let state = mutex(&self.state);
                    if !state.contexts.contains_key(&handle) {
                        return Err(closed());
                    }
                    if state.draining || state.closed {
                        return Err(error(
                            ErrorCode::ShuttingDown,
                            "runtime is closing or closed",
                        ));
                    }
                    state.bridge.clone()
                };
                #[cfg(not(all(unix, not(target_os = "ios"))))]
                let _ = &bridge;
                let context = mutex(&self.state)
                    .contexts
                    .get(&handle)
                    .cloned()
                    .ok_or_else(closed)?;
                let mut session_guard = mutex(&context.session);
                let session = session_guard.as_mut().ok_or_else(closed)?;
                let mut withdrawn = None;
                let result = match op {
                    4 | 5 | 10 | 11 => {
                        let (name, registration): (String, u64) = if op == 10 {
                            #[derive(Deserialize)]
                            struct Registration {
                                name: String,
                                registration: u64,
                            }
                            let r: Registration = parse(bytes)?;
                            (r.name, r.registration)
                        } else {
                            (parse(bytes)?, 0)
                        };
                        let e = if op == 4 || op == 10 {
                            session.register(&name)?
                        } else {
                            match session.lookup(&name) {
                                Ok(e) => e,
                                Err(e) if e.code == ErrorCode::ServiceNotFound => {
                                    #[cfg(all(unix, not(target_os = "ios")))]
                                    if let Some(b) = &bridge {
                                        mutex(&b.client).lookup(&name)?
                                    } else {
                                        return Err(e);
                                    }
                                    #[cfg(not(all(unix, not(target_os = "ios"))))]
                                    return Err(e);
                                }
                                Err(e) => return Err(e),
                            }
                        };
                        let data = endpoint_json(&e);
                        let key = data.to_string();
                        if op == 10
                            && let Err(code) = crate::rpc::bind(handle, registration, key.clone())
                        {
                            {
                                let _ = session.unregister(&e);
                            }
                            return Err(error(
                                ErrorCode::RegistryUnavailable,
                                &format!("RPC registration failed ({code})"),
                            ));
                        }
                        if op == 10 {
                            let route = crate::rpc::route(self.instance);
                            let result = session.set_rpc_route(&e, route);
                            if let Err(failure) = result {
                                {
                                    let _ = session.unregister(&e);
                                }
                                drop(session_guard);
                                drop(publication);
                                crate::rpc::withdraw(&key);
                                return Err(failure);
                            }
                        }
                        #[cfg(all(unix, not(target_os = "ios")))]
                        if (op == 4 || op == 10)
                            && let Some(b) = &bridge
                        {
                            let entry = PublishedEndpoint {
                                endpoint: e.clone(),
                                route: if op == 10 {
                                    Some(crate::rpc::route(self.instance))
                                } else {
                                    None
                                },
                            };
                            if let Err(failure) = mutex(&b.client).publish_batch(vec![entry]) {
                                let _ = session.unregister(&e);
                                drop(session_guard);
                                drop(publication);
                                if op == 10 {
                                    crate::rpc::withdraw(&key);
                                }
                                return Err(failure);
                            }
                        }
                        if op == 11 {
                            let connection = match crate::rpc::lookup(handle, &key) {
                                Ok(token) => token,
                                Err(_) => {
                                    let (actual, route) = match session.lookup_rpc(&name) {
                                        Ok(v) => v,
                                        Err(e) => {
                                            #[cfg(all(unix, not(target_os = "ios")))]
                                            if let Some(b) = &bridge {
                                                mutex(&b.client).lookup_rpc(&name)?
                                            } else {
                                                return Err(e);
                                            }
                                            #[cfg(not(all(unix, not(target_os = "ios"))))]
                                            return Err(e);
                                        }
                                    };
                                    if actual.id != e.id {
                                        return Err(error(
                                            ErrorCode::EndpointGone,
                                            "endpoint changed during discovery; explicitly lookup again",
                                        ));
                                    }
                                    if route.instance == self.instance {
                                        return Err(error(
                                            ErrorCode::EndpointGone,
                                            "local RPC registration has ended",
                                        ));
                                    }
                                    crate::rpc::lookup_remote(handle,&key,&route).map_err(|code|error(ErrorCode::RegistryUnavailable,&format!("RPC peer preparation failed ({code}); explicitly lookup again")))?
                                }
                            };
                            return Ok(Reply {
                                handle: connection,
                                data,
                            });
                        }
                        data
                    }
                    _ => {
                        let e = endpoint(bytes)?;
                        // Revoke only after registry verifies ownership below.
                        session.unregister(&e)?;
                        #[cfg(all(unix, not(target_os = "ios")))]
                        if let Some(b) = &bridge {
                            let _ = mutex(&b.client).unregister(&e);
                        }
                        withdrawn = Some(endpoint_json(&e).to_string());
                        json!({})
                    }
                };
                drop(session_guard);
                drop(publication);
                if let Some(key) = withdrawn {
                    crate::rpc::withdraw(&key);
                }
                Ok(Reply {
                    handle: 0,
                    data: result,
                })
            }
            7 => self.shutdown(Some((handle, false))),
            8 => {
                // Internal in-process diagnostics only. Does not expose token,
                // credential, payload or a remote Debug service.
                let state = mutex(&self.state);
                let snapshot = self.runtime.snapshot();
                let lifecycle = self.runtime.diagnostics();
                Ok(Reply {
                    handle: 0,
                    data: json!({"instance":self.instance,"role":state.bridge.as_ref().map(|b| b.options.role.as_str()).or_else(||state.config.as_ref().map(|_|"local")),"draining":state.draining,"upgrading":state.upgrade.is_some(),"upgrade_waiters":state.upgrade.as_ref().map_or(0,|a|a.waiters()),
                    "phase":snapshot.as_ref().map(|s| format!("{:?}",s.phase)),
                    "lifecycle":{"stage":lifecycle.stage,"elapsed_us":lifecycle.elapsed_us,"last_error":lifecycle.last_error.map(|e|format!("{:?}",e.code)),"rollback_pending":lifecycle.rollback_pending},
                    "sessions":snapshot.as_ref().map(|s|s.sessions),
                    "endpoints":snapshot.as_ref().map(|s|s.ownership.clone()),
                    "storage":crate::memory::snapshot(),"data":crate::data::abi::snapshot(),"rpc":crate::rpc::snapshot(),
                    "contexts":state.contexts.iter().map(|(id,c)|json!({"id":id,"label":c.label})).collect::<Vec<_>>(),
                    "events":state.events,"lost_events":state.lost_events}),
                })
            }
            9 => self.shutdown(Some((handle, true))),
            12 => {
                // Host-only broker stop. Contexts, handlers and established data
                // links are independent and remain usable; discovery fails.
                let state = mutex(&self.state);
                if state.host == 0 || state.host != handle {
                    return Err(error(
                        ErrorCode::PermissionDenied,
                        "host capability required",
                    ));
                }
                #[cfg(all(unix, not(target_os = "ios")))]
                if let Some(b) = &state.bridge
                    && let Some(server) = &b.server
                {
                    server.shutdown()?;
                    return Ok(Reply::empty());
                }
                self.runtime.shutdown()?;
                Ok(Reply::empty())
            }
            13 => {
                if !parse::<Value>(bytes)?.is_object() {
                    return Err(invalid("Debug requires an object"));
                }
                let query: crate::debug::Query = parse(bytes)?;
                let data = crate::debug::execute(&query).map_err(|code| {
                    error(
                        match code {
                            5 => ErrorCode::PermissionDenied,
                            13 => ErrorCode::ResourceExhausted,
                            _ => ErrorCode::InvalidConfig,
                        },
                        "Debug request rejected",
                    )
                })?;
                Ok(Reply { handle: 0, data })
            }
            _ => Err(invalid("unknown bootstrap operation")),
        }
    }
}

pub fn shared() -> &'static Bootstrap {
    static BOOTSTRAP: OnceLock<Bootstrap> = OnceLock::new();
    BOOTSTRAP.get_or_init(Bootstrap::default)
}
