#![cfg(all(unix, not(target_os = "ios")))]

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt, symlink};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use flex_runtime::registry::*;

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        let mut random = [0; 8];
        getrandom::getrandom(&mut random).unwrap();
        let suffix: String = random.iter().map(|b| format!("{b:02x}")).collect();
        // macOS's default temp dir is often too long for sockaddr_un.
        let path = PathBuf::from("/tmp").join(format!("flex-{suffix}"));
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn address(&self) -> SocketAddress {
        SocketAddress::pathname(&self.0)
    }

    fn socket(&self) -> PathBuf {
        self.0.join("r.sock")
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn config(directory: &Directory) -> RegistryConfig {
    let mut config = RegistryConfig::in_process("test.app", Credential::generate().unwrap());
    config.backend = Backend::Unix(directory.address());
    config.handshake_timeout = Duration::from_millis(300);
    config.shutdown_timeout = Duration::from_secs(2);
    config
}

fn client(directory: &Directory, config: &RegistryConfig) -> RegistryClient {
    RegistryClient::connect(
        &directory.address(),
        &config.realm,
        &config.credential,
        Duration::from_secs(2),
    )
    .unwrap()
}

fn eventually(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !predicate() {
        assert!(Instant::now() < deadline, "condition did not become true");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn socket_register_lookup_and_session_eof_withdrawal() {
    let directory = Directory::new();
    let config = config(&directory);
    let runtime = RegistryRuntime::default();
    let registry = runtime.initialize(config.clone()).unwrap();
    let mut provider = client(&directory, &config);
    let mut caller = client(&directory, &config);
    let endpoint = provider.register("app.storage").unwrap();
    assert_eq!(caller.lookup("app.storage").unwrap(), endpoint);
    assert_eq!(
        caller.register("app.storage").unwrap_err().code,
        ErrorCode::DuplicateService
    );
    assert_eq!(
        caller.unregister(&endpoint).unwrap_err().code,
        ErrorCode::EndpointGone
    );
    drop(provider);
    eventually(|| registry.snapshot().endpoints.is_empty());
    assert_eq!(
        caller.lookup("app.storage").unwrap_err().code,
        ErrorCode::ServiceNotFound
    );
    let new = caller.register("app.storage").unwrap();
    assert_ne!(endpoint.id, new.id);
    caller.unregister(&new).unwrap();
    caller.ping().unwrap();
    runtime.shutdown().unwrap();
    assert!(caller.ping().is_err());
    assert!(!directory.socket().exists());
    assert!(directory.0.join("r.lock").exists());
    assert_eq!(registry.snapshot().sessions, 0);
}

#[test]
fn independently_initialized_hosts_cannot_steal_live_socket() {
    let directory = Directory::new();
    let config = config(&directory);
    let first = RegistryRuntime::default();
    let second = RegistryRuntime::default();
    first.initialize(config.clone()).unwrap();
    let ino = fs::metadata(directory.socket()).unwrap().ino();
    assert_eq!(
        second.initialize(config.clone()).err().unwrap().code,
        ErrorCode::AddressInUse
    );
    assert_eq!(fs::metadata(directory.socket()).unwrap().ino(), ino);
    client(&directory, &config).ping().unwrap();
    first.shutdown().unwrap();
    second.initialize(config.clone()).unwrap();
    client(&directory, &config).ping().unwrap();
    second.shutdown().unwrap();
}

#[test]
fn stale_path_is_recovered_but_live_unmanaged_listener_is_not_removed() {
    let directory = Directory::new();
    let config = config(&directory);
    let listener = UnixListener::bind(directory.socket()).unwrap();
    let runtime = RegistryRuntime::default();
    assert_eq!(
        runtime.initialize(config.clone()).err().unwrap().code,
        ErrorCode::AddressInUse
    );
    assert!(directory.socket().exists());
    drop(listener); // pathname remains, but there is no listener.
    // A concurrent subprocess spawn can briefly inherit this unmanaged fd
    // before exec. While the kernel still reports it live we must refuse
    // recovery, rather than deleting a potentially active listener.
    eventually(|| match runtime.initialize(config.clone()) {
        Ok(_) => true,
        Err(error) if error.code == ErrorCode::AddressInUse => false,
        Err(error) => panic!("unexpected recovery failure: {error}"),
    });
    client(&directory, &config).ping().unwrap();
    runtime.shutdown().unwrap();
}

#[test]
fn non_socket_and_symlink_are_never_unlinked() {
    let directory = Directory::new();
    let config = config(&directory);
    fs::write(directory.socket(), b"keep me").unwrap();
    let runtime = RegistryRuntime::default();
    assert_eq!(
        runtime.initialize(config.clone()).err().unwrap().code,
        ErrorCode::AddressInUse
    );
    assert_eq!(fs::read(directory.socket()).unwrap(), b"keep me");
    fs::remove_file(directory.socket()).unwrap();
    let original = directory.0.join("original");
    fs::write(&original, b"keep").unwrap();
    symlink(&original, directory.socket()).unwrap();
    assert_eq!(
        runtime.initialize(config).err().unwrap().code,
        ErrorCode::AddressInUse
    );
    assert!(
        fs::symlink_metadata(directory.socket())
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read(original).unwrap(), b"keep");
}

#[test]
fn replaced_path_is_not_removed_by_old_instance_shutdown() {
    let directory = Directory::new();
    let config = config(&directory);
    let runtime = RegistryRuntime::default();
    runtime.initialize(config).unwrap();
    fs::remove_file(directory.socket()).unwrap();
    let replacement = UnixListener::bind(directory.socket()).unwrap();
    let replacement_ino = fs::metadata(directory.socket()).unwrap().ino();
    runtime.shutdown().unwrap();
    assert_eq!(
        fs::metadata(directory.socket()).unwrap().ino(),
        replacement_ino
    );
    drop(replacement);
}

#[test]
fn bad_authentication_does_not_publish_a_session_or_stop_server() {
    let directory = Directory::new();
    let config = config(&directory);
    let runtime = RegistryRuntime::default();
    let registry = runtime.initialize(config.clone()).unwrap();
    let wrong = Credential::generate().unwrap();
    let error = RegistryClient::connect(
        &directory.address(),
        &config.realm,
        &wrong,
        Duration::from_secs(1),
    )
    .err()
    .unwrap();
    assert_eq!(error.code, ErrorCode::AuthenticationFailed, "{error}");
    let error = RegistryClient::connect(
        &directory.address(),
        "other.app",
        &config.credential,
        Duration::from_secs(1),
    )
    .err()
    .unwrap();
    assert_eq!(error.code, ErrorCode::AuthenticationFailed, "{error}");
    eventually(|| registry.snapshot().sessions == 0);
    client(&directory, &config).ping().unwrap();
}

#[test]
fn shutdown_aborts_idle_and_incomplete_handshakes_without_waiting_for_deadline() {
    let directory = Directory::new();
    let mut config = config(&directory);
    config.handshake_timeout = Duration::from_secs(30);
    let runtime = RegistryRuntime::default();
    let registry = runtime.initialize(config.clone()).unwrap();
    let mut idle = UnixStream::connect(directory.socket()).unwrap();
    idle.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let mut incomplete = UnixStream::connect(directory.socket()).unwrap();
    incomplete.write_all(&[0]).unwrap();
    let mut authenticated = client(&directory, &config);
    authenticated.register("one").unwrap();
    eventually(|| registry.snapshot().sessions == 3);
    let started = Instant::now();
    runtime.shutdown().unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(registry.snapshot().sessions, 0);
    let mut byte = [0];
    match idle.read(&mut byte) {
        Ok(0) | Err(_) => {}
        _ => panic!("idle stream not closed"),
    }
    assert!(authenticated.ping().is_err());
}

#[test]
fn stalled_handshake_is_evicted_and_does_not_exhaust_server() {
    let directory = Directory::new();
    let mut config = config(&directory);
    config.handshake_timeout = Duration::from_millis(80);
    config.max_sessions = 1;
    let runtime = RegistryRuntime::default();
    let registry = runtime.initialize(config.clone()).unwrap();
    let _idle = UnixStream::connect(directory.socket()).unwrap();
    eventually(|| registry.snapshot().sessions == 1);
    eventually(|| registry.snapshot().sessions == 0);
    client(&directory, &config).ping().unwrap();
}

#[test]
fn invalid_frames_release_session_and_owned_services() {
    let directory = Directory::new();
    let config = config(&directory);
    let runtime = RegistryRuntime::default();
    let registry = runtime.initialize(config.clone()).unwrap();
    let mut raw = UnixStream::connect(directory.socket()).unwrap();
    raw.write_all(&u16::MAX.to_be_bytes()).unwrap();
    raw.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let mut byte = [0];
    assert!(matches!(raw.read(&mut byte), Ok(0) | Err(_)));
    eventually(|| registry.snapshot().sessions == 0);
    client(&directory, &config).ping().unwrap();
}

#[test]
fn path_length_and_private_directory_are_validated_before_binding() {
    let directory = Directory::new();
    let mut config = config(&directory);
    let long = directory.0.join("x".repeat(110));
    fs::create_dir(&long).unwrap();
    config.backend = Backend::Unix(SocketAddress::pathname(long));
    let runtime = RegistryRuntime::default();
    assert_eq!(
        runtime.initialize(config.clone()).err().unwrap().code,
        ErrorCode::AddressTooLong
    );
    config.backend = Backend::Unix(directory.address());
    fs::set_permissions(&directory.0, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        runtime.initialize(config.clone()).err().unwrap().code,
        ErrorCode::PermissionDenied
    );
    fs::set_permissions(&directory.0, fs::Permissions::from_mode(0o700)).unwrap();
    runtime.initialize(config).unwrap();
}

#[test]
fn repeated_start_stop_preserves_lock_inode_and_has_no_old_cleanup() {
    let directory = Directory::new();
    let config = config(&directory);
    let runtime = RegistryRuntime::default();
    let mut inode = None;
    let mut epochs = Vec::new();
    for _ in 0..12 {
        let registry = runtime.initialize(config.clone()).unwrap();
        let current_inode = fs::metadata(directory.0.join("r.lock")).unwrap().ino();
        if let Some(previous) = inode {
            assert_eq!(previous, current_inode);
        }
        inode = Some(current_inode);
        epochs.push(registry.snapshot().epoch);
        client(&directory, &config).ping().unwrap();
        runtime.shutdown().unwrap();
        assert!(!directory.socket().exists());
    }
    epochs.sort();
    epochs.dedup();
    assert_eq!(epochs.len(), 12);
}

struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn killed_host_leaves_recoverable_socket_and_releases_os_lock() {
    let directory = Directory::new();
    let ready = directory.0.join("ready");
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "crash_child", "--nocapture"])
        .env("FLEX_TEST_CHILD_DIR", &directory.0)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut child = KillOnDrop(child);
    eventually(|| {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "child host exited early"
        );
        ready.exists()
    });
    assert!(
        fs::metadata(directory.socket())
            .unwrap()
            .file_type()
            .is_socket()
    );
    let runtime = RegistryRuntime::default();
    let config = config(&directory);
    assert_eq!(
        runtime.initialize(config.clone()).err().unwrap().code,
        ErrorCode::AddressInUse
    );
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    assert!(directory.socket().exists());
    runtime.initialize(config.clone()).unwrap();
    client(&directory, &config).ping().unwrap();
    runtime.shutdown().unwrap();
}

