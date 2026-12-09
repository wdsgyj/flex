#![cfg(all(unix, not(target_os = "ios")))]
//! Real socket/process coverage for lazy initialization and transport upgrades.
use flex_runtime::{
    bootstrap::shared,
    data::{self, abi::*},
    registry::*,
    rpc::*,
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    process::{Command, Stdio},
    sync::{Arc, Barrier, mpsc},
    thread,
    time::{Duration, Instant},
};

fn command(
    op: u32,
    handle: u64,
    input: Value,
) -> flex_runtime::registry::Result<flex_runtime::bootstrap::Reply> {
    shared().execute(op, handle, input.to_string().as_bytes())
}

fn rpc(op: u32, a: u64, b: u64, c: u64) -> (u32, u64) {
    let mut out = 0;
    let method = if op == 5 { b"echo".as_slice() } else { &[] };
    let code = unsafe { flex_rpc(op, a, b, c, method.as_ptr(), method.len() as u32, &mut out) };
    (code, out)
}

unsafe extern "C" fn echo(context: u64, request: u64) {
    if request == 0 {
        return;
    }
    let mut event = FlexRpcEvent::default();
    let mut method = [0; 256];
    assert_eq!(
        unsafe {
            flex_rpc_event(
                context,
                request,
                &mut event,
                method.as_mut_ptr(),
                method.len() as u64,
            )
        },
        0
    );
    if event.kind == 1 {
        assert_eq!(rpc(10, request, 0, 0).0, 0);
        assert_eq!(rpc(7, request, 0, event.args).0, 0);
        flex_data_release(event.args);
    }
}

fn context(name: &str) -> u64 {
    let c = command(2, 0, json!(name)).unwrap().handle;
    assert_eq!(
        unsafe { flex_rpc_attach(c, echo as *const () as usize, c, 0) },
        0
    );
    c
}

fn register(c: u64, name: &str) -> Value {
    let (code, registration) = rpc(1, c, 0, 0);
    assert_eq!(code, 0);
    command(10, c, json!({"name":name,"registration":registration}))
        .unwrap()
        .data
}

fn connection(c: u64, name: &str) -> u64 {
    command(11, c, json!(name)).unwrap().handle
}

fn call(c: u64, connection: u64, args: u64) {
    let (code, request) = rpc(4, c, connection, args);
    assert_eq!(code, 0);
    assert_eq!(rpc(5, request, 1000, 0).0, 0);
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let (code, result) = rpc(6, request, 0, 0);
        if code == PENDING {
            assert!(Instant::now() < end);
            thread::yield_now();
            continue;
        }
        assert_eq!(code, 0);
        flex_data_release(result);
        break;
    }
}

fn args() -> u64 {
    let value = data::build_map(data::Limits::default(), |m| m.put_int64("n", 42)).unwrap();
    let mut token = 0;
    assert_eq!(
        unsafe {
            flex_data_import(
                1,
                shared().instance().as_ptr(),
                value.wire_bytes().as_ptr(),
                value.wire_bytes().len() as u64,
                std::ptr::null(),
                6,
                &mut token,
            )
        },
        0
    );
    token
}

fn wait(mut check: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !check() {
        assert!(Instant::now() < end, "condition timed out");
        thread::sleep(Duration::from_millis(1));
    }
}

