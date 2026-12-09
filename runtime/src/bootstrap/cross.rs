//! Process-wide, single-flight upgrade; notifications run outside management locks.
use super::*;
use serde::Serialize;
use std::sync::{
    Condvar,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Options {
    pub role: String,
    #[serde(default)]
    pub realm: String,
    #[serde(default)]
    pub backend: String,
    #[serde(default)]
    pub directory: String,
    #[serde(default)]
    pub credential: Vec<u8>,
}

pub(super) struct Attempt {
    pub options: Options,
    result: Mutex<Option<Result<Reply>>>,
    changed: Condvar,
    waiters: AtomicUsize,
}

impl Attempt {
    pub(super) fn wait(&self) -> Result<Reply> {
        self.waiters.fetch_add(1, Ordering::AcqRel);
        let mut result = mutex(&self.result);
        while result.is_none() {
            result = self.changed.wait(result).unwrap_or_else(|e| e.into_inner());
        }
        self.waiters.fetch_sub(1, Ordering::AcqRel);
        result.as_ref().unwrap().clone()
    }

    pub(super) fn waiters(&self) -> usize {
        self.waiters.load(Ordering::Acquire)
    }

    fn finish(&self, result: Result<Reply>) {
        *mutex(&self.result) = Some(result);
        self.changed.notify_all();
    }
}

pub(super) struct Bridge {
    pub options: Options,
    #[cfg(all(unix, not(target_os = "ios")))]
    pub client: Mutex<RegistryClient>,
    #[cfg(all(unix, not(target_os = "ios")))]
    pub server: Option<Arc<RegistryRuntime>>,
}

impl Bootstrap {
    fn cross_options(&self, mut options: Options, config: &Config) -> Result<Options> {
        if !matches!(options.role.as_str(), "server" | "client") {
            return Err(invalid("cross-process role must be server or client"));
        }
        if cfg!(target_os = "ios") {
            return Err(invalid("iOS supports only local communication"));
        }
        if options.role == "client"
            && (options.realm.is_empty()
                || options.backend.is_empty()
                || options.credential.len() != 32)
        {
            return Err(invalid("client requires exported server configuration"));
        }
        if options.realm.is_empty() {
            options.realm = config.realm.clone();
        }
        if options.credential.is_empty() {
            options.credential = config.credential.clone();
        }
        if options.backend.is_empty() {
            options.backend = if cfg!(any(target_os = "android", target_os = "linux")) {
                "abstract"
            } else {
                "pathname"
            }
            .into();
        }
        if !matches!(options.backend.as_str(), "pathname" | "abstract") {
            return Err(invalid(
                "cross-process communication requires a socket backend",
            ));
        }
        if options.backend == "pathname" {
            if options.directory.is_empty() {
                return Err(invalid(
                    "pathname backend requires an existing private short directory",
                ));
            }
            options.directory = std::path::Path::new(&options.directory)
                .canonicalize()
                .map_err(|_| {
                    error(
                        ErrorCode::PermissionDenied,
                        "bootstrap directory unavailable",
                    )
                })?
                .to_str()
                .ok_or_else(|| invalid("directory must be UTF-8"))?
                .to_owned();
        } else {
            options.directory.clear();
        }
        let check = options.config(config);
        registry_config(&check)?;
        Ok(options)
    }

    pub(super) fn upgrade(&self, bytes: &[u8]) -> Result<Reply> {
        let options: Options = parse(bytes)?;
        // Normalization does not mutate runtime policy or generate credentials.
        let (attempt, leader, base) = {
            let mut state = mutex(&self.state);
            if state.draining || state.closed {
                return Err(error(
                    ErrorCode::ShuttingDown,
                    "runtime is closing or closed",
                ));
            }
            self.ensure_local(&mut state)?;
            let config = state.config.as_ref().unwrap().clone();
            let options = self.cross_options(options, &config)?;
            if let Some(bridge) = &state.bridge {
                if bridge.options != options {
                    return Err(error(
                        ErrorCode::ConfigurationConflict,
                        "cross-process configuration conflicts",
                    ));
                }
                return Ok(Reply {
                    handle: state.host,
                    data: json!({"instance": self.instance}),
                });
            }
            if config.backend != "local" {
                return Err(error(
                    ErrorCode::ConfigurationConflict,
                    "runtime already has a cross-process configuration",
                ));
            }
            if let Some(attempt) = &state.upgrade {
                if attempt.options != options {
                    return Err(error(
                        ErrorCode::ConfigurationConflict,
                        "another cross-process upgrade uses different settings",
                    ));
                }
                (attempt.clone(), false, config)
            } else {
                let attempt = Arc::new(Attempt {
                    options,
                    result: Mutex::new(None),
                    changed: Condvar::new(),
                    waiters: AtomicUsize::new(0),
                });
                state.upgrade = Some(attempt.clone());
                (attempt, true, config)
            }
        };
        if !leader {
            return attempt.wait();
        }
        self.complete_upgrade(&attempt, || self.perform_upgrade(&attempt.options, &base))
    }

    fn complete_upgrade(
        &self,
        attempt: &Arc<Attempt>,
        prepare: impl FnOnce() -> Result<Bridge>,
    ) -> Result<Reply> {
        // Catch the entire transaction so a panic cannot strand joined callers.
        // A panic faults Core rather than pretending local state is recoverable.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _publication = mutex(&self.publication);
            let prepared = prepare();
            let mut state = mutex(&self.state);
            match prepared {
                Ok(bridge) if !state.draining && !state.closed => {
                    state.bridge = Some(Arc::new(bridge));
                    Ok(Reply {
                        handle: state.host,
                        data: json!({"instance": self.instance}),
                    })
                }
                Ok(_) => Err(error(
                    ErrorCode::ShuttingDown,
                    "runtime closed during upgrade",
                )),
                Err(e) => Err(e),
            }
        }))
        .unwrap_or_else(|_| {
            crate::abi::mark_faulted();
            Err(error(
                ErrorCode::Internal,
                "cross-process upgrade failed internally",
            ))
        });
        // Teardown can deliver completion notifications. Reentry must not need
        // the publication lock. Keep single-flight active until rollback ends.
        let result = if result.is_err() {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::rpc::shutdown_remote();
                #[cfg(all(unix, not(target_os = "ios")))]
                let _ = self.cross_runtime.shutdown();
            })) {
                Ok(()) => result,
                Err(_) => {
                    crate::abi::mark_faulted();
                    Err(error(
                        ErrorCode::Internal,
                        "cross-process rollback failed internally",
                    ))
                }
            }
        } else {
            result
        };
        let mut state = mutex(&self.state);
        let result = if state.draining
            && result
                .as_ref()
                .is_err_and(|e| e.code != ErrorCode::Internal)
        {
            Err(error(
                ErrorCode::ShuttingDown,
                "runtime closed during upgrade",
            ))
        } else {
            result
        };
        state.upgrade_error = result.as_ref().err().cloned();
        // Publish the result before allowing a retry, including failures.
        attempt.finish(result.clone());
        state.upgrade = None;
        result
    }

    #[cfg(all(unix, not(target_os = "ios")))]
    fn perform_upgrade(&self, options: &Options, base: &Config) -> Result<Bridge> {
        if self.cross_runtime.diagnostics().rollback_pending {
            return Err(error(
                ErrorCode::ShuttingDown,
                "previous startup is still rolling back",
            ));
        }
        let config = options.config(base);
        let rc = registry_config(&config)?;
        if mutex(&self.state).draining {
            return Err(error(ErrorCode::ShuttingDown, "runtime is closing"));
        }
        let server = if options.role == "server" {
            let server = self.cross_runtime.clone();
            server.initialize(rc.clone())?;
            Some(server)
        } else {
            None
        };
        crate::rpc::initialize_remote(&config, self.instance).map_err(|code| {
            error(
                ErrorCode::RegistryUnavailable,
                &format!("RPC listener initialization failed ({code})"),
            )
        })?;
        let mut client = RegistryClient::connect(
            &address(&config)?,
            &config.realm,
            &rc.credential,
            Duration::from_millis(base.resources.registry.handshake_ms as u64),
        )?;
        let contexts = mutex(&self.state)
            .contexts
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let route = crate::rpc::route(self.instance);
        let mut entries = Vec::new();
        for context in contexts {
            if let Some(session) = mutex(&context.session).as_ref() {
                entries.extend(session.published().into_iter().map(|mut entry| {
                    if entry.route.is_some() {
                        entry.route = Some(route.clone());
                    }
                    entry
                }));
            }
        }
        {
            let state = mutex(&self.state);
            if state.draining {
                return Err(error(ErrorCode::ShuttingDown, "runtime is closing"));
            }
        }
        client.publish_batch(entries)?;
        Ok(Bridge {
            options: options.clone(),
            client: Mutex::new(client),
            server,
        })
    }

    #[cfg(not(all(unix, not(target_os = "ios"))))]
    fn perform_upgrade(&self, _: &Options, _: &Config) -> Result<Bridge> {
        Err(invalid(
            "cross-process communication is unsupported on this platform",
        ))
    }

    pub(super) fn export_client(&self) -> Result<Reply> {
        let state = mutex(&self.state);
        if state.draining || state.closed {
            return Err(error(
                ErrorCode::ShuttingDown,
                "runtime is closing or closed",
            ));
        }
        let bridge = state
            .bridge
            .as_ref()
            .ok_or_else(|| invalid("local runtime has no cross-process configuration"))?;
        if bridge.options.role != "server" {
            return Err(error(
                ErrorCode::PermissionDenied,
                "only a server can export client configuration",
            ));
        }
        let mut options = bridge.options.clone();
        options.role = "client".into();
        Ok(Reply {
            handle: 0,
            data: serde_json::to_value(options).expect("client configuration serialization"),
        })
    }
}