#[test]
fn crash_child() {
    let Some(directory) = std::env::var_os("FLEX_TEST_CHILD_DIR") else {
        return;
    };
    let mut config = RegistryConfig::in_process("test.app", Credential::generate().unwrap());
    config.backend = Backend::Unix(SocketAddress::pathname(PathBuf::from(&directory)));
    let runtime = RegistryRuntime::default();
    runtime.initialize(config).unwrap();
    fs::write(PathBuf::from(directory).join("ready"), b"ready").unwrap();
    loop {
        thread::park_timeout(Duration::from_secs(60));
    }
}

#[test]
fn killed_client_withdraws_only_its_services_and_server_remains_usable() {
    let directory = Directory::new();
    let mut config = config(&directory);
    // Fixed test-only credential, not a production credential delivery scheme.
    config.credential = Credential::from_bootstrap_bytes([0xa5; 32]);
    let runtime = RegistryRuntime::default();
    let registry = runtime.initialize(config.clone()).unwrap();
    let mut observer = client(&directory, &config);
    let retained = observer.register("observer.endpoint").unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "crash_client", "--nocapture"])
        .env("FLEX_TEST_CLIENT_DIR", &directory.0)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut child = KillOnDrop(child);
    eventually(|| {
        assert!(child.0.try_wait().unwrap().is_none(), "client exited early");
        directory.0.join("client-ready").exists()
    });
    let old = observer.lookup("child.endpoint").unwrap();
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    eventually(|| registry.snapshot().endpoints.len() == 1);
    assert_eq!(observer.lookup("observer.endpoint").unwrap(), retained);
    assert_eq!(
        observer.lookup("child.endpoint").unwrap_err().code,
        ErrorCode::ServiceNotFound
    );
    let new = observer.register("child.endpoint").unwrap();
    assert_ne!(new.id, old.id);
    observer.ping().unwrap();
}

