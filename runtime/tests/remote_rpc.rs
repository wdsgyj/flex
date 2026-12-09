#![cfg(all(unix, not(target_os = "ios")))]
//! Independent processes exercise the actual discovery and RPC data planes.
use flex_runtime::{
    bootstrap::shared,
    data::{self, abi::*},
    rpc::*,
};
use serde_json::json;
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
static REVERSE: AtomicU64 = AtomicU64::new(0);
static RETAINED: AtomicU64 = AtomicU64::new(0);
static CONTEXT: AtomicU64 = AtomicU64::new(0);
static ENDPOINT: Mutex<Option<serde_json::Value>> = Mutex::new(None);

fn op(op: u32, a: u64, b: u64, c: u64, text: &str) -> (u32, u64) {
    let mut out = 0;
    let code = unsafe { flex_rpc(op, a, b, c, text.as_ptr(), text.len() as u32, &mut out) };
    (code, out)
}

fn ok(opcode: u32, a: u64, b: u64, c: u64, text: &str) -> u64 {
    let (code, out) = op(opcode, a, b, c, text);
    assert_eq!(code, 0);
    out
}

fn begin(ctx: u64, conn: u64, args: u64, method: &str, timeout: u64) -> u64 {
    let req = ok(4, ctx, conn, args, "");
    ok(5, req, timeout, 0, method);
    req
}

fn wait(req: u64) -> (u32, u64) {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let r = op(6, req, 0, 0, "");
        if r.0 != PENDING {
            return r;
        }
        assert!(Instant::now() < end, "RPC did not terminate");
        std::thread::sleep(Duration::from_millis(1));
    }
}

unsafe extern "C" fn notify(ctx: u64, req: u64) {
    if req == 0 {
        return;
    }
    let mut e = FlexRpcEvent::default();
    let mut method_bytes = vec![0; flex_runtime::resources::current().call.method_bytes];
    assert_eq!(
        unsafe {
            flex_rpc_event(
                ctx,
                req,
                &mut e,
                method_bytes.as_mut_ptr(),
                method_bytes.len() as u64,
            )
        },
        0
    );
    if e.kind != 1 {
        return;
    }
    ok(10, e.request, 0, 0, "");
    let method = std::str::from_utf8(&method_bytes[..e.length as usize]).unwrap();
    match method {
        "retain" => {
            ok(7, req, 0, e.args, "");
            RETAINED.store(e.args, Ordering::Release);
        }
        "echo" => {
            ok(7, req, 0, e.args, "");
            ok(7, req, 35, 0, "");
            flex_data_release(e.args);
        }
        "async" | "wait" => {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                ok(7, req, 0, e.args, "");
                flex_data_release(e.args);
            });
        }
        "roundtrip" => {
            let r = wait(begin(
                ctx,
                REVERSE.load(Ordering::Relaxed),
                e.args,
                "echo",
                2000,
            ));
            assert_eq!(r.0, 0);
            ok(7, req, 0, r.1, "");
            flex_data_release(r.1);
            flex_data_release(e.args);
        }
        "withdraw" => {
            let ep = ENDPOINT.lock().unwrap().take().unwrap();
            shared().execute(6, ctx, ep.to_string().as_bytes()).unwrap();
            ok(7, req, 0, e.args, "");
            flex_data_release(e.args);
        }
        "die" => unsafe {
            libc::_exit(0);
        },
        _ => {
            ok(7, req, 35, 0, "");
            flex_data_release(e.args);
        }
    }
}

fn context(name: &str) -> u64 {
    let ctx = shared()
        .execute(2, 0, json!(name).to_string().as_bytes())
        .unwrap()
        .handle;
    assert_eq!(
        unsafe { flex_rpc_attach(ctx, notify as *const () as usize, ctx, 0) },
        0
    );
    CONTEXT.store(ctx, Ordering::Relaxed);
    ctx
}

fn register(ctx: u64, name: &str) -> serde_json::Value {
    let reg = ok(1, ctx, 0, 0, "");
    shared()
        .execute(
            10,
            ctx,
            json!({"name":name,"registration":reg})
                .to_string()
                .as_bytes(),
        )
        .unwrap()
        .data
}

fn lookup(ctx: u64, name: &str) -> u64 {
    shared()
        .execute(11, ctx, json!(name).to_string().as_bytes())
        .unwrap()
        .handle
}

