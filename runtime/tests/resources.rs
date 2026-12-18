//! Admission, rollback, configuration rejection and increases above former fixed ceilings.
use flex_runtime::{
    abi::*,
    bootstrap::shared,
    data::{self, Limits, abi::*, writer::*},
    resources,
    rpc::*,
};
use serde_json::{Value, json};
use std::ptr::{null, null_mut};

fn config(resources: Value) -> Value {
    json!({"realm":"resources.test","role":"host","backend":"local","credential":vec![73;32],"debug":{"enabled":true},"resources":resources})
}

fn cmd(op: u32, handle: u64, v: Value) -> (u32, u64, Value) {
    let (code, h, bytes) = run(shared().instance(), op, handle, v.to_string().as_bytes());
    let value =
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes)));
    (code, h, value)
}

fn init(c: Value) -> u64 {
    let (code, h, v) = cmd(1, 0, c);
    assert_eq!(code, 0, "{v}");
    h
}

fn stop(h: u64) {
    assert_eq!(cmd(7, h, Value::Null).0, 0);
}

fn open(name: &str) -> u64 {
    let (code, h, v) = cmd(2, 0, json!(name));
    assert_eq!(code, 0, "{v}");
    h
}

fn op(op: u32, a: u64, b: u64, c: u64, text: &str) -> (u32, u64) {
    let mut out = 0;
    let code = unsafe { flex_rpc(op, a, b, c, text.as_ptr(), text.len() as u32, &mut out) };
    (code, out)
}

unsafe extern "C" fn noop(_: u64, _: u64) {}

fn attach(c: u64) {
    assert_eq!(
        unsafe { flex_rpc_attach(c, noop as *const () as usize, c, 0) },
        0
    );
}

fn import(bytes: &[u8]) -> (u32, u64) {
    let mut h = 0;
    let code = unsafe {
        flex_data_import(
            1,
            shared().instance().as_ptr(),
            bytes.as_ptr(),
            bytes.len() as u64,
            null(),
            6,
            &mut h,
        )
    };
    (code, h)
}

unsafe extern "C" fn empty(_: u64, _: u64) -> u32 {
    0
}

fn nested(l: data::ListBuilder, n: usize) -> data::Result<()> {
    if n == 0 {
        l.add_null()
    } else {
        l.add_list(|l| nested(l, n - 1))
    }
}