struct ChildGuard(std::process::Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

struct Directory(std::path::PathBuf);

impl Directory {
    fn new(label: &str) -> Self {
        let mut random = [0; 8];
        getrandom::getrandom(&mut random).unwrap();
        let p =
            std::path::PathBuf::from(format!("/tmp/fu-{label}-{:x}", u64::from_ne_bytes(random)));
        std::fs::create_dir(&p).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
        Self(p.canonicalize().unwrap())
    }

    fn server(&self) -> Value {
        json!({"role":"server","backend":"pathname","directory":self.0})
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn upgrade_child() {
    let Ok(encoded) = std::env::var("FLEX_UPGRADE_CLIENT") else {
        return;
    };
    // Client starts as local with an already active connection and registration.
    let c = context("child.local");
    let endpoint = register(c, "child.before");
    let old = connection(c, "child.before");
    let a = args();
    call(c, old, a);
    let options: Value = serde_json::from_str(&encoded).unwrap();
    command(15, 0, options.clone()).unwrap();
    command(15, 0, options).unwrap();
    assert_eq!(
        command(16, 0, Value::Null).unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    call(c, old, a);
    call(c, connection(c, "parent.before"), a);
    assert_eq!(command(5, c, json!("child.before")).unwrap().data, endpoint);
    println!("UPGRADE_CHILD_READY");
    std::io::stdout().flush().unwrap();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).unwrap();
    command(3, c, Value::Null).unwrap();
    flex_data_release(a);
    command(17, 0, Value::Null).unwrap();
    assert_eq!(
        command(2, 0, json!("no.resurrection")).unwrap_err().code,
        ErrorCode::ShuttingDown
    );
}

fn slow_failure(c: u64, old: u64, a: u64, closing: bool) {
    let dir = Directory::new("slow");
    let listener = UnixListener::bind(dir.0.join("r.sock")).unwrap();
    let (ready, accepted) = mpsc::sync_channel(1);
    let (release, blocked) = mpsc::sync_channel(1);
    let server = thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut header = [0; 2];
        s.read_exact(&mut header).unwrap();
        let mut body = vec![0; u16::from_be_bytes(header) as usize];
        s.read_exact(&mut body).unwrap();
        ready.send(()).unwrap();
        blocked.recv_timeout(Duration::from_secs(5)).unwrap();
        // Deterministic handshake error, shared by every waiter.
        let error = b"\x07denied";
        s.write_all(&(error.len() as u16).to_be_bytes()).unwrap();
        s.write_all(error).unwrap();
    });
    let options = json!({"role":"client","realm":"slow.test","backend":"pathname","directory":dir.0,"credential":vec![3;32]});
    let start = options.clone();
    let leader = thread::spawn(move || command(15, 0, start));
    accepted.recv_timeout(Duration::from_secs(5)).unwrap();
    let mut waiters = Vec::new();
    for _ in 0..12 {
        let o = options.clone();
        waiters.push(thread::spawn(move || command(15, 0, o)));
    }
    wait(|| command(8, 0, Value::Null).unwrap().data["upgrade_waiters"] == 12);
    let mut different = options.clone();
    different["realm"] = json!("other");
    assert_eq!(
        command(15, 0, different).unwrap_err().code,
        ErrorCode::ConfigurationConflict
    );
    assert_eq!(
        command(1, 0, Value::Null).unwrap_err().code,
        ErrorCode::ConfigurationConflict
    );
    // Existing direct calls execute while registry handshake is deliberately held.
    call(c, old, a);
    let mutation = thread::spawn(move || command(4, c, json!("registered.during.upgrade")));
    let close = if closing {
        Some(thread::spawn(|| command(17, 0, Value::Null)))
    } else {
        None
    };
    if closing {
        wait(|| command(8, 0, Value::Null).unwrap().data["draining"] == true);
    }
    release.send(()).unwrap();
    server.join().unwrap();
    let error = leader.join().unwrap().unwrap_err();
    for waiter in waiters {
        assert_eq!(waiter.join().unwrap().unwrap_err(), error);
    }
    assert_eq!(
        error.code,
        if closing {
            ErrorCode::ShuttingDown
        } else {
            ErrorCode::AuthenticationFailed
        }
    );
    if let Some(close) = close {
        close.join().unwrap().unwrap();
        assert!(mutation.join().unwrap().is_err());
    } else {
        let endpoint = mutation.join().unwrap().unwrap().data;
        command(6, c, endpoint).unwrap();
        assert_eq!(command(8, 0, Value::Null).unwrap().data["upgrading"], false);
        call(c, old, a);
        // Failed transaction can retry instead of caching the failure forever.
        assert_eq!(
            command(15, 0, options).unwrap_err().code,
            ErrorCode::RegistryUnavailable
        );
    }
}

// Pause after all entries have been staged, before acknowledging COMMIT. A
// shutdown at this point must wait, roll back the newly prepared bridge, and
// give every joined caller the same cancellation result.
fn shutdown_during_commit(c: u64, old: u64, a: u64) {
    let dir = Directory::new("commit");
    let listener = UnixListener::bind(dir.0.join("r.sock")).unwrap();
    let (ready, accepted) = mpsc::sync_channel(1);
    let (release, blocked) = mpsc::sync_channel(1);
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let read = |s: &mut std::os::unix::net::UnixStream| {
            let mut size = [0; 2];
            s.read_exact(&mut size).unwrap();
            let mut body = vec![0; u16::from_be_bytes(size) as usize];
            s.read_exact(&mut body).unwrap();
            body
        };
        assert_eq!(read(&mut stream)[0], 1);
        stream.write_all(&[0, 17, 0]).unwrap();
        stream.write_all(&[71; 16]).unwrap();
        loop {
            let request = read(&mut stream);
            if request[0] == 9 {
                ready.send(()).unwrap();
                blocked.recv_timeout(Duration::from_secs(5)).unwrap();
                stream.write_all(&[0, 1, 0]).unwrap();
                break;
            }
            assert_eq!(request[0], 8);
            stream.write_all(&[0, 1, 0]).unwrap();
        }
    });
    let options = json!({"role":"client","realm":"commit.test","backend":"pathname","directory":dir.0,"credential":vec![3;32]});
    let o = options.clone();
    let leader = thread::spawn(move || command(15, 0, o));
    accepted.recv_timeout(Duration::from_secs(5)).unwrap();
    let waiters = (0..4)
        .map(|_| {
            let o = options.clone();
            thread::spawn(move || command(15, 0, o))
        })
        .collect::<Vec<_>>();
    wait(|| command(8, 0, Value::Null).unwrap().data["upgrade_waiters"] == 4);
    call(c, old, a);
    let close = thread::spawn(|| command(17, 0, Value::Null));
    wait(|| command(8, 0, Value::Null).unwrap().data["draining"] == true);
    release.send(()).unwrap();
    let error = leader.join().unwrap().unwrap_err();
    assert_eq!(error.code, ErrorCode::ShuttingDown);
    for waiter in waiters {
        assert_eq!(waiter.join().unwrap().unwrap_err(), error);
    }
    close.join().unwrap().unwrap();
    server.join().unwrap();
    assert_eq!(
        command(2, 0, json!("closed.commit")).unwrap_err().code,
        ErrorCode::ShuttingDown
    );
}

