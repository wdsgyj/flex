//! Stream C ABI: lifetime, bounded handoffs, deadlines, publication and teardown.
use flex_runtime::{
    bootstrap::shared,
    data::{self, abi::*},
    rpc::*,
};
use serde_json::json;
use std::{
    ptr::null,
    time::{Duration, Instant},
};

fn op(op: u32, a: u64, b: u64, c: u64, text: &str) -> (u32, u64) {
    let mut out = 0;
    let status = unsafe { flex_rpc(op, a, b, c, text.as_ptr(), text.len() as u32, &mut out) };
    (status, out)
}

fn ok(opcode: u32, a: u64, b: u64, c: u64, text: &str) -> u64 {
    let result = op(opcode, a, b, c, text);
    assert_eq!(result.0, 0, "operation {opcode}");
    result.1
}

unsafe extern "C" fn signal(_: u64, _: u64) {}

fn event(context: u64) -> FlexRpcEvent {
    let mut event = FlexRpcEvent::default();
    let mut text = [0u8; 1024];
    assert_eq!(
        unsafe { flex_rpc_event(context, 0, &mut event, text.as_mut_ptr(), text.len() as u64) },
        0
    );
    event
}

fn next(context: u64, kind: u32) -> FlexRpcEvent {
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        let e = event(context);
        if e.kind == kind {
            return e;
        }
        assert!(e.kind == 0 || e.kind == 7, "unexpected event {}", e.kind);
        assert!(Instant::now() < end);
        std::thread::yield_now();
    }
}

fn prepare(caller: u64, connection: u64, args: u64, timeout: u64) -> u64 {
    let r = ok(11, caller, connection, args, "");
    ok(12, r, timeout, 0, "values");
    assert_eq!(next(caller, 8).request, r);
    r
}

fn inspect(id: String) -> serde_json::Value {
    shared()
        .execute(
            13,
            0,
            json!({"action":"inspect","id":id}).to_string().as_bytes(),
        )
        .unwrap()
        .data["sources"][0]["data"]
        .clone()
}