#[test]
fn runtime_resource_configuration_contract() {
    let defaults = serde_json::to_value(resources::Config::default()).unwrap();
    // Keep the annotated input complete, including every optional quota and default.
    let template = include_str!("../../config/runtime.example.jsonc")
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let template: Value = serde_json::from_str(&template).unwrap();
    assert_eq!(template["resources"], defaults);
    assert_eq!(cmd(14, 0, Value::Null).2, defaults);
    let initial = data::build_map(Limits::default(), |m| m.put_int64("k", 1)).unwrap();
    let wire = initial.wire_bytes().to_vec();
    // Invalid or failed initialization cannot alter the effective policy.
    for invalid in [
        json!({"unknown":1}),
        json!({"data":{"initial_bytes":256}}),
        json!({"data":{"handles":0}}),
        json!({"data":{"validate_data":1}}),
        json!({"call":{"error_message_bytes":0}}),
        json!({"call":{"error_stack_bytes":0}}),
        json!({"call":{"error_message_bytes":u64::MAX}}),
        json!({"call":{"error_stack_bytes":u64::MAX}}),
        json!({"rpc":{"stream_sends":0}}),
        json!({"rpc":{"stream_sends":i32::MAX as u64 + 1}}),
        json!({"registry":{"frame_bytes":65536}}),
        json!({"diagnostics":{"page_rows":1}}),
        json!({"data":{"max_depth":u64::MAX}}),
    ] {
        assert_eq!(cmd(1, 0, config(invalid)).0, 1);
        assert_eq!(cmd(14, 0, Value::Null).2, defaults);
    }
    let mut failed = config(json!({"data":{"handles":2}}));
    failed["backend"] = json!("pathname");
    failed["directory"] = json!("/no-such-flex-resource-directory");
    assert_ne!(cmd(1, 0, failed).0, 0);
    // Explicit cross-process initialization commits local policy first. A failed
    // transport upgrade leaves that usable local runtime until explicit shutdown.
    assert_eq!(cmd(14, 0, Value::Null).2["data"]["handles"], 2);
    assert_eq!(cmd(17, 0, Value::Null).0, 0);
    let mut duplicate = config(json!({"storage":{"idle_bytes":0}}));
    duplicate["storage"] = json!({"idle_bytes":0});
    assert_eq!(cmd(1, 0, duplicate).0, 1);
    let tiny = config(
        json!({"bootstrap":{"contexts":2,"tasks":1},"registry":{"sessions":2,"endpoints":1,"session_endpoints":1},"data":{"max_bytes":256,"max_depth":2,"max_elements":2,"max_work":4096,"handles":2,"writers_per_thread":1,"metadata_bytes":4096},"rpc":{"registrations":1,"context_registrations":1},"call":{"method_bytes":8,"timeout_ms":50},"diagnostics":{"page_rows":2,"default_rows":1,"events":2,"event_page":1,"error_buckets":1,"graph_depth":1,"resource_links":1}}),
    );
    let host = init(tiny.clone());
    assert_eq!(cmd(1, 0, tiny.clone()).0, 2);
    let mut conflict = tiny.clone();
    conflict["resources"]["data"]["handles"] = json!(3);
    assert_eq!(cmd(1, 0, conflict).0, 2);
    let a = open("a");
    let b = open("b");
    assert_eq!(cmd(2, 0, json!("c")).0, 13);
    assert_eq!(cmd(4, a, json!("one")).0, 0);
    assert_eq!(cmd(4, b, json!("two")).0, 13);
    attach(a);
    assert_eq!(op(1, a, 0, 0, "").0, 0);
    assert_eq!(op(1, a, 0, 0, "").0, 13);
    let (_, h1) = import(&wire);
    let (_, h2) = import(&wire);
    assert_eq!(import(&wire).0, 13);
    flex_data_release(h1);
    let (code, h3) = import(&wire);
    assert_eq!(code, 0);
    flex_data_release(h2);
    flex_data_release(h3);
    assert!(data::build_list(Limits::default(), |l| nested(l, 2)).is_err());
    assert!(data::build_map(Limits::default(), |m| m.put_string("s", &"x".repeat(256))).is_err());
    let mut first = FlexWriteBuffer::default();
    let mut second = FlexWriteBuffer::default();
    unsafe {
        assert_eq!(
            flex_writer_begin(1, shared().instance().as_ptr(), 6, null(), 256, &mut first),
            0
        );
        assert_eq!(
            flex_writer_begin(1, shared().instance().as_ptr(), 6, null(), 256, &mut second),
            13
        );
        assert_eq!(flex_writer_reserve(first.token, 32, 4097, &mut second), 13);
        assert_eq!(flex_writer_abort(first.token), 0);
        assert_eq!(
            flex_writer_begin(1, shared().instance().as_ptr(), 6, null(), 256, &mut second),
            0
        );
        flex_writer_abort(second.token);
        let mut task = 0;
        assert_eq!(
            flex_task_submit(
                1,
                shared().instance().as_ptr(),
                14,
                0,
                null(),
                0,
                None,
                0,
                &mut task
            ),
            0
        );
        let mut more = 0;
        assert_eq!(
            flex_task_submit(
                1,
                shared().instance().as_ptr(),
                14,
                0,
                null(),
                0,
                None,
                0,
                &mut more
            ),
            13
        );
        assert_eq!(flex_task_forget(task), 0);
    }
    let debug = cmd(13, 0, json!({}));
    assert_eq!(debug.0, 0);
    assert_eq!(
        debug.2["sources"][0]["data"]["resources"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        debug.2["sources"][0]["data"]["events"]["items"]
            .as_array()
            .unwrap()
            .len()
            <= 1
    );
    assert!(
        debug.2["sources"][0]["data"]["events"]["errors"]
            .as_object()
            .unwrap()
            .len()
            <= 1
    );
    let (code, graph_handle) = import(&wire);
    assert_eq!(code, 0);
    let graph = cmd(
        13,
        0,
        json!({"action":"explainRetention","id":format!("handle:{graph_handle}")}),
    );
    assert_eq!(graph.0, 0);
    assert_eq!(graph.2["sources"][0]["data"]["partial"], true);
    for row in graph.2["sources"][0]["data"]["resources"]
        .as_array()
        .unwrap()
    {
        assert!(row["links"].as_array().unwrap().len() <= 1);
    }
    flex_data_release(graph_handle);
    assert_eq!(cmd(13, 0, json!({"limit":3})).0, 1);
    stop(host);
    // Reinitialization uses the new policy; exceed previous fixed hard ceilings.
    let high = config(
        json!({"bootstrap":{"contexts":4100,"tasks":130,"input_bytes":65536,"result_bytes":131072},"registry":{"sessions":4200,"endpoints":5000,"session_endpoints":5000,"name_bytes":20000,"frame_bytes":65535},"data":{"handles":4100,"writers_per_thread":130,"max_depth":1024,"max_bytes":32<<20},"rpc":{"requests":5000,"connections":5000,"registrations":2000,"context_registrations":2000},"call":{"method_bytes":512,"timeout_ms":172800000}}),
    );
    let host = init(high.clone());
    let deep = data::build_list(Limits::default(), |l| nested(l, 511)).unwrap();
    assert!(data::FlexList::from_bytes(deep.wire_bytes(), Limits::default()).is_ok());
    let mut handles = Vec::new();
    for _ in 0..4100 {
        let (c, h) = import(&wire);
        assert_eq!(c, 0);
        handles.push(h);
    }
    assert_eq!(import(&wire).0, 13);
    for h in handles {
        flex_data_release(h);
    }
    let mut writers = Vec::new();
    for _ in 0..130 {
        let mut w = FlexWriteBuffer::default();
        assert_eq!(
            unsafe { flex_writer_begin(1, shared().instance().as_ptr(), 6, null(), 256, &mut w) },
            0
        );
        writers.push(w.token);
    }
    for w in writers {
        flex_writer_abort(w);
    }
    let server = open("server");
    attach(server);
    let mut registrations = Vec::new();
    for _ in 0..1100 {
        let (c, r) = op(1, server, 0, 0, "");
        assert_eq!(c, 0);
        registrations.push(r);
    }
    for r in registrations {
        assert_eq!(op(2, server, r, 0, "").0, 0);
    }
    // Large requests/replies use configured limits and explicit reply ownership.
    let name = "n".repeat(18000);
    let payload = json!(name).to_string();
    let mut reply = FlexReply::default();
    unsafe {
        assert_eq!(
            flex_command(
                shared().instance().as_ptr(),
                4,
                server,
                payload.as_ptr(),
                payload.len() as u64,
                &mut reply
            ),
            0
        );
        assert!(reply.length > 16384);
        flex_reply_release(&mut reply);
        assert!(reply.data.is_null());
        flex_reply_release(&mut reply);
    }
    // Task replies share the same dynamic layout and are not truncated.
    unsafe {
        let mut task = 0;
        assert_eq!(
            flex_task_submit(
                1,
                shared().instance().as_ptr(),
                5,
                server,
                payload.as_ptr(),
                payload.len() as u64,
                None,
                0,
                &mut task
            ),
            0
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            let code = flex_task_take(task, &mut reply);
            if code == 18 {
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
                continue;
            }
            assert_eq!(code, 0);
            assert!(reply.length > 16384);
            let data: Value = serde_json::from_slice(std::slice::from_raw_parts(
                reply.data,
                reply.length as usize,
            ))
            .unwrap();
            assert_eq!(data["name"], name);
            flex_reply_release(&mut reply);
            break;
        }
        assert_eq!(flex_task_forget(task), 0);
    }
    // A 512-byte method survives dispatch with a configured buffer.
    let (code, reg) = op(1, server, 0, 0, "");
    assert_eq!(code, 0);
    assert_eq!(
        cmd(10, server, json!({"name":"echo","registration":reg})).0,
        0
    );
    let client = open("client");
    attach(client);
    let (code, connection, _) = cmd(11, client, json!("echo"));
    assert_eq!(code, 0);
    let (_, args) = import(&wire);
    let (code, request) = op(4, client, connection, args, "");
    assert_eq!(code, 0);
    assert_eq!(op(5, request, 172800000, 0, &"m".repeat(512)).0, 0);
    let mut event = FlexRpcEvent::default();
    let mut method = vec![0; 512];
    assert_eq!(
        unsafe { flex_rpc_event(server, request, &mut event, method.as_mut_ptr(), 512) },
        0
    );
    assert_eq!(event.length, 512);
    assert_eq!(method, vec![b'm'; 512]);
    flex_data_release(event.args);
    assert_eq!(op(7, request, 35, 0, "").0, 0);
    assert_eq!(op(6, request, 0, 0, "").0, 35);
    // An insufficient caller buffer rejects the request without writing past it.
    let (code, short_request) = op(4, client, connection, args, "");
    assert_eq!(code, 0);
    assert_eq!(op(5, short_request, 0, 0, &"m".repeat(512)).0, 0);
    let mut short_event = FlexRpcEvent::default();
    let mut short_buffer = [0xAA; 257];
    assert_eq!(
        unsafe {
            flex_rpc_event(
                server,
                short_request,
                &mut short_event,
                short_buffer.as_mut_ptr(),
                256,
            )
        },
        0
    );
    assert_eq!(short_event.kind, 0);
    assert_eq!(short_buffer, [0xAA; 257]);
    assert_eq!(op(6, short_request, 0, 0, "").0, 13);
    flex_data_release(args);
    // A high context quota is actually admitted, rather than validated then capped.
    for n in 0..4098 {
        open(&format!("context.{n}"));
    }
    assert_eq!(cmd(2, 0, json!("overflow")).0, 13);
    stop(host);
    // Unknown top-level resource fields are rejected without changing policy.
    for (key, value) in [
        ("timeout_ms", json!(25)),
        ("max_contexts", json!(3)),
        ("storage", json!({"idle_bytes":0})),
        ("rpc", json!({"requests":5000})),
    ] {
        let mut invalid = config(json!({}));
        invalid[key] = value;
        assert_eq!(cmd(1, 0, invalid).0, 1);
    }
    // Native callback builders and language storage writers use the same data contract.
    let mut h = 0;
    assert_eq!(
        unsafe {
            flex_data_build(
                1,
                shared().instance().as_ptr(),
                6,
                null(),
                Some(empty),
                0,
                &mut h,
            )
        },
        0
    );
    flex_data_release(h);
    let mut out = [0u64; 14];
    assert_eq!(
        unsafe { resources::flex_resource_limits(out.as_mut_ptr()) },
        0
    );
    assert_eq!(unsafe { resources::flex_resource_limits(null_mut()) }, 1);
}