impl Options {
    fn config(&self, base: &Config) -> Config {
        Config {
            realm: self.realm.clone(),
            role: if self.role == "server" {
                "host"
            } else {
                "client"
            }
            .into(),
            backend: self.backend.clone(),
            directory: self.directory.clone(),
            credential: self.credential.clone(),
            resources: base.resources.clone(),
            debug: base.debug.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panic_notifies_joined_upgrades_and_faults_core() {
        // Fault state is process-wide: isolate this injected panic from tests
        // which legitimately exercise the real ABI in the same harness.
        if std::env::var_os("FLEX_UPGRADE_PANIC").is_none() {
            assert!(
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "bootstrap::cross::tests::panic_notifies_joined_upgrades_and_faults_core"
                    ])
                    .env("FLEX_UPGRADE_PANIC", "1")
                    .status()
                    .unwrap()
                    .success()
            );
            return;
        }
        let runtime = Bootstrap::default();
        runtime.execute(1, 0, b"null").unwrap();
        let attempt = Arc::new(Attempt {
            options: Options {
                role: "server".into(),
                realm: String::new(),
                backend: String::new(),
                directory: String::new(),
                credential: Vec::new(),
            },
            result: Mutex::new(None),
            changed: Condvar::new(),
            waiters: AtomicUsize::new(0),
        });
        mutex(&runtime.state).upgrade = Some(attempt.clone());
        let joined = attempt.clone();
        let waiter = std::thread::spawn(move || joined.wait());
        let deadline = Instant::now() + Duration::from_secs(5);
        while attempt.waiters() == 0 {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        let error = runtime
            .complete_upgrade(&attempt, || panic!("injected upgrade failure"))
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Internal);
        assert_eq!(waiter.join().unwrap().unwrap_err(), error);
        assert!(mutex(&runtime.state).upgrade.is_none());
        assert_eq!(crate::abi::run(shared().instance(), 8, 0, b"null").0, 16);
    }
}