#[test]
fn crash_client() {
    let Some(directory) = std::env::var_os("FLEX_TEST_CLIENT_DIR") else {
        return;
    };
    let directory = PathBuf::from(directory);
    let mut client = RegistryClient::connect(
        &SocketAddress::pathname(&directory),
        "test.app",
        &Credential::from_bootstrap_bytes([0xa5; 32]),
        Duration::from_secs(2),
    )
    .unwrap();
    client.register("child.endpoint").unwrap();
    fs::write(directory.join("client-ready"), b"ready").unwrap();
    loop {
        thread::park_timeout(Duration::from_secs(60));
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn abstract_socket_is_atomic_and_needs_no_filesystem_cleanup() {
    let mut random = [0; 16];
    getrandom::getrandom(&mut random).unwrap();
    let mut name = b"flex.registry.test.".to_vec();
    name.extend(
        random
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
            .as_bytes(),
    );
    let address = SocketAddress::Abstract { name };
    let mut config = RegistryConfig::in_process("test.app", Credential::generate().unwrap());
    config.backend = Backend::Unix(address.clone());
    let first = RegistryRuntime::default();
    let second = RegistryRuntime::default();
    first.initialize(config.clone()).unwrap();
    assert_eq!(
        second.initialize(config.clone()).err().unwrap().code,
        ErrorCode::AddressInUse
    );
    RegistryClient::connect(
        &address,
        &config.realm,
        &config.credential,
        Duration::from_secs(1),
    )
    .unwrap()
    .ping()
    .unwrap();
    first.shutdown().unwrap();
    second.initialize(config).unwrap();
}

#[test]
fn rpc_routes_are_owner_bound_private_and_withdrawn_on_eof() {
    let directory = Directory::new();
    let config = config(&directory);
    let runtime = RegistryRuntime::default();
    let registry = runtime.initialize(config.clone()).unwrap();
    let mut owner = client(&directory, &config);
    let mut observer = client(&directory, &config);
    let endpoint = owner.register("rpc.private").unwrap();
    assert!(observer.lookup_rpc("rpc.private").is_err());
    let route = RpcRoute {
        instance: [23; 16],
        address: directory.0.join("pabcde").to_str().unwrap().into(),
        secret: [84; 32],
    };
    assert_eq!(
        observer
            .set_rpc_route(&endpoint, route.clone())
            .unwrap_err()
            .code,
        ErrorCode::EndpointGone
    );
    owner.set_rpc_route(&endpoint, route.clone()).unwrap();
    assert_eq!(
        owner
            .set_rpc_route(&endpoint, route.clone())
            .unwrap_err()
            .code,
        ErrorCode::ConfigurationConflict
    );
    let (found, actual) = observer.lookup_rpc("rpc.private").unwrap();
    assert_eq!(found, endpoint);
    assert!(actual == route);
    let debug = format!("{:?}", registry.snapshot());
    assert!(!debug.contains("pabcde"));
    assert!(!debug.contains("secret"));
    drop(owner);
    eventually(|| observer.lookup_rpc("rpc.private").is_err());
    runtime.shutdown().unwrap();
}

#[test]
fn discovery_hello_and_exact_protocol() {
    let directory = Directory::new();
    let mut config = config(&directory);
    config.credential = Credential::from_bootstrap_bytes([42; 32]);
    let runtime = RegistryRuntime::default();
    let registry = runtime.initialize(config).unwrap();
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/protocol/discovery.json")).unwrap();
    for case in cases.as_array().unwrap() {
        let hex = case["hex"].as_str().unwrap();
        let bytes: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        let mut stream = UnixStream::connect(directory.socket()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream.write_all(&bytes).unwrap();
        let mut length = [0; 2];
        stream.read_exact(&mut length).unwrap();
        let mut reply = vec![0; u16::from_be_bytes(length) as usize];
        stream.read_exact(&mut reply).unwrap();
        assert_eq!(reply[0] as u64, case["expected"].as_u64().unwrap());
        if reply[0] == 0 {
            assert_eq!(reply.len(), 17);
        }
    }
    eventually(|| registry.snapshot().sessions == 0);
    runtime.shutdown().unwrap();
}

#[test]
fn publication_batches_are_atomic_bounded_and_owned_by_connection() {
    let directory = Directory::new();
    let mut config = config(&directory);
    config.max_endpoints = 3;
    config.max_endpoints_per_session = 2;
    let manager = RegistryRuntime::default();
    let registry = manager.initialize(config.clone()).unwrap();
    let mut publisher = client(&directory, &config);
    let mut observer = client(&directory, &config);
    let entry = |name: &str, sequence| PublishedEndpoint {
        endpoint: Endpoint {
            name: name.into(),
            id: EndpointId {
                epoch: [71; 16],
                sequence,
            },
        },
        route: None,
    };
    let occupied = observer.register("occupied").unwrap();
    for batch in [
        vec![entry("a", 1), entry("occupied", 2)],
        vec![entry("a", 1), entry("a", 2)],
        vec![entry("a", 1), entry("bad.zero", 0)],
        vec![entry("a", 1), entry("b", 2), entry("c", 3)],
    ] {
        assert!(publisher.publish_batch(batch).is_err());
        assert_eq!(registry.snapshot().endpoints, vec![occupied.clone()]);
    }
    let first = entry("a", 1);
    let second = entry("b", 2);
    publisher
        .publish_batch(vec![first.clone(), second.clone()])
        .unwrap();
    assert_eq!(observer.lookup("a").unwrap(), first.endpoint);
    assert_eq!(
        observer.unregister(&first.endpoint).unwrap_err().code,
        ErrorCode::EndpointGone
    );
    assert_eq!(
        publisher
            .publish_batch(vec![entry("extra", 3)])
            .unwrap_err()
            .code,
        ErrorCode::ResourceExhausted
    );
    // A failed transaction does not erase already committed publications.
    assert_eq!(observer.lookup("b").unwrap(), second.endpoint);
    drop(publisher);
    eventually(|| registry.snapshot().endpoints == vec![occupied.clone()]);
    manager.shutdown().unwrap();
}