#[test]
fn stream_state_contract() {
    let core = shared();
    core.execute(
        1,
        0,
        br#"{"realm":"stream.tests","role":"host","backend":"local","debug":{"enabled":true},"resources":{"rpc":{"requests":4,"context_requests":4,"stream_sends":3}}}"#,
    )
    .unwrap();
    let server = core.execute(2, 0, b"\"stream.server\"").unwrap().handle;
    let caller = core.execute(2, 0, b"\"stream.caller\"").unwrap().handle;
    for c in [server, caller] {
        assert_eq!(
            unsafe { flex_rpc_attach(c, signal as *const () as usize, c, 0) },
            0
        );
    }
    let reg = ok(1, server, 1, 0, "");
    core.execute(
        10,
        server,
        json!({"name":"stream","registration":reg})
            .to_string()
            .as_bytes(),
    )
    .unwrap();
    let connection = core.execute(11, caller, b"\"stream\"").unwrap().handle;
    let value = data::build_map(Default::default(), |m| m.put_int64("n", 42)).unwrap();
    // Publish through the normal immutable data ABI.
    let bytes = value.wire_bytes();
    let mut args = 0;
    assert_eq!(
        unsafe {
            flex_data_import(
                1,
                core.instance().as_ptr(),
                bytes.as_ptr(),
                bytes.len() as u64,
                null(),
                6,
                &mut args,
            )
        },
        0
    );
    assert_eq!(op(4, caller, connection, args, "").0, MODE_MISMATCH);
    // Unstarted streams reserve request quota; terminal results still reserve until take.
    let prepared: Vec<_> = (0..4)
        .map(|_| prepare(caller, connection, args, 0))
        .collect();
    assert_eq!(op(11, caller, connection, args, "").0, 13);
    for r in &prepared {
        ok(8, *r, 0, 0, "");
    }
    assert_eq!(op(11, caller, connection, args, "").0, 13);
    for r in prepared {
        assert_eq!(op(6, r, 0, 0, "").0, CANCELED);
    }
    let mut limits = [0u64; 14];
    assert_eq!(
        unsafe { flex_runtime::resources::flex_resource_limits(limits.as_mut_ptr()) },
        0
    );
    assert_eq!(limits[13], 3);
    let r = prepare(caller, connection, args, 0);
    let prepared = inspect(format!("request:{r}"));
    assert_eq!(prepared["resource"]["state"], "prepared");
    assert_eq!(prepared["resource"]["attributes"]["stream"], true);
    assert_eq!(event(server).kind, 0); // prepared does not dispatch a handler
    ok(13, r, 0, 0, "values");
    let invocation = next(server, 4);
    assert_eq!(invocation.request, r);
    ok(10, r, 0, 0, "");
    flex_data_release(invocation.args);
    for n in 1..=20 {
        ok(14, r, 0, args, "");
        let pending = inspect(format!("request:{r}"));
        assert_eq!(pending["resource"]["state"], "running");
        assert_eq!(pending["resource"]["attributes"]["awaiting_handoff"], true);
        assert_eq!(pending["resource"]["attributes"]["messages"], n);
        assert!(
            pending["resource"]["links"]
                .as_array()
                .unwrap()
                .iter()
                .any(|link| {
                    link["relation"] == "holds"
                        && link["target"].as_str().unwrap().starts_with("owner:")
                })
        );
        assert_eq!(op(14, r, 0, args, "").0, PENDING);
        assert_eq!(op(16, r, 0, 0, "").0, PENDING);
        assert_eq!(op(15, r, 0, 0, "").0, 1); // cannot ack before acquiring the View
        let e = next(caller, 5);
        assert_ne!(e.args, 0);
        ok(15, r, 0, 0, "");
        assert_eq!(next(server, 6).request, r);
        ok(16, r, 0, 0, "");
        // Closing the stream must not invalidate retained messages.
        flex_data_release(e.args);
    }
    ok(14, r, 0, args, "");
    let held = next(caller, 5).args;
    ok(17, r, 0, 0, "");
    assert_eq!(next(caller, 2).request, r);
    assert_eq!(op(6, r, 0, 0, ""), (0, 0));
    assert_eq!(op(14, r, 0, args, "").0, STREAM_CLOSED);
    let mut info = FlexDataInfo::default();
    assert_eq!(unsafe { flex_data_info(held, &mut info) }, 0);
    flex_data_release(held);
    assert_eq!(next(server, 7).request, r);
    // Explicit close before start; idempotent close, no producer dispatch.
    let r = prepare(caller, connection, args, 0);
    ok(8, r, 0, 0, "");
    ok(8, r, 0, 0, "");
    next(caller, 2);
    assert_eq!(op(6, r, 0, 0, "").0, CANCELED);
    while event(server).kind != 0 {}
    // The deadline includes time waiting for the first listener.
    let r = prepare(caller, connection, args, 1);
    next(caller, 2);
    assert_eq!(op(6, r, 0, 0, "").0, DEADLINE);
    // Active cancellation releases an outstanding handoff.
    let r = prepare(caller, connection, args, 0);
    ok(13, r, 0, 0, "values");
    let e = next(server, 4);
    ok(10, r, 0, 0, "");
    flex_data_release(e.args);
    ok(14, r, 0, args, "");
    ok(8, r, 0, 0, "");
    assert_eq!(next(caller, 2).request, r);
    assert_eq!(op(6, r, 0, 0, "").0, CANCELED);
    assert_eq!(op(16, r, 0, 0, "").0, STREAM_CLOSED);
    while event(server).kind != 0 {}
    // A stalled producer dispatcher cannot accumulate unbounded stop notifications,
    // even after consumers have taken all terminal results.
    let active: Vec<_> = (0..4)
        .map(|_| {
            let r = prepare(caller, connection, args, 0);
            ok(13, r, 0, 0, "values");
            let invocation = next(server, 4);
            ok(10, r, 0, 0, "");
            flex_data_release(invocation.args);
            r
        })
        .collect();
    for r in &active {
        ok(17, *r, 0, 0, "");
        assert_eq!(next(caller, 2).request, *r);
        assert_eq!(op(6, *r, 0, 0, ""), (0, 0));
    }
    assert_eq!(op(11, caller, connection, args, "").0, 13);
    let stop = inspect(format!("stream-stop:{}", active[0]));
    assert_eq!(stop["resource"]["state"], "stopping_producer");
    assert!(
        stop["resource"]["links"]
            .as_array()
            .unwrap()
            .iter()
            .any(|link| {
                link["relation"] == "belongsTo" && link["target"] == format!("context:{server}")
            })
    );
    assert_eq!(next(server, 7).request, active[0]);
    assert_eq!(inspect(format!("stream-stop:{}", active[0]))["gone"], true);
    let recovered = prepare(caller, connection, args, 0);
    ok(8, recovered, 0, 0, "");
    next(caller, 2);
    assert_eq!(op(6, recovered, 0, 0, "").0, CANCELED);
    while event(server).kind != 0 {}
    // Endpoint withdrawal after prepare is caught at start.
    let r = prepare(caller, connection, args, 0);
    core.execute(
        6,
        server,
        json!({"name":"stream","generation":1})
            .to_string()
            .as_bytes(),
    )
    .err();
    core.execute(3, server, b"null").unwrap();
    ok(13, r, 0, 0, "values");
    next(caller, 2);
    assert_eq!(op(6, r, 0, 0, "").0, CLOSED);
    flex_data_release(args);
    core.execute(3, caller, b"null").unwrap();
    assert_eq!(
        core.execute(8, 0, b"null").unwrap().data["rpc"]["requests"],
        0
    );
}