// Every rejected transaction must leave the pre-existing local catalog usable
// and publish none of its entries into the external server.
fn rejected_publication(c: u64, old: u64, a: u64) {
    let dir = Directory::new("reject");
    let credential = Credential::from_bootstrap_bytes([87; 32]);
    let mut config = RegistryConfig::in_process("upgrade.reject", credential.clone());
    config.backend = Backend::Unix(SocketAddress::pathname(&dir.0));
    let manager = RegistryRuntime::default();
    manager.initialize(config.clone()).unwrap();
    let mut observer = RegistryClient::connect(
        &SocketAddress::pathname(&dir.0),
        &config.realm,
        &credential,
        Duration::from_secs(2),
    )
    .unwrap();
    let conflict = observer.register("parent.before").unwrap();
    let first = register(c, "atomic.first");
    let options = json!({"role":"client","realm":config.realm,"backend":"pathname","directory":dir.0,"credential":vec![87;32]});
    let mut wrong = options.clone();
    wrong["credential"] = json!(vec![0; 32]);
    assert_eq!(
        command(15, 0, wrong).unwrap_err().code,
        ErrorCode::AuthenticationFailed
    );
    assert_eq!(
        command(15, 0, options.clone()).unwrap_err().code,
        ErrorCode::DuplicateService
    );
    assert_eq!(
        observer.lookup("atomic.first").unwrap_err().code,
        ErrorCode::ServiceNotFound
    );
    assert_eq!(command(8, 0, Value::Null).unwrap().data["role"], "local");
    assert!(command(16, 0, Value::Null).is_err());
    call(c, old, a);
    observer.unregister(&conflict).unwrap();
    // A quota failure also validates the entire batch before insertion.
    manager.shutdown().unwrap();
    drop(observer);
    config.max_endpoints = 1;
    let registry = manager
        .initialize(config.clone())
        .unwrap_or_else(|e| panic!("restart: {e:?}"));
    assert_eq!(
        command(15, 0, options.clone()).unwrap_err().code,
        ErrorCode::ResourceExhausted
    );
    wait(|| registry.snapshot().endpoints.is_empty());
    command(6, c, first).unwrap();
    manager.shutdown().unwrap();
    assert_eq!(
        command(15, 0, options).unwrap_err().code,
        ErrorCode::RegistryUnavailable
    );
    // Failure to create a server listener cannot leave an active server behind.
    std::fs::write(dir.0.join("r.sock"), b"protected").unwrap();
    assert!(command(15, 0, dir.server()).is_err());
    assert_eq!(std::fs::read(dir.0.join("r.sock")).unwrap(), b"protected");
    call(c, old, a);
    drop(registry);
}

