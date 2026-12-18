//! Notification routing contract for independent Dart VM adapters. These are
//! native stand-ins for two PostCObject implementations, not actual Dart VMs.
use flex_runtime::{bootstrap::shared, data::abi::*, rpc::*};
use serde_json::json;
use std::{
    ptr::null,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

// Port IDs belong to their VM; equality must not select a notification entry.
const PORT: u64 = 97;
static POSTS: Mutex<[usize; 2]> = Mutex::new([0; 2]);
static BAD_POST: AtomicBool = AtomicBool::new(false);

#[repr(C)]
struct Message {
    kind: i32,
    value: [i64; 5],
}

unsafe fn posted(vm: usize, port: i64, message: *mut Message) -> bool {
    let message = unsafe { &*message };
    if port != PORT as i64 || message.kind != 3 || message.value[0] != 1 {
        BAD_POST.store(true, Ordering::Relaxed);
        return false;
    }
    POSTS.lock().unwrap()[vm] += 1;
    true
}

unsafe extern "C" fn post_a(port: i64, message: *mut Message) -> bool {
    unsafe { posted(0, port, message) }
}

unsafe extern "C" fn post_b(port: i64, message: *mut Message) -> bool {
    unsafe { posted(1, port, message) }
}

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

fn context(label: &str, callback: usize) -> u64 {
    let context = shared()
        .execute(2, 0, json!(label).to_string().as_bytes())
        .unwrap()
        .handle;
    assert_eq!(unsafe { flex_rpc_attach(context, callback, PORT, 1) }, 0);
    context
}

fn register(context: u64, name: &str) {
    let registration = ok(1, context, 0, 0, "");
    shared()
        .execute(
            10,
            context,
            json!({"name":name,"registration":registration})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
}

fn lookup(context: u64, name: &str) -> u64 {
    shared()
        .execute(11, context, json!(name).to_string().as_bytes())
        .unwrap()
        .handle
}

fn start(context: u64, connection: u64, args: u64) -> u64 {
    let request = ok(4, context, connection, args, "");
    ok(5, request, 0, 0, "echo");
    request
}

fn drain(context: u64) {
    loop {
        let mut event = FlexRpcEvent::default();
        let mut method = vec![0; flex_runtime::resources::current().call.method_bytes];
        assert_eq!(
            unsafe {
                flex_rpc_event(
                    context,
                    0,
                    &mut event,
                    method.as_mut_ptr(),
                    method.len() as u64,
                )
            },
            0
        );
        match event.kind {
            0 => return,
            1 => {
                ok(10, event.request, 0, 0, "");
                ok(7, event.request, 0, event.args, "");
                flex_data_release(event.args);
            }
            2 | 3 => {}
            _ => panic!("unexpected event"),
        }
    }
}

unsafe extern "C" fn empty(_: u64, _: u64) -> u32 {
    0
}

#[test]
fn distinct_vm_notifiers_with_equal_port_ids_and_independent_context_exit() {
    let core = shared();
    let host = core
        .execute(
            1,
            0,
            json!({"realm":"vm.routing","role":"host","backend":"local","credential":vec![57;32]})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    let a = context("vm.a", post_a as *const () as usize);
    let b = context("vm.b", post_b as *const () as usize);
    register(a, "vm.a");
    register(b, "vm.b");
    let ab = lookup(a, "vm.b");
    let ba = lookup(b, "vm.a");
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

    let before = *POSTS.lock().unwrap();
    let request = start(a, ab, args);
    assert_eq!(*POSTS.lock().unwrap(), [before[0], before[1] + 1]);
    // A post only wakes the receiver; no Dart handler executes inline.
    assert_eq!(op(6, request, 0, 0, "").0, PENDING);
    drain(b);
    assert_eq!(*POSTS.lock().unwrap(), [before[0] + 1, before[1] + 1]);
    drain(a);
    let retained = ok(6, request, 0, 0, "");

    for _ in 0..32 {
        let to_b = start(a, ab, args);
        let to_a = start(b, ba, args);
        drain(a);
        drain(b);
        drain(a);
        flex_data_release(ok(6, to_b, 0, 0, ""));
        flex_data_release(ok(6, to_a, 0, 0, ""));
    }

    let stream_reg = ok(1, b, 1, 0, "");
    core.execute(
        10,
        b,
        json!({"name":"vm.stream","registration":stream_reg})
            .to_string()
            .as_bytes(),
    )
    .unwrap();
    let stream_connection = lookup(a, "vm.stream");
    let stream = ok(11, a, stream_connection, args, "");
    let before_stream = *POSTS.lock().unwrap();
    ok(12, stream, 0, 0, "values");
    assert!(POSTS.lock().unwrap()[0] > before_stream[0]);
    // Data/control events must continue to target the selected VM callback,
    // even though both adapters report the same port number.
    let event = take_event(a);
    assert_eq!(event.kind, 8);
    ok(13, stream, 0, 0, "values");
    let invocation = take_event(b);
    assert_eq!(invocation.kind, 4);
    ok(10, stream, 0, 0, "");
    flex_data_release(invocation.args);
    ok(14, stream, 0, args, "");
    let received = take_event(a);
    assert_eq!(received.kind, 5);
    flex_data_release(received.args);
    ok(15, stream, 0, 0, "");
    assert_eq!(take_event(b).kind, 6);
    ok(17, stream, 0, 0, "");
    assert_eq!(take_event(b).kind, 7);
    assert_eq!(take_event(a).kind, 2);
    assert_eq!(op(6, stream, 0, 0, ""), (0, 0));

    let pending = start(a, ab, args);
    // Explicit adapter teardown while both notification implementations remain
    // loaded. This does NOT model unloading a VM or quiescing copied callbacks.
    core.execute(3, b, b"null").unwrap();
    drain(a);
    assert_eq!(op(6, pending, 0, 0, "").0, CLOSED);
    assert_eq!(op(4, a, ab, args, "").0, GONE);
    let after_close = *POSTS.lock().unwrap();

    let replacement = context("vm.b.replacement", post_b as *const () as usize);
    register(replacement, "vm.b");
    assert_eq!(op(4, a, ab, args, "").0, GONE);
    let current = lookup(a, "vm.b");
    let request = start(a, current, args);
    drain(replacement);
    drain(a);
    flex_data_release(ok(6, request, 0, 0, ""));
    assert!(POSTS.lock().unwrap()[1] > after_close[1]);
    let mut info = FlexDataInfo::default();
    assert_eq!(unsafe { flex_data_info(retained, &mut info) }, 0);
    assert_eq!(info.kind, 6);
    assert!(!BAD_POST.load(Ordering::Relaxed));

    flex_data_release(retained);
    flex_data_release(args);
    core.execute(3, replacement, b"null").unwrap();
    core.execute(3, a, b"null").unwrap();
    let snapshot = core.execute(8, 0, b"null").unwrap().data;
    assert_eq!(snapshot["rpc"]["requests"], 0);
    assert_eq!(snapshot["rpc"]["connections"], 0);
    assert_eq!(snapshot["data"]["handle_count"], 0);
    core.execute(7, host.handle, b"null").unwrap();
}

fn take_event(context: u64) -> FlexRpcEvent {
    let mut event = FlexRpcEvent::default();
    let mut bytes = vec![0; flex_runtime::resources::current().call.method_bytes];
    assert_eq!(
        unsafe {
            flex_rpc_event(
                context,
                0,
                &mut event,
                bytes.as_mut_ptr(),
                bytes.len() as u64,
            )
        },
        0
    );
    event
}
