//! Real C ABI requests: callback reentry, thread identity, cancel races, teardown.
use flex_runtime::{bootstrap::shared, data::abi::*, rpc::*};
use serde_json::json;
use std::{
    ptr::null,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
static SERVER: AtomicU64 = AtomicU64::new(0);
static CLOSES: AtomicU64 = AtomicU64::new(0);
static CALLBACKS: AtomicU64 = AtomicU64::new(0);
static LATE: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());
thread_local! {static EXPECTED:std::cell::Cell<bool>=const{std::cell::Cell::new(false)};}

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

unsafe extern "C" fn notify(context: u64, request: u64) {
    if request == 0 {
        CLOSES.fetch_add(1, Ordering::Relaxed);
        return;
    }
    if context != SERVER.load(Ordering::Relaxed) {
        CALLBACKS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let mut e = FlexRpcEvent::default();
    let mut method_bytes = vec![0; flex_runtime::resources::current().call.method_bytes];
    assert_eq!(
        unsafe {
            flex_rpc_event(
                context,
                request,
                &mut e,
                method_bytes.as_mut_ptr(),
                method_bytes.len() as u64,
            )
        },
        0
    );
    if e.kind == 0 {
        return;
    }
    if e.kind == 3 {
        return;
    }
    assert_eq!(e.kind, 1);
    EXPECTED.with(|v| assert!(v.get(), "native invocation migrated off its caller thread"));
    match std::str::from_utf8(&method_bytes[..e.length as usize]).unwrap() {
        "echo" => {
            ok(7, e.request, 0, e.args, "");
            ok(7, e.request, 35, 0, "");
            flex_data_release(e.args);
        }
        "error" => {
            ok(7, e.request, 9001, e.args, "");
            // A duplicate/late completion cannot replace the original details.
            ok(7, e.request, 9002, 0, "");
            flex_data_release(e.args);
        }
        "wait" => {
            LATE.lock().unwrap().push((e.request, e.args));
        }
        "unknown" => {
            ok(7, e.request, 35, 0, "");
            flex_data_release(e.args);
        }
        _ => panic!("unexpected test method"),
    }
}

unsafe extern "C" fn empty(_: u64, _: u64) -> u32 {
    0
}

fn begin(context: u64, connection: u64, args: u64, method: &str, timeout: u64) -> u64 {
    let request = ok(4, context, connection, args, "");
    EXPECTED.with(|v| v.set(true));
    ok(5, request, timeout, 0, method);
    EXPECTED.with(|v| v.set(false));
    request
}

fn wait(request: u64) -> (u32, u64) {
    let start = Instant::now();
    loop {
        let r = op(6, request, 0, 0, "");
        if r.0 != 30 {
            return r;
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        std::thread::yield_now();
    }
}

fn flush() {
    for (request, args) in LATE.lock().unwrap().drain(..) {
        ok(7, request, 0, args, "");
        flex_data_release(args);
    }
}

#[test]
fn local_rpc_contract() {
    let core = shared();
    let config =
        json!({"realm":"rpc.tests","role":"host","backend":"local","credential":vec![42;32]});
    let host = core.execute(1, 0, config.to_string().as_bytes()).unwrap();
    let server = core.execute(2, 0, b"\"native.server\"").unwrap().handle;
    let caller = core.execute(2, 0, b"\"caller\"").unwrap().handle;
    SERVER.store(server, Ordering::Relaxed);
    assert_eq!(
        unsafe { flex_rpc_attach(server, notify as *const () as usize, server, 0) },
        0
    );
    assert_eq!(
        unsafe { flex_rpc_attach(caller, notify as *const () as usize, caller, 0) },
        0
    );
    let registration = ok(1, server, 0, 0, "");
    let request = json!({"name":"test.service","registration":registration});
    let endpoint = core
        .execute(10, server, request.to_string().as_bytes())
        .unwrap();
    let connection = core
        .execute(11, caller, b"\"test.service\"")
        .unwrap()
        .handle;
    let mut args = 0;
    assert_eq!(
        unsafe {
            flex_data_build(
                1,
                core.instance().as_ptr(),
                6,
                null(),
                Some(empty),
                0,
                &mut args,
            )
        },
        0
    );
    assert!(core.execute(11, caller, b"\"missing.service\"").is_err());
    // A terminal transition during waiter installation must be signaled only
    // when start publishes the request; otherwise a native waiter can miss it.
    let before = CALLBACKS.load(Ordering::Relaxed);
    let prepared = ok(4, caller, connection, args, "");
    ok(8, prepared, 0, 0, "");
    assert_eq!(CALLBACKS.load(Ordering::Relaxed), before);
    ok(5, prepared, 0, 0, "echo");
    assert_eq!(CALLBACKS.load(Ordering::Relaxed), before + 1);
    assert_eq!(wait(prepared).0, 31);

    let duplicate = ok(1, server, 0, 0, "");
    let request = json!({"name":"test.service","registration":duplicate});
    assert!(
        core.execute(10, server, request.to_string().as_bytes())
            .is_err()
    );
    ok(2, server, duplicate, 0, "");
    let request = json!({"name":"rollback.service","registration":u64::MAX});
    assert!(
        core.execute(10, server, request.to_string().as_bytes())
            .is_err()
    );
    assert!(core.execute(5, caller, b"\"rollback.service\"").is_err());
    // Handler can finish twice before start returns. The first completion wins.
    let result = wait(begin(caller, connection, args, "echo", 0));
    assert_eq!(result.0, 0);
    let retained = result.1;
    assert_eq!(wait(begin(caller, connection, args, "unknown", 0)).0, 35);
    let details = flex_runtime::data::build_map(Default::default(), |m| {
        m.put_string("message", "unexpected 中文😀\0")?;
        m.put_string("stackTrace", "origin:42\nasync:17")
    })
    .unwrap();
    let mut details_token = 0;
    let wire = details.wire_bytes();
    assert_eq!(
        unsafe {
            flex_data_import(
                1,
                core.instance().as_ptr(),
                wire.as_ptr(),
                wire.len() as u64,
                null(),
                6,
                &mut details_token,
            )
        },
        0
    );
    let request = begin(caller, connection, details_token, "error", 0);
    let (code, token) = wait(request);
    assert_eq!(code, 9001);
    assert_ne!(token, 0);
    assert_eq!(op(6, request, 0, 0, ""), (34, 0));
    let mut info = FlexDataInfo::default();
    assert_eq!(unsafe { flex_data_info(token, &mut info) }, 0);
    let received = flex_runtime::data::FlexMap::from_bytes(
        unsafe { std::slice::from_raw_parts(info.bytes, info.byte_length as usize) },
        Default::default(),
    )
    .unwrap();
    assert_eq!(
        received.get_string("message").unwrap().as_str(),
        "unexpected 中文😀\0"
    );
    assert_eq!(
        received.get_string("stackTrace").unwrap().as_str(),
        "origin:42\nasync:17"
    );
    flex_data_release(token);
    flex_data_release(details_token);
    drop(received);
    drop(details);
    // No global handler lock, and no native thread migration under contention.
    let threads: Vec<_> = (0..8)
        .map(|_| {
            std::thread::spawn(move || {
                for _ in 0..100 {
                    let r = wait(begin(caller, connection, args, "echo", 0));
                    assert_eq!(r.0, 0);
                    flex_data_release(r.1);
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    for _ in 0..100 {
        let request = begin(caller, connection, args, "wait", 0);
        let response = LATE.lock().unwrap().pop().unwrap();
        let completion = std::thread::spawn(move || {
            ok(7, response.0, 0, response.1, "");
            flex_data_release(response.1);
        });
        ok(8, request, 0, 0, "");
        completion.join().unwrap();
        let r = wait(request);
        assert!(r.0 == 0 || r.0 == 31);
        if r.0 == 0 {
            flex_data_release(r.1);
        }
        assert_eq!(op(6, request, 0, 0, "").0, 34);
    }
    let deadline = begin(caller, connection, args, "wait", 2);
    assert_eq!(wait(deadline).0, 32);
    flush();
    // Withdrawal does not cancel work already delivered to the handler.
    let pending = begin(caller, connection, args, "wait", 0);
    core.execute(6, server, endpoint.data.to_string().as_bytes())
        .unwrap();
    assert_eq!(op(4, caller, connection, args, "").0, 33);
    flush();
    let r = wait(pending);
    assert_eq!(r.0, 0);
    flex_data_release(r.1);
    let newreg = ok(1, server, 0, 0, "");
    let request = json!({"name":"test.service","registration":newreg});
    core.execute(10, server, request.to_string().as_bytes())
        .unwrap();
    assert_eq!(op(4, caller, connection, args, "").0, 33);
    let newconnection = core
        .execute(11, caller, b"\"test.service\"")
        .unwrap()
        .handle;
    let pending = begin(caller, newconnection, args, "wait", 0);
    core.execute(3, server, b"null").unwrap();
    assert_eq!(wait(pending).0, 34);
    flush();
    let mut info = FlexDataInfo::default();
    assert_eq!(unsafe { flex_data_info(retained, &mut info) }, 0);
    assert_eq!(info.kind, 6);
    flex_data_release(retained);
    flex_data_release(args);
    core.execute(3, caller, b"null").unwrap();
    let snapshot = core.execute(8, 0, b"null").unwrap().data;
    assert_eq!(snapshot["rpc"]["requests"], 0);
    assert_eq!(snapshot["rpc"]["connections"], 0);
    assert_eq!(snapshot["data"]["handle_count"], 0);
    assert!(CLOSES.load(Ordering::Relaxed) >= 2);
    core.execute(7, host.handle, b"null").unwrap();
}