#[test]
fn lazy_upgrade_lifecycle_and_process_contract() {
    if std::env::var_os("FLEX_UPGRADE_CLIENT").is_some() {
        return;
    }
    let identity = shared().instance();
    assert!(command(16, 0, Value::Null).is_err());
    for invalid in [
        json!({"role":"client"}),
        json!({"role":"local"}),
        json!({"role":"server","backend":"local"}),
        json!({"role":"server","credential":[1,2]}),
        json!({"role":"server","unexpected":1}),
    ] {
        assert_eq!(
            command(15, 0, invalid).unwrap_err().code,
            ErrorCode::InvalidConfig
        );
    }
    // Invalid upgrade input must not start cross-process resources.
    let barrier = Arc::new(Barrier::new(16));
    let mut threads = Vec::new();
    for i in 0..16 {
        let barrier = barrier.clone();
        threads.push(thread::spawn(move || {
            barrier.wait();
            context(&format!("lazy.{i}"))
        }));
    }
    let contexts = threads
        .into_iter()
        .map(|t| t.join().unwrap())
        .collect::<Vec<_>>();
    let c = contexts[0];
    let endpoint = register(c, "parent.before");
    let old = connection(c, "parent.before");
    let a = args();
    assert_eq!(
        command(1, 0, Value::Null).unwrap_err().code,
        ErrorCode::ConfigurationConflict
    );
    call(c, old, a);
    rejected_publication(c, old, a);
    slow_failure(c, old, a, false);
    let dir = Directory::new("server");
    let options = dir.server();
    let mut upgrades = Vec::new();
    let barrier = Arc::new(Barrier::new(16));
    for _ in 0..16 {
        let o = options.clone();
        let b = barrier.clone();
        upgrades.push(thread::spawn(move || {
            b.wait();
            command(15, 0, o)
        }));
    }
    let results = upgrades
        .into_iter()
        .map(|t| t.join().unwrap().unwrap())
        .collect::<Vec<_>>();
    assert!(results.iter().all(|r| r.handle == results[0].handle));
    assert_eq!(shared().instance(), identity);
    assert_eq!(
        command(5, c, json!("parent.before")).unwrap().data,
        endpoint
    );
    call(c, old, a);
    // Canonical path aliases and explicit defaults compare as effective settings.
    let exported = command(16, 0, Value::Null).unwrap().data;
    let mut explicit = exported.clone();
    explicit["role"] = json!("server");
    explicit["directory"] = json!(dir.0.join("."));
    command(15, 0, explicit.clone()).unwrap();
    explicit["credential"] = json!(vec![1; 32]);
    assert_eq!(
        command(15, 0, explicit).unwrap_err().code,
        ErrorCode::ConfigurationConflict
    );
    assert_eq!(
        command(15, 0, exported.clone()).unwrap_err().code,
        ErrorCode::ConfigurationConflict
    );
    assert_eq!(exported["role"], "client");
    assert!(!exported.as_object().unwrap().contains_key("resources"));
    let mut conflict = options.clone();
    conflict["realm"] = json!("different");
    assert_eq!(
        command(15, 0, conflict).unwrap_err().code,
        ErrorCode::ConfigurationConflict
    );
    let mut child = ChildGuard(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "upgrade_child", "--nocapture"])
            .env("FLEX_UPGRADE_CLIENT", exported.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = child.0.stdout.take().unwrap();
    let (ready, receive) = mpsc::sync_channel(1);
    let output = thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            // Serial libtest prefixes the marker with "test upgrade_child ... ".
            // Keep draining output so even verbose test runners cannot block it.
            if line.unwrap().ends_with("UPGRADE_CHILD_READY") {
                let _ = ready.send(());
            }
        }
    });
    receive
        .recv_timeout(Duration::from_secs(10))
        .expect("child readiness timeout");
    call(c, connection(c, "child.before"), a);
    // New registrations after upgrading use the same path and same ownership.
    let after = register(c, "parent.after");
    command(6, c, after).unwrap();
    child
        .0
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"stop\n")
        .unwrap();
    assert!(child.0.wait().unwrap().success());
    output.join().unwrap();
    wait(|| command(5, c, json!("child.before")).is_err());
    call(c, old, a);
    command(17, 0, Value::Null).unwrap();
    assert!(command(2, 0, json!("closed")).is_err());
    assert!(command(15, 0, options).is_err());
    command(1, 0, Value::Null).unwrap();
    let c = context("next");
    register(c, "next.echo");
    let old = connection(c, "next.echo");
    slow_failure(c, old, a, true);
    assert!(command(2, 0, json!("closed")).is_err());
    command(1, 0, Value::Null).unwrap();
    let c = context("commit");
    register(c, "commit.echo");
    shutdown_during_commit(c, connection(c, "commit.echo"), a);
    // Repeated immediate reuse of the same RPC pathname must not depend on the
    // old accept-loop poll period or leave an old cleanup able to remove it.
    for _ in 0..8 {
        command(1, 0, json!({"debug":{"enabled":true}})).unwrap();
        let c = context("debug");
        let e = command(4, c, json!("debug.owned")).unwrap().data;
        command(15, 0, dir.server()).unwrap();
        let epoch = e["epoch"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| format!("{:02x}", b.as_u64().unwrap()))
            .collect::<String>();
        let id = format!("cross_endpoint:{epoch}:{}", e["sequence"]);
        let row = command(13, 0, json!({"action":"inspect","id":id}))
            .unwrap()
            .data["sources"][0]["data"]
            .clone();
        assert_eq!(row["resource"]["kind"], "endpoint");
        let owner = row["resource"]["links"][0]["target"].as_str().unwrap();
        assert!(owner.starts_with("cross_session:"));
        let row = command(13, 0, json!({"action":"inspect","id":owner}))
            .unwrap()
            .data["sources"][0]["data"]
            .clone();
        assert_eq!(row["resource"]["links"][0]["target"], "registry:cross");
        command(17, 0, Value::Null).unwrap();
    }
    flex_data_release(a);
}