fn args() -> u64 {
    let m = data::build_map(data::Limits::default(), |m| {
        m.put_int64("n", 42)?;
        m.put_bytes("large", &vec![0x5a; 128 << 10])?;
        m.put_map("child", |m| m.put_string("s", "retained"))
    })
    .unwrap();
    let mut token = 0;
    assert_eq!(
        unsafe {
            flex_data_import(
                1,
                shared().instance().as_ptr(),
                m.wire_bytes().as_ptr(),
                m.wire_bytes().len() as u64,
                std::ptr::null(),
                6,
                &mut token,
            )
        },
        0
    );
    token
}

#[test]
fn remote_child() {
    let Ok(config) = std::env::var("FLEX_REMOTE_CONFIG") else {
        return;
    };
    shared().execute(1, 0, config.as_bytes()).unwrap();
    let ctx = context("remote.child");
    *ENDPOINT.lock().unwrap() = Some(register(ctx, "remote.echo"));
    register(ctx, "remote.keep");
    println!("REMOTE_READY");
    std::io::stdout().flush().unwrap();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).unwrap();
    REVERSE.store(lookup(ctx, "parent.echo"), Ordering::Relaxed);
    println!("REMOTE_CONNECTED");
    std::io::stdout().flush().unwrap();
    line.clear();
    std::io::stdin().read_line(&mut line).unwrap();
    shared().execute(9, 0, b"").unwrap();
    if std::env::var_os("FLEX_GRACEFUL").is_some() {
        check_large(RETAINED.load(Ordering::Acquire));
        flex_data_release(RETAINED.swap(0, Ordering::AcqRel));
        println!("REMOTE_RETAINED_PASS");
        std::io::stdout().flush().unwrap();
        line.clear();
        std::io::stdin().read_line(&mut line).unwrap();
    }
}

#[test]
fn process_rpc_contract() {
    if std::env::var_os("FLEX_REMOTE_CONFIG").is_some() {
        return;
    }
    let mut random = [0; 8];
    getrandom::getrandom(&mut random).unwrap();
    let dir = std::path::PathBuf::from(format!("/tmp/frpc-{:x}", u64::from_ne_bytes(random)));
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let dir = dir.canonicalize().unwrap();
    let mut config = json!({"realm":"remote.rpc.tests","role":"host","backend":"pathname","directory":dir,"credential":vec![71;32],"debug":{"enabled":true,"remote":true}});
    let host = shared()
        .execute(1, 0, config.to_string().as_bytes())
        .unwrap()
        .handle;
    let ctx = context("parent");
    register(ctx, "parent.echo");
    config["role"] = json!("client");
    let denied = std::env::var_os("FLEX_DEBUG_DENIED").is_some();
    if denied {
        config["debug"] = json!({});
    }
    let inline = std::env::var_os("FLEX_INLINE_ONLY").is_some();
    if inline {
        config["resources"] = json!({"storage":{"shared":false}});
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "remote_child", "--nocapture"])
        .env("FLEX_REMOTE_CONFIG", config.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    loop {
        line.clear();
        assert!(
            output.read_line(&mut line).unwrap() > 0,
            "helper exited before ready"
        );
        if line.contains("REMOTE_READY") {
            break;
        }
    }
    child.stdin.as_mut().unwrap().write_all(b"go\n").unwrap();
    let conn = lookup(ctx, "remote.echo");
    loop {
        line.clear();
        assert!(output.read_line(&mut line).unwrap() > 0);
        if line.contains("REMOTE_CONNECTED") {
            break;
        }
    }
    let keep = lookup(ctx, "remote.keep");
    let debug = shared()
        .execute(13, 0, b"{\"include_peers\":true,\"limit\":4}")
        .unwrap()
        .data;
    if denied {
        assert_eq!(debug["complete"], false);
        assert_eq!(debug["missingSources"][0]["code"], 5);
    } else {
        assert_eq!(debug["complete"], true);
        assert_eq!(debug["sources"].as_array().unwrap().len(), 2);
    }
    let data = args();
    let unstarted = ok(4, ctx, conn, data, "");
    ok(8, unstarted, 0, 0, "");
    assert_eq!(wait(unstarted).0, 31);
    for method in ["echo", "async", "roundtrip"] {
        let r = wait(begin(ctx, conn, data, method, 2000));
        assert_eq!(r.0, 0, "{method}");
        flex_data_release(r.1);
    }
    assert_eq!(wait(begin(ctx, conn, data, "unknown", 2000)).0, 35);
    for _ in 0..30 {
        let req = begin(ctx, conn, data, "async", 2000);
        ok(8, req, 0, 0, "");
        assert_eq!(wait(req).0, 31);
    }
    assert_eq!(wait(begin(ctx, conn, data, "async", 1)).0, 32);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..50 {
                    let r = wait(begin(ctx, conn, data, "echo", 2000));
                    assert_eq!(r.0, 0);
                    flex_data_release(r.1);
                }
            });
        }
    });
    let snapshot = shared().execute(8, 0, b"").unwrap().data;
    let storage = &snapshot["rpc"]["network"]["owners"][0]["storage"];
    assert_eq!(storage["shared"], !inline);
    if !inline {
        for field in ["offered", "imported", "reused"] {
            assert!(storage[field].as_u64().unwrap() > 0, "{field}");
        }
    } else {
        assert_eq!(storage["offered"], 0);
    }
    if std::env::var_os("FLEX_GRACEFUL").is_some() {
        let result = wait(begin(ctx, keep, data, "retain", 2000));
        assert_eq!(result.0, 0);
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"detach\n")
            .unwrap();
        loop {
            line.clear();
            assert!(output.read_line(&mut line).unwrap() > 0);
            if line.contains("REMOTE_RETAINED_PASS") {
                break;
            }
        }
        check_large(result.1);
        assert!(matches!(op(4, ctx, keep, data, "").0, 33 | 37));
        child.stdin.as_mut().unwrap().write_all(b"exit\n").unwrap();
        assert!(child.wait().unwrap().success());
        flex_data_release(result.1);
        flex_data_release(data);
        shared().execute(7, host, b"").unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        return;
    }
    let retained = wait(begin(ctx, keep, data, "echo", 2000));
    assert_eq!(retained.0, 0);
    assert_eq!(
        shared().execute(8, 0, b"").unwrap().data["rpc"]["network"]["links"],
        1
    );
    let r = wait(begin(ctx, conn, data, "withdraw", 2000));
    assert_eq!(r.0, 0);
    flex_data_release(r.1);
    assert_eq!(op(4, ctx, conn, data, "").0, 33);
    // Losing only discovery must not kill already prepared full-duplex routes.
    shared().execute(12, host, b"").unwrap();
    assert!(shared().execute(11, ctx, b"\"remote.keep\"").is_err());
    for method in ["echo", "roundtrip"] {
        let r = wait(begin(ctx, keep, data, method, 2000));
        assert_eq!(r.0, 0);
        flex_data_release(r.1);
    }
    assert_eq!(wait(begin(ctx, keep, data, "die", 2000)).0, 38);
    child.wait().unwrap();
    let end = Instant::now() + Duration::from_secs(2);
    while op(4, ctx, keep, data, "").0 == 0 {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(op(4, ctx, keep, data, "").0, 37);
    check_large(retained.1);
    flex_data_release(retained.1);
    flex_data_release(data);
    shared().execute(7, host, b"").unwrap();
    assert_eq!(
        shared().execute(8, 0, b"").unwrap().data["rpc"]["requests"],
        0
    );
    std::fs::remove_dir_all(dir).unwrap();
}

fn check_large(token: u64) {
    let mut info = FlexDataInfo::default();
    assert_eq!(unsafe { flex_data_info(token, &mut info) }, 0);
    let bytes = unsafe { std::slice::from_raw_parts(info.bytes, info.byte_length as usize) };
    let map = data::FlexMap::from_bytes(bytes, data::Limits::default()).unwrap();
    let large = map.get_bytes("large").unwrap();
    assert_eq!(large.len(), 128 << 10);
    assert!(large.as_slice().iter().all(|b| *b == 0x5a));
}

#[test]
fn peer_debug_requires_receiver_permission() {
    run_variant("FLEX_DEBUG_DENIED");
}

#[test]
fn inline_capability_fallback() {
    run_variant("FLEX_INLINE_ONLY");
}

#[test]
fn graceful_disconnect_with_live_readers() {
    run_variant("FLEX_GRACEFUL");
}

fn run_variant(flag: &str) {
    if std::env::var_os("FLEX_REMOTE_CONFIG").is_some() {
        return;
    }
    assert!(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "process_rpc_contract", "--nocapture"])
            .env(flag, "1")
            .status()
            .unwrap()
            .success()
    );
}
