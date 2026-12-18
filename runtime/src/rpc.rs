//! Local and remote RPC. Foreign callbacks are process-lifetime trampolines, addressed by
//! numeric context only; no foreign object pointer survives a callback.
use crate::data::{FlexType, abi as data, reader::View};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

mod stream;
use stream::*;

pub const PENDING: u32 = 30;
pub const CANCELED: u32 = 31;
pub const DEADLINE: u32 = 32;
pub const GONE: u32 = 33;
pub const CLOSED: u32 = 34;
pub const UNKNOWN_METHOD: u32 = 35;
pub const FAILURE: u32 = 36;
pub const UNAVAILABLE: u32 = 37;
pub const OUTCOME_UNKNOWN: u32 = 38;
pub const MODE_MISMATCH: u32 = 39;
pub const STREAM_CLOSED: u32 = 40;
#[cfg(all(unix, not(target_os = "ios")))]
mod remote;
#[cfg(all(unix, not(target_os = "ios")))]
use remote::Frame;

#[derive(Clone)]
#[cfg_attr(target_os = "ios", allow(dead_code))]
enum RemoteRequest {
    Outgoing {
        peer: u64,
        endpoint: String,
        wire: u64,
    },
    Incoming {
        peer: u64,
        wire: u64,
    },
}

type R<T> = Result<T, u32>;

pub type Notify = unsafe extern "C" fn(u64, u64);

#[derive(Clone, Copy)]
struct Signal {
    callback: usize,
    user: u64,
    dart: bool,
    request: u64,
}

// Dart_CObject_kInt64. No pointer to transient data is posted to Dart.
#[repr(C)]
struct DartObject {
    kind: i32,
    // Dart_CObject.value union is 40 bytes on the supported 64-bit targets.
    value: [i64; 5],
}

impl Signal {
    fn send(self) {
        unsafe {
            if self.dart {
                let post: unsafe extern "C" fn(i64, *mut DartObject) -> bool =
                    std::mem::transmute(self.callback);
                let _ = post(
                    self.user as i64,
                    &mut DartObject {
                        kind: 3,
                        value: [1, 0, 0, 0, 0],
                    },
                );
            } else {
                let callback: Notify = std::mem::transmute(self.callback);
                callback(self.user, self.request);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Event {
    kind: u32,
    request: u64,
}

struct Context {
    signal: Signal,
    events: VecDeque<Event>,
    notified: bool,
}

struct Registration {
    streaming: bool,
    context: u64,
    endpoint: Option<String>,
}

struct Connection {
    context: u64,
    registration: u64,
    remote: Option<(u64, String)>,
    gone: bool,
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    /// 进程请求总数，默认 4096；已完成但未领取结果仍占用。
    pub requests: usize,
    /// 进程 Connection 总数，默认 4096。
    pub connections: usize,
    /// 进程注册总数，默认 1024；退休但仍有通知的注册继续计数。
    pub registrations: usize,
    /// 每个 Context 参与的请求数，默认 1024；caller 或 target 均计入。
    pub context_requests: usize,
    /// 每个 Context 持有的 Connection 数，默认 1024。
    pub context_connections: usize,
    /// 每个 Context 的注册数，默认 256。
    pub context_registrations: usize,
    /// 每个远程会话入站与出站请求合计，默认 1024。
    pub session_requests: usize,
    /// 每个语言侧流允许同时等待的 send 数，含正在交付的一条；默认 64。Rust 不排队消息。
    pub stream_sends: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            requests: 4096,
            connections: 4096,
            registrations: 1024,
            context_requests: 1024,
            context_connections: 1024,
            context_registrations: 256,
            session_requests: 1024,
            stream_sends: 64,
        }
    }
}

impl Limits {
    pub(crate) fn valid(&self) -> bool {
        self.requests > 0
            && self.connections > 0
            && self.registrations > 0
            && self.context_requests > 0
            && self.context_connections > 0
            && self.context_registrations > 0
            && self.session_requests > 0
            && self.stream_sends > 0
    }
}

pub(crate) fn configure_limits(limits: Limits) {
    lock().limits = limits;
}

fn request_full(s: &State, caller: u64, target: u64) -> bool {
    s.requests.len() + s.stops.len() >= s.limits.requests
        || [caller, target].into_iter().filter(|c| *c != 0).any(|c| {
            s.requests
                .values()
                .filter(|r| r.caller == c || r.target == c)
                .count()
                + s.stops.values().filter(|target| **target == c).count()
                >= s.limits.context_requests
        })
}

#[cfg(all(unix, not(target_os = "ios")))]
fn session_full(s: &State, peer: u64) -> bool {
    s.requests.values().filter(|r|matches!(r.remote,Some(RemoteRequest::Incoming{peer:p,..}|RemoteRequest::Outgoing{peer:p,..}) if p==peer)).count()>=s.limits.session_requests
}

fn connection_full(s: &State, context: u64) -> bool {
    s.connections.len() >= s.limits.connections
        || s.connections
            .values()
            .filter(|c| c.context == context)
            .count()
            >= s.limits.context_connections
}

#[derive(Default)]
struct StreamState {
    configured: bool,
    pending: Option<View>,
    awaiting: bool,
    count: u64,
}

struct Request {
    stream: Option<StreamState>,
    created_us: u64,
    caller: u64,
    target: u64,
    registration: u64,
    args: Option<View>,
    method: String,
    started: bool,
    deadline: Option<Instant>,
    result: Option<R<View>>,
    error_details: Option<View>,
    #[cfg_attr(target_os = "ios", allow(dead_code))]
    remote: Option<RemoteRequest>,
}

#[derive(Default)]
struct State {
    limits: Limits,
    next: u64,
    contexts: BTreeMap<u64, Context>,
    registrations: BTreeMap<u64, Registration>,
    endpoints: BTreeMap<String, u64>,
    retired: BTreeMap<u64, u64>,
    connections: BTreeMap<u64, Connection>,
    requests: BTreeMap<u64, Request>,
    // Terminal producer notifications keep admission bounded after caller take.
    stops: BTreeMap<u64, u64>,
    #[cfg_attr(target_os = "ios", allow(dead_code))]
    incoming: BTreeMap<(u64, u64), u64>,
}

struct Core {
    state: Mutex<State>,
    changed: Condvar,
}

fn lock() -> std::sync::MutexGuard<'static, State> {
    core().state.lock().unwrap_or_else(|e| e.into_inner())
}

fn core() -> &'static Core {
    static CORE: OnceLock<Core> = OnceLock::new();
    CORE.get_or_init(|| Core {
        state: Mutex::new(State::default()),
        changed: Condvar::new(),
    })
}

fn deadline_worker() {
    static WORKER: OnceLock<()> = OnceLock::new();
    WORKER.get_or_init(|| {
        std::thread::Builder::new()
            .name("flex-rpc-deadlines".into())
            .spawn(|| {
                loop {
                    let mut s = lock();
                    let now = Instant::now();
                    let ids: Vec<_> = s
                        .requests
                        .iter()
                        .filter(|(_, r)| r.result.is_none() && r.deadline.is_some_and(|d| d <= now))
                        .map(|(id, _)| *id)
                        .collect();
                    let mut signals = Vec::new();
                    for id in ids {
                        finish(&mut s, id, Err(DEADLINE), &mut signals);
                    }
                    retire_ready(&mut s, &mut signals);
                    if !signals.is_empty() {
                        drop(s);
                        send(signals);
                        continue;
                    }
                    let wait = s
                        .requests
                        .values()
                        .filter(|r| r.result.is_none())
                        .filter_map(|r| r.deadline)
                        .min()
                        .map(|d| d.saturating_duration_since(now))
                        .unwrap_or(Duration::from_millis(
                            crate::resources::current().call.deadline_idle_ms as u64,
                        ));
                    drop(
                        core()
                            .changed
                            .wait_timeout(s, wait)
                            .unwrap_or_else(|e| e.into_inner()),
                    );
                }
            })
            .expect("RPC deadline worker");
    });
}

fn id(s: &mut State) -> R<u64> {
    s.next = s.next.checked_add(1).ok_or(13u32)?;
    Ok(s.next)
}

fn send(signals: Vec<Signal>) {
    for signal in signals {
        signal.send();
    }
}

fn queue(s: &mut State, context: u64, event: Event, signals: &mut Vec<Signal>) {
    if let Some(c) = s.contexts.get_mut(&context) {
        c.events.push_back(event);
        if !c.signal.dart || !c.notified {
            signals.push(Signal {
                request: event.request,
                ..c.signal
            });
            c.notified = true;
        }
    }
}

fn retire_ready(s: &mut State, signals: &mut Vec<Signal>) {
    let ready: Vec<_> = s
        .retired
        .iter()
        .filter(|(reg, _)| {
            !s.requests.values().any(|r| {
                r.registration == **reg
                    && (r.started || r.stream.is_some())
                    && r.args.is_some()
                    && r.result.is_none()
            })
        })
        .map(|(reg, ctx)| (*reg, *ctx))
        .collect();
    for (reg, ctx) in ready {
        s.retired.remove(&reg);
        queue(
            s,
            ctx,
            Event {
                kind: 3,
                request: reg,
            },
            signals,
        );
    }
}

fn error_details(view: &View) -> R<()> {
    view.expect(FlexType::Map).map_err(|e| e as u32)?;
    if view.node.len != 2 {
        return Err(20);
    }
    let limits = crate::resources::current();
    for (key, max) in [
        ("message", limits.call.error_message_bytes),
        ("stackTrace", limits.call.error_stack_bytes),
    ] {
        let node = view.selected(key).map_err(|e| e as u32)?;
        if node.ty != FlexType::String {
            return Err(22);
        }
        if node.len > max {
            return Err(13);
        }
    }
    Ok(())
}

fn finish(s: &mut State, request: u64, result: R<View>, signals: &mut Vec<Signal>) {
    finish_detailed(s, request, result, None, signals);
}

fn finish_detailed(
    s: &mut State,
    request: u64,
    result: R<View>,
    mut details: Option<View>,
    signals: &mut Vec<Signal>,
) {
    // A delayed timer worker cannot let a completion after the absolute deadline win.
    let result = if s
        .requests
        .get(&request)
        .is_some_and(|r| r.result.is_none() && r.deadline.is_some_and(|d| d <= Instant::now()))
    {
        details = None;
        Err(DEADLINE)
    } else {
        result
    };
    if s.requests.get(&request).is_some_and(|r| r.result.is_none()) {
        crate::debug::event(
            "request_terminal",
            crate::debug::id("request", request),
            result.as_ref().err().copied().unwrap_or(0),
        );
        if let Some(r) = s.requests.get_mut(&request)
            && let Some(stream) = &mut r.stream
        {
            stream.pending = None;
            stream.awaiting = false;
            let target = r.target;
            if r.started && r.args.is_none() && s.contexts.contains_key(&target) {
                s.stops.insert(request, target);
                queue(s, target, Event { kind: 7, request }, signals);
            }
        }
        // Terminal requests no longer need an undelivered invocation event.
        for c in s.contexts.values_mut() {
            c.events
                .retain(|e| !matches!(e.kind, 1 | 4 | 5 | 8) || e.request != request);
        }
    }
    #[cfg(all(unix, not(target_os = "ios")))]
    if let Some(r) = s.requests.get(&request).filter(|r| r.result.is_none()) {
        match &r.remote {
            Some(RemoteRequest::Incoming { peer, wire }) => {
                let (peer, wire) = (*peer, *wire);
                let frame = match result {
                    Ok(_) if r.stream.is_some() => Frame::control(remote::STREAM_END, wire, 0),
                    Ok(view) => match crate::data::inline(&view) {
                        Ok(body) => Frame::payload(remote::RESPONSE, wire, 0, Vec::new(), body)
                            .unwrap_or_else(|e| Frame::control(remote::ERROR, wire, e as u64)),
                        Err(e) => Frame::control(remote::ERROR, wire, e as u64),
                    },
                    Err(e) => details
                        .as_ref()
                        .and_then(|v| crate::data::inline(v).ok())
                        .filter(|body| {
                            body.bytes.len() <= crate::resources::current().transport.body_bytes
                        })
                        .and_then(|body| {
                            Frame::payload(remote::ERROR, wire, e as u64, Vec::new(), body).ok()
                        })
                        .unwrap_or_else(|| Frame::control(remote::ERROR, wire, e as u64)),
                };
                frame.attribute(request, r.target, peer);
                // Removal is terminal even if the peer has disappeared. Any acquired
                // handler may finish later; its borrowed result is ignored.
                s.requests.remove(&request);
                s.incoming.remove(&(peer, wire));
                for ctx in s.contexts.values_mut() {
                    ctx.events
                        .retain(|e| e.request != request || matches!(e.kind, 3 | 7));
                }
                let fallback =
                    (frame.kind == remote::ERROR && !frame.body.is_empty()).then_some(frame.aux);
                if remote::send(peer, frame).is_err()
                    && fallback.is_none_or(|code| {
                        remote::send(peer, Frame::control(remote::ERROR, wire, code)).is_err()
                    })
                {
                    defer_terminate(peer);
                }
                return;
            }
            Some(RemoteRequest::Outgoing { peer, wire, .. })
                if (r.started || r.stream.is_some())
                    && *wire != 0
                    && (matches!(&result, Err(CANCELED | DEADLINE | CLOSED))
                        || (r.stream.is_some() && result.is_err()))
                    && remote::send(*peer, Frame::control(remote::CANCEL, *wire, 0)).is_err() =>
            {
                defer_terminate(*peer);
            }
            _ => {}
        }
    }

    if let Some(r) = s.requests.get_mut(&request) {
        if r.result.is_some() {
            return;
        }
        r.result = Some(result);
        r.error_details = details;
        r.args = None;
        r.deadline = None;
        let caller = r.caller;
        if r.started || r.stream.is_some() {
            queue(s, caller, Event { kind: 2, request }, signals);
        }
    }
}

pub(crate) fn bind(context: u64, registration: u64, endpoint: String) -> R<()> {
    let mut s = lock();
    let r = s
        .registrations
        .get_mut(&registration)
        .filter(|r| r.context == context && r.endpoint.is_none())
        .ok_or(CLOSED)?;
    crate::debug::event(
        "registration_publish",
        crate::debug::id("registration", registration),
        0,
    );
    r.endpoint = Some(endpoint.clone());
    s.endpoints.insert(endpoint, registration);
    Ok(())
}

pub(crate) fn lookup(context: u64, endpoint: &str) -> R<u64> {
    let mut s = lock();
    if !s.contexts.contains_key(&context) {
        return Err(CLOSED);
    }
    let registration = *s.endpoints.get(endpoint).ok_or(UNAVAILABLE)?;
    if connection_full(&s, context) {
        return Err(13);
    }
    let token = id(&mut s)?;
    s.connections.insert(
        token,
        Connection {
            context,
            registration,
            remote: None,
            gone: false,
        },
    );
    Ok(token)
}

pub(crate) fn withdraw(endpoint: &str) {
    let mut signals = Vec::new();
    let mut s = lock();
    if let Some(reg) = s.endpoints.remove(endpoint)
        && let Some(r) = s.registrations.remove(&reg)
    {
        crate::debug::event(
            "registration_withdraw",
            crate::debug::id("registration", reg),
            0,
        );
        s.retired.insert(reg, r.context);
    }
    retire_ready(&mut s, &mut signals);
    drop(s);
    send(signals);
    #[cfg(all(unix, not(target_os = "ios")))]
    remote::broadcast_gone(endpoint);
}

pub(crate) fn close(context: u64) {
    let mut signals = Vec::new();
    let mut s = lock();
    crate::debug::event("context_close", crate::debug::id("context", context), 0);
    if let Some(ctx) = s.contexts.remove(&context) {
        signals.push(Signal {
            request: 0,
            ..ctx.signal
        });
    }
    s.retired.retain(|_, ctx| *ctx != context);
    s.stops.retain(|_, target| *target != context);
    let regs: Vec<_> = s
        .registrations
        .iter()
        .filter(|(_, r)| r.context == context)
        .map(|(id, _)| *id)
        .collect();
    let mut gone = Vec::new();
    for reg in regs {
        if let Some(r) = s.registrations.remove(&reg)
            && let Some(e) = r.endpoint
        {
            s.endpoints.remove(&e);
            gone.push(e);
        }
    }
    s.connections.retain(|_, c| c.context != context);
    let owned: Vec<_> = s
        .requests
        .iter()
        .filter(|(_, r)| r.caller == context)
        .map(|(id, _)| *id)
        .collect();
    for id in owned {
        finish(&mut s, id, Err(CLOSED), &mut signals);
        s.requests.remove(&id);
    }

    let live: std::collections::BTreeSet<_> = s.requests.keys().copied().collect();
    for c in s.contexts.values_mut() {
        c.events
            .retain(|e| e.kind == 3 || live.contains(&e.request));
    }
    let ids: Vec<_> = s
        .requests
        .iter()
        .filter(|(_, r)| r.target == context)
        .map(|(id, _)| *id)
        .collect();
    for id in ids {
        finish(&mut s, id, Err(CLOSED), &mut signals);
    }
    retire_ready(&mut s, &mut signals);
    drop(s);
    core().changed.notify_one();
    send(signals);
    #[cfg(all(unix, not(target_os = "ios")))]
    for e in gone {
        remote::broadcast_gone(&e);
    }
    #[cfg(target_os = "ios")]
    let _ = gone;
}

pub(crate) fn snapshot() -> Value {
    #[cfg(all(unix, not(target_os = "ios")))]
    let network = remote::snapshot();
    #[cfg(not(all(unix, not(target_os = "ios"))))]
    let network = json!({"links":0});
    let s = lock();
    json!({"network":network,"contexts":s.contexts.len(),"registrations":s.registrations.len(),"connections":s.connections.len(),"requests":s.requests.len(),"retired_handlers":s.retired.len(),"stream_stop_notifications":s.stops.len(),
        "context_owners":s.contexts.iter().take(crate::resources::current().diagnostics.snapshot_rows).map(|(id,c)|json!({"context":id,"queued":c.events.len()})).collect::<Vec<_>>(),
        "registration_owners":s.registrations.iter().take(crate::resources::current().diagnostics.snapshot_rows).map(|(id,r)|json!({"registration":id,"context":r.context,"published":r.endpoint.is_some()})).collect::<Vec<_>>(),
        "connection_owners":s.connections.iter().take(crate::resources::current().diagnostics.snapshot_rows).map(|(id,c)|json!({"connection":id,"context":c.context,"registration":c.registration})).collect::<Vec<_>>(),
        "request_owners":s.requests.iter().take(crate::resources::current().diagnostics.snapshot_rows).map(|(id,r)|json!({"id":id,"caller":r.caller,"target":r.target,"terminal":r.result.is_some(),"stream":r.stream.is_some(),"awaiting_handoff":r.stream.as_ref().is_some_and(|v|v.awaiting),"messages":r.stream.as_ref().map(|v|v.count)})).collect::<Vec<_>>()})
}

#[repr(C)]
#[derive(Default)]
pub struct FlexRpcEvent {
    pub request: u64,
    pub registration: u64,
    pub args: u64,
    pub kind: u32,
    pub length: u32,
}

fn boundary(f: impl FnOnce() -> R<()>) -> u32 {
    crate::abi::data_boundary(|| {
        let code = f().err().unwrap_or(0);
        if code != 0 && code != PENDING {
            crate::debug::event("rpc_error", "process:0".into(), code);
        }
        code
    })
}

/// The callback must be a process-lifetime trampoline; user is a numeric ID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_rpc_attach(
    context: u64,
    callback: usize,
    user: u64,
    dart: u32,
) -> u32 {
    boundary(|| {
        if callback == 0 || dart > 1 {
            return Err(CLOSED);
        }
        deadline_worker();
        crate::bootstrap::shared()
            .with_context(context, || {
                let mut s = lock();
                if s.contexts.contains_key(&context) {
                    return Err(1);
                }
                s.contexts.insert(
                    context,
                    Context {
                        signal: Signal {
                            callback,
                            user,
                            dart: dart == 1,
                            request: 0,
                        },
                        events: VecDeque::new(),
                        notified: false,
                    },
                );
                Ok(())
            })
            .ok_or(CLOSED)?
    })
}

/// Management/request operations; output is zeroed on entry. Data arguments are
/// borrowed for the duration of this function. Successful completion retains a
/// View internally; duplicate/late completion never takes foreign ownership.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_rpc(
    op: u32,
    a: u64,
    b: u64,
    c: u64,
    text: *const u8,
    length: u32,
    out: *mut u64,
) -> u32 {
    boundary(|| {
        if out.is_null() {
            return Err(1);
        }
        unsafe {
            *out = 0;
        }
        if length as usize > crate::resources::current().call.method_bytes
            || (length > 0 && text.is_null())
        {
            return Err(1);
        }
        let bytes = if length == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(text, length as usize) }
        };
        let mut signals = Vec::new();
        let mut s = lock();
        let value = match op {
            1 => {
                if b > 1 {
                    return Err(1);
                }
                // prepare registration; handler is installed before publication
                if !s.contexts.contains_key(&a) {
                    return Err(CLOSED);
                }
                if s.registrations.len()
                    + s.retired.len()
                    + s.contexts
                        .values()
                        .map(|c| c.events.iter().filter(|e| e.kind == 3).count())
                        .sum::<usize>()
                    >= s.limits.registrations
                {
                    return Err(13);
                }
                let owned = s.registrations.values().filter(|r| r.context == a).count()
                    + s.retired.values().filter(|c| **c == a).count()
                    + s.contexts
                        .get(&a)
                        .map_or(0, |c| c.events.iter().filter(|e| e.kind == 3).count());
                if owned >= s.limits.context_registrations {
                    return Err(13);
                }
                let token = id(&mut s)?;
                s.registrations.insert(
                    token,
                    Registration {
                        streaming: b == 1,
                        context: a,
                        endpoint: None,
                    },
                );
                token
            }
            2 => {
                // abandon unpublished registration
                if s.registrations
                    .get(&b)
                    .is_some_and(|r| r.context == a && r.endpoint.is_none())
                {
                    s.registrations.remove(&b);
                }
                0
            }
            3 => {
                s.connections.remove(&a);
                0
            }
            4 | 11 => {
                // prepare request before foreign completion can run
                if !s.contexts.contains_key(&a) {
                    return Err(CLOSED);
                }
                let conn = s
                    .connections
                    .get(&b)
                    .filter(|r| r.context == a)
                    .ok_or(GONE)?;
                let registration = conn.registration;
                if conn.gone {
                    return Err(GONE);
                }
                let remote = conn
                    .remote
                    .as_ref()
                    .map(|(peer, endpoint)| RemoteRequest::Outgoing {
                        peer: *peer,
                        endpoint: endpoint.clone(),
                        wire: 0,
                    });
                let target = if let Some((peer, _)) = &conn.remote {
                    #[cfg(all(unix, not(target_os = "ios")))]
                    if !remote::alive(*peer) {
                        return Err(UNAVAILABLE);
                    }
                    #[cfg(target_os = "ios")]
                    let _ = peer;
                    0
                } else {
                    s.registrations
                        .get(&registration)
                        .and_then(|r| r.endpoint.as_ref().map(|_| r.context))
                        .ok_or(GONE)?
                };
                #[cfg(all(unix, not(target_os = "ios")))]
                if let Some((peer, _)) = &conn.remote
                    && session_full(&s, *peer)
                {
                    return Err(13);
                }
                if target != 0
                    && s.registrations
                        .get(&registration)
                        .is_some_and(|r| r.streaming != (op == 11))
                {
                    return Err(MODE_MISMATCH);
                }
                if request_full(&s, a, target) {
                    return Err(13);
                }
                let args = data::view(c).map_err(|e| e as u32)?;
                if args.node.ty != FlexType::Map {
                    return Err(22);
                }
                let token = id(&mut s)?;
                s.requests.insert(
                    token,
                    Request {
                        stream: (op == 11).then(StreamState::default),
                        created_us: crate::debug::now(),
                        caller: a,
                        target,
                        registration,
                        args: Some(args),
                        method: String::new(),
                        started: false,
                        deadline: None,
                        result: None,
                        error_details: None,
                        remote,
                    },
                );
                token
            }
            5 | 13 => {
                // start; publishing happens only after caller installs waiter
                let method = std::str::from_utf8(bytes).map_err(|_| 25u32)?;
                if method.is_empty()
                    || method.contains('\0')
                    || b > crate::resources::current().call.timeout_ms as u64
                {
                    return Err(1);
                }
                #[cfg(all(unix, not(target_os = "ios")))]
                let wire = id(&mut s)?;
                if op == 13
                    && s.requests
                        .get(&a)
                        .is_some_and(|r| r.deadline.is_some_and(|d| d <= Instant::now()))
                {
                    finish(&mut s, a, Err(DEADLINE), &mut signals);
                }
                let r = s.requests.get_mut(&a).ok_or(CLOSED)?;
                if (op == 13) != r.stream.is_some() {
                    return Err(MODE_MISMATCH);
                }
                if op == 13 && !r.stream.as_ref().unwrap().configured {
                    return Err(PENDING);
                }
                let asynchronous = matches!(r.remote, Some(RemoteRequest::Outgoing { .. }));
                if r.started {
                    return Err(1);
                }
                if r.result.is_none() {
                    r.started = true;
                    if op == 5 {
                        r.method = method.into();
                        r.deadline = if b == 0 {
                            None
                        } else {
                            Some(Instant::now() + Duration::from_millis(b))
                        };
                    }
                    let target = r.target;
                    let reg = r.registration;
                    #[cfg(all(unix, not(target_os = "ios")))]
                    let submitted =
                        if let Some(RemoteRequest::Outgoing { peer, endpoint, .. }) =
                            r.remote.clone()
                        {
                            let wire = if op == 13 {
                                match r.remote {
                                    Some(RemoteRequest::Outgoing { wire, .. }) => wire,
                                    _ => unreachable!(),
                                }
                            } else {
                                wire
                            };
                            r.remote = Some(RemoteRequest::Outgoing {
                                peer,
                                endpoint: endpoint.clone(),
                                wire,
                            });
                            let frame = if op == 13 {
                                Ok(Frame::control(remote::STREAM_START, wire, 0))
                            } else {
                                crate::data::inline(r.args.as_ref().ok_or(CLOSED)?)
                                    .map_err(|e| e as u32)
                                    .and_then(|body| {
                                        Frame::payload(
                                            remote::REQUEST,
                                            wire,
                                            b,
                                            serde_json::to_vec(&(endpoint, method)).unwrap(),
                                            body,
                                        )
                                    })
                            };
                            let result = frame.and_then(|f| {
                                f.attribute(a, r.caller, peer);
                                remote::send(peer, f)
                            });
                            r.args = None;
                            if let Err(code) = result {
                                finish(&mut s, a, Err(code), &mut signals);
                            }
                            true
                        } else {
                            false
                        };
                    #[cfg(not(all(unix, not(target_os = "ios"))))]
                    let submitted = false;
                    if submitted {
                    } else if s.registrations.contains_key(&reg) {
                        queue(
                            &mut s,
                            target,
                            Event {
                                kind: if op == 13 { 4 } else { 1 },
                                request: a,
                            },
                            &mut signals,
                        );
                    } else {
                        finish(&mut s, a, Err(GONE), &mut signals);
                    }
                } else {
                    // The peer may have died, or cancellation may have fired,
                    // between prepare and waiter installation. Deliver only now.
                    r.started = true;
                    let caller = r.caller;
                    queue(
                        &mut s,
                        caller,
                        Event {
                            kind: 2,
                            request: a,
                        },
                        &mut signals,
                    );
                }
                u64::from(asynchronous)
            }
            6 => {
                // take once, transfer a distinct data token
                let r = s.requests.get(&a).ok_or(CLOSED)?;
                if r.result.is_none() {
                    return Err(PENDING);
                }
                let r = s.requests.remove(&a).unwrap();
                for ctx in [r.caller, r.target] {
                    if let Some(c) = s.contexts.get_mut(&ctx) {
                        c.events.retain(|e| e.request != a || e.kind == 7);
                    }
                }
                match r.result.unwrap() {
                    Ok(view) => {
                        if r.stream.is_some() {
                            0
                        } else {
                            data::publish_owned(view, r.caller, a).map_err(|e| e as u32)?
                        }
                    }
                    Err(code) => {
                        // Even failure transfers an optional owned details token. No
                        // token is retained if publication fails under resource pressure.
                        if let Some(view) = r.error_details {
                            unsafe {
                                *out = data::publish_owned(view, r.caller, a).unwrap_or(0);
                            }
                        }
                        return Err(code);
                    }
                }
            }
            7 => {
                // complete: late results are borrowed and ignored
                if s.requests.get(&a).is_some_and(|r| r.result.is_none()) {
                    let details = if b != 0 && c != 0 {
                        let view = data::view(c).map_err(|e| e as u32)?;
                        error_details(&view)?;
                        Some(view)
                    } else {
                        None
                    };
                    let result = if b == 0 {
                        let v = data::view(c).map_err(|e| e as u32)?;
                        if v.node.ty != FlexType::Map {
                            return Err(22);
                        }
                        Ok(v)
                    } else {
                        Err(u32::try_from(b)
                            .ok()
                            .filter(|c| *c != 0 && *c != PENDING)
                            .unwrap_or(FAILURE))
                    };
                    finish_detailed(&mut s, a, result, details, &mut signals);
                }
                0
            }
            12 => {
                configure_stream(&mut s, a, b, bytes, &mut signals)?;
                0
            }
            14 => {
                stream_send(&mut s, a, c, &mut signals)?;
                0
            }
            15 => {
                stream_accept(&mut s, a, &mut signals)?;
                0
            }
            16 => {
                let r = s.requests.get(&a).ok_or(STREAM_CLOSED)?;
                if r.result.is_some() {
                    return Err(STREAM_CLOSED);
                }
                if r.stream.as_ref().ok_or(MODE_MISMATCH)?.awaiting {
                    return Err(PENDING);
                }
                0
            }
            17 => {
                if let Some(r) = s.requests.get(&a) {
                    if r.stream.is_none() {
                        return Err(MODE_MISMATCH);
                    }
                    let empty = crate::data::build_map(Default::default(), |_| Ok(()))
                        .map_err(|e| e as u32)?
                        .0;
                    finish(&mut s, a, Ok(empty), &mut signals);
                }
                0
            }
            8 => {
                finish(&mut s, a, Err(CANCELED), &mut signals);
                0
            }
            10 => {
                if let Some(r) = s.requests.get_mut(&a) {
                    r.args = None;
                }
                0
            }
            9 => {
                if !s.requests.get(&a).is_some_and(|r| r.result.is_none()) {
                    return Err(CANCELED);
                }
                0
            }
            _ => return Err(1),
        };
        unsafe {
            *out = value;
        }
        retire_ready(&mut s, &mut signals);
        drop(s);
        core().changed.notify_one();
        send(signals);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_rpc_event(
    context: u64,
    request: u64,
    out: *mut FlexRpcEvent,
    method: *mut u8,
    capacity: u64,
) -> u32 {
    if capacity > isize::MAX as u64 || (capacity != 0 && method.is_null()) {
        return 1;
    }
    unsafe { event_inner(context, request, out, method, capacity as usize) }
}

unsafe fn event_inner(
    context: u64,
    request: u64,
    out: *mut FlexRpcEvent,
    method: *mut u8,
    capacity: usize,
) -> u32 {
    boundary(|| {
        if out.is_null() {
            return Err(1);
        }
        unsafe {
            *out = FlexRpcEvent::default();
        }
        let mut s = lock();
        let mut signals = Vec::new();
        let event = loop {
            let ctx = s.contexts.get_mut(&context).ok_or(CLOSED)?;
            let next = if request == 0 {
                ctx.events.pop_front()
            } else {
                ctx.events
                    .iter()
                    .position(|e| e.request == request)
                    .and_then(|i| ctx.events.remove(i))
            };
            let Some(e) = next else {
                ctx.notified = false;
                break FlexRpcEvent::default();
            };
            if matches!(e.kind, 6 | 7) {
                if e.kind == 7 {
                    s.stops.remove(&e.request);
                }
                break FlexRpcEvent {
                    request: e.request,
                    kind: e.kind,
                    ..Default::default()
                };
            }
            if e.kind == 3 {
                break FlexRpcEvent {
                    kind: 3,
                    registration: e.request,
                    ..Default::default()
                };
            }
            let Some(r) = s.requests.get(&e.request) else {
                continue;
            };
            if matches!(e.kind, 1 | 4 | 5 | 8) && r.result.is_some() {
                continue;
            }
            let mut event = FlexRpcEvent {
                request: e.request,
                kind: e.kind,
                ..Default::default()
            };
            if e.kind == 5 {
                let view = s
                    .requests
                    .get_mut(&e.request)
                    .and_then(|r| r.stream.as_mut())
                    .and_then(|v| v.pending.take());
                let Some(view) = view else {
                    continue;
                };
                match data::publish_owned(view, context, e.request) {
                    Ok(token) => event.args = token,
                    Err(code) => {
                        finish(&mut s, e.request, Err(code as u32), &mut signals);
                        continue;
                    }
                }
            }
            if matches!(e.kind, 1 | 4) {
                let r = s.requests.get(&e.request).ok_or(CLOSED)?;
                event.registration = r.registration;
                event.length = r.method.len() as u32;
                if r.method.len() > capacity {
                    finish(&mut s, e.request, Err(13), &mut signals);
                    continue;
                }
                unsafe {
                    std::ptr::copy_nonoverlapping(r.method.as_ptr(), method, r.method.len());
                }
                match data::publish_owned(
                    r.args.as_ref().ok_or(CLOSED)?.clone(),
                    context,
                    e.request,
                ) {
                    Ok(token) => event.args = token,
                    Err(code) => {
                        finish(&mut s, e.request, Err(code as u32), &mut signals);
                        continue;
                    }
                }
            }
            break event;
        };
        unsafe {
            *out = event;
        }
        retire_ready(&mut s, &mut signals);
        drop(s);
        send(signals);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn flex_rpc_connection_finalizer(pointer: *mut std::ffi::c_void) {
    let mut out = 0;
    let _ = unsafe {
        flex_rpc(
            3,
            pointer as usize as u64,
            0,
            0,
            std::ptr::null(),
            0,
            &mut out,
        )
    };
}

#[cfg(all(unix, not(target_os = "ios")))]
fn defer_terminate(peer: u64) {
    // Never reenter the RPC mutex from a queue-failure path.
    remote::interrupt(peer);
}

#[cfg(all(unix, not(target_os = "ios")))]
pub(crate) fn initialize_remote(config: &crate::bootstrap::Config, instance: [u8; 16]) -> R<()> {
    remote::initialize(config, instance)
}

pub(crate) fn route(instance: [u8; 16]) -> crate::registry::RpcRoute {
    #[cfg(all(unix, not(target_os = "ios")))]
    {
        remote::route(instance)
    }
    #[cfg(not(all(unix, not(target_os = "ios"))))]
    {
        crate::registry::RpcRoute {
            instance,
            address: "local".into(),
            secret: [0; 32],
        }
    }
}

pub(crate) fn shutdown_remote() {
    #[cfg(all(unix, not(target_os = "ios")))]
    remote::shutdown();
}

pub(crate) fn lookup_remote(
    context: u64,
    endpoint: &str,
    route: &crate::registry::RpcRoute,
) -> R<u64> {
    #[cfg(all(unix, not(target_os = "ios")))]
    {
        let peer = remote::prepare(route)?;
        let mut s = lock();
        if !s.contexts.contains_key(&context) {
            return Err(CLOSED);
        }
        if connection_full(&s, context) {
            return Err(13);
        }
        let token = id(&mut s)?;
        s.connections.insert(
            token,
            Connection {
                context,
                registration: 0,
                remote: Some((peer, endpoint.into())),
                gone: false,
            },
        );
        Ok(token)
    }
    #[cfg(not(all(unix, not(target_os = "ios"))))]
    {
        let _ = (context, endpoint, route);
        Err(UNAVAILABLE)
    }
}

#[cfg(all(unix, not(target_os = "ios")))]
fn peer_lost(peer: u64) {
    crate::debug::event("peer_lost", crate::debug::id("link", peer), UNAVAILABLE);
    let mut s = lock();
    let mut signals = Vec::new();
    let ids:Vec<_>=s.requests.iter().filter(|(_,r)|matches!(r.remote,Some(RemoteRequest::Outgoing{peer:p,..}|RemoteRequest::Incoming{peer:p,..}) if p==peer)).map(|(id,_)|*id).collect();
    for id in ids {
        if s.requests
            .get(&id)
            .is_some_and(|r| matches!(r.remote, Some(RemoteRequest::Incoming { .. })))
        {
            if let Some(r) = s.requests.remove(&id) {
                if let Some(RemoteRequest::Incoming { wire, .. }) = r.remote {
                    s.incoming.remove(&(peer, wire));
                }
                if r.stream.is_some() && r.started && r.args.is_none() {
                    s.stops.insert(id, r.target);
                    queue(
                        &mut s,
                        r.target,
                        Event {
                            kind: 7,
                            request: id,
                        },
                        &mut signals,
                    );
                }
            }
            for c in s.contexts.values_mut() {
                c.events
                    .retain(|e| matches!(e.kind, 3 | 7) || e.request != id);
            }
        } else {
            let code = if s.requests.get(&id).is_some_and(|r| r.started) {
                OUTCOME_UNKNOWN
            } else {
                UNAVAILABLE
            };
            finish(&mut s, id, Err(code), &mut signals);
        }
    }
    retire_ready(&mut s, &mut signals);
    drop(s);
    send(signals);
}

#[cfg(all(unix, not(target_os = "ios")))]
fn reject_outgoing(peer: u64, wire: u64, code: u32) {
    let mut s = lock();
    let mut signals = Vec::new();
    let id=s.requests.iter().find(|(_,r)|matches!(r.remote,Some(RemoteRequest::Outgoing{peer:p,wire:w,..}) if p==peer && w==wire)).map(|(id,_)|*id);
    if let Some(id) = id {
        finish(&mut s, id, Err(code), &mut signals);
    }
    drop(s);
    send(signals);
}

#[cfg(all(unix, not(target_os = "ios")))]
fn reject_incoming_stream(peer: u64, wire: u64, code: u32) {
    let mut s = lock();
    let mut signals = Vec::new();
    if let Some(token) = s.incoming.get(&(peer, wire)).copied() {
        finish(&mut s, token, Err(code), &mut signals);
    }
    retire_ready(&mut s, &mut signals);
    drop(s);
    send(signals);
}

#[cfg(all(unix, not(target_os = "ios")))]
fn receive(peer: u64, f: Frame) -> R<Vec<Signal>> {
    let mut signals = Vec::new();
    if matches!(f.kind, remote::REQUEST | remote::STREAM_OPEN) {
        let streaming = f.kind == remote::STREAM_OPEN;
        let (endpoint, method): (String, String) =
            serde_json::from_slice(&f.meta).map_err(|_| 9u32)?;
        if f.id == 0
            || method.is_empty()
            || method.len() > crate::resources::current().call.method_bytes
            || method.contains('\0')
            || f.aux > crate::resources::current().call.timeout_ms as u64
        {
            return Err(9);
        }
        let (wire, timeout) = (f.id, f.aux);
        let args = f.into_view()?;
        args.expect(FlexType::Map).map_err(|e| e as u32)?;
        let mut s = lock();
        if !remote::alive(peer) {
            return Ok(signals);
        }
        if s.incoming.contains_key(&(peer, wire)) {
            return Err(9);
        }
        let reg = s.endpoints.get(&endpoint).copied();
        let target = reg
            .and_then(|n| s.registrations.get(&n))
            .map_or(0, |r| r.context);
        let failure = if reg.is_none() {
            Some(GONE)
        } else if reg
            .and_then(|n| s.registrations.get(&n))
            .is_some_and(|r| r.streaming != streaming)
        {
            Some(MODE_MISMATCH)
        } else if request_full(&s, 0, target) || session_full(&s, peer) {
            Some(13)
        } else {
            None
        };
        if let Some(code) = failure {
            drop(s);
            remote::send(peer, Frame::control(remote::ERROR, wire, code as u64))?;
            return Ok(signals);
        }
        let registration = reg.unwrap();
        let target = s.registrations.get(&registration).ok_or(GONE)?.context;
        let token = id(&mut s)?;
        if let Some(ticket) = args.owner.storage.ticket() {
            crate::memory::attribute(ticket, token, target, peer);
        }
        s.requests.insert(
            token,
            Request {
                stream: streaming.then(|| StreamState {
                    configured: true,
                    ..Default::default()
                }),
                created_us: crate::debug::now(),
                caller: 0,
                target,
                registration,
                args: Some(args),
                method,
                started: !streaming,
                deadline: (timeout != 0).then(|| Instant::now() + Duration::from_millis(timeout)),
                result: None,
                error_details: None,
                remote: Some(RemoteRequest::Incoming { peer, wire }),
            },
        );
        s.incoming.insert((peer, wire), token);
        if streaming {
            remote::send(peer, Frame::control(remote::STREAM_READY, wire, 0))?;
        } else {
            queue(
                &mut s,
                target,
                Event {
                    kind: 1,
                    request: token,
                },
                &mut signals,
            );
        }
        drop(s);
        core().changed.notify_one();
        return Ok(signals);
    }
    let mut s = lock();
    match f.kind {
        remote::STREAM_READY
        | remote::STREAM_DATA
        | remote::STREAM_ACCEPTED
        | remote::STREAM_START
        | remote::STREAM_END => {
            receive_stream(&mut s, peer, f, &mut signals)?;
        }
        remote::RESPONSE | remote::ERROR => {
            if f.id == 0 || !f.meta.is_empty() {
                return Err(9);
            }
            let token=s.requests.iter().find(|(_,r)|matches!(r.remote,Some(RemoteRequest::Outgoing{peer:p,wire,..}) if p==peer && wire==f.id)).map(|(id,_)|*id);
            if let Some(token) = token {
                let r = s.requests.get(&token).unwrap();
                if r.result.is_none() {
                    let mut details = None;
                    let result = if f.kind == remote::RESPONSE {
                        if f.aux != 0 {
                            return Err(9);
                        }
                        let v = f.into_view()?;
                        v.expect(FlexType::Map).map_err(|e| e as u32)?;
                        if let Some(ticket) = v.owner.storage.ticket() {
                            crate::memory::attribute(ticket, token, r.caller, peer);
                        }
                        Ok(v)
                    } else {
                        if f.aux == 0 || f.aux == PENDING as u64 || f.aux > u32::MAX as u64 {
                            return Err(9);
                        }
                        let code = f.aux as u32;
                        if !f.body.is_empty() {
                            let view = f.into_view()?;
                            error_details(&view)?;
                            if let Some(ticket) = view.owner.storage.ticket() {
                                crate::memory::attribute(ticket, token, r.caller, peer);
                            }
                            details = Some(view);
                        }
                        Err(code)
                    };
                    if matches!(&result, Err(GONE))
                        && let Some(RemoteRequest::Outgoing { endpoint, .. }) = &r.remote
                    {
                        let endpoint = endpoint.clone();
                        for c in s.connections.values_mut() {
                            if c.remote
                                .as_ref()
                                .is_some_and(|(p, e)| *p == peer && *e == endpoint)
                            {
                                c.gone = true;
                            }
                        }
                    }
                    finish_detailed(&mut s, token, result, details, &mut signals);
                }
            }
        }
        remote::CANCEL => {
            if f.id == 0 || f.aux != 0 || !f.meta.is_empty() || !f.body.is_empty() {
                return Err(9);
            }
            if let Some(token) = s.incoming.get(&(peer, f.id)).copied() {
                finish(&mut s, token, Err(CANCELED), &mut signals);
            }
        }
        remote::ENDPOINT_GONE => {
            if f.id != 0 || f.aux != 0 || !f.body.is_empty() {
                return Err(9);
            }
            let endpoint = std::str::from_utf8(&f.meta).map_err(|_| 9u32)?;
            for conn in s.connections.values_mut() {
                if conn
                    .remote
                    .as_ref()
                    .is_some_and(|(p, e)| *p == peer && e == endpoint)
                {
                    conn.gone = true;
                }
            }
        }
        _ => return Err(9),
    }
    retire_ready(&mut s, &mut signals);
    drop(s);
    Ok(signals)
}

pub(crate) fn catalog(out: &mut crate::debug::Collector) {
    use crate::debug::{edge, id, record};
    {
        let s = lock();
        for (n, c) in &s.contexts {
            out.push(record(id("dispatch",*n),"dispatch","attached",json!({"queued":c.events.len(),"queue_capacity":5*s.limits.requests+s.limits.registrations,"request_limit":s.limits.context_requests,"connection_limit":s.limits.context_connections}),vec![edge("belongsTo",id("context",*n))]));
            for event in c.events.iter().filter(|e| e.kind == 3) {
                out.push(record(
                    id("registration", event.request),
                    "registration",
                    "retirement_notification_pending",
                    json!({}),
                    vec![edge("belongsTo", id("context", *n))],
                ));
            }
        }
        for (n, r) in &s.registrations {
            out.push(record(
                id("registration", *n),
                "registration",
                if r.endpoint.is_some() {
                    "published"
                } else {
                    "preparing"
                },
                json!({}),
                vec![edge("belongsTo", id("context", r.context))],
            ));
        }
        for (n, c) in &s.retired {
            out.push(record(
                id("registration", *n),
                "registration",
                "retiring_handler_acquisition",
                json!({}),
                vec![edge("belongsTo", id("context", *c))],
            ));
        }
        for (n, c) in &s.connections {
            let mut links = vec![edge("belongsTo", id("context", c.context))];
            if let Some((peer, _)) = &c.remote {
                links.push(edge("managedBy", id("link", *peer)));
            } else {
                links.push(edge("belongsTo", id("registration", c.registration)));
            }
            out.push(record(
                id("connection", *n),
                "connection",
                if c.gone { "endpoint_gone" } else { "bound" },
                json!({}),
                links,
            ));
        }
        for (request, target) in &s.stops {
            out.push(record(
                id("stream-stop", *request),
                "stream",
                "stopping_producer",
                json!({}),
                vec![edge("belongsTo", id("context", *target))],
            ));
        }
        for (n, r) in &s.requests {
            let mut links = vec![];
            for c in [r.caller, r.target].into_iter().filter(|c| *c != 0) {
                links.push(edge("createdBy", id("context", c)));
            }
            if r.registration != 0 {
                links.push(edge("belongsTo", id("registration", r.registration)));
            }
            if let Some(v) = &r.args {
                links.push(edge("holds", id("owner", v.owner.id)));
            }
            if let Some(v) = r.stream.as_ref().and_then(|stream| stream.pending.as_ref()) {
                links.push(edge("holds", id("owner", v.owner.id)));
            }
            if let Some(v) = &r.error_details {
                links.push(edge("holds", id("owner", v.owner.id)));
            }
            if let Some(Ok(v)) = &r.result {
                links.push(edge("holds", id("owner", v.owner.id)));
            }
            if let Some(
                RemoteRequest::Incoming { peer, .. } | RemoteRequest::Outgoing { peer, .. },
            ) = &r.remote
            {
                links.push(edge("managedBy", id("link", *peer)));
            }
            out.push(record(id("request",*n),"request",if r.result.is_some(){"terminal_await_take"}else if r.started{"running"}else{"prepared"},json!({"created_us":r.created_us,"age_us":crate::debug::now().saturating_sub(r.created_us),"deadline_remaining_us":r.deadline.map(|d|d.saturating_duration_since(Instant::now()).as_micros().min(u64::MAX as u128) as u64),"error":r.result.as_ref().and_then(|r|r.as_ref().err()),"args_acquired":r.started&&r.args.is_none(),"stream":r.stream.is_some(),"awaiting_handoff":r.stream.as_ref().is_some_and(|v|v.awaiting),"messages":r.stream.as_ref().map(|v|v.count)}),links));
        }
    }
    #[cfg(all(unix, not(target_os = "ios")))]
    remote::catalog(out);
}

#[cfg(all(unix, not(target_os = "ios")))]
pub(crate) fn debug_peers(query: &crate::debug::Query) -> R<(Vec<Value>, Vec<Value>)> {
    remote::debug_peers(query)
}

#[cfg(test)]
mod error_tests {
    use super::*;

    fn details(message: &str, stack: &str) -> View {
        crate::data::build_map(Default::default(), |m| {
            m.put_string("message", message)?;
            m.put_string("stackTrace", stack)
        })
        .unwrap()
        .0
    }

    fn state(deadline: Option<Instant>) -> State {
        let mut s = State::default();
        s.requests.insert(
            1,
            Request {
                stream: None,
                created_us: 0,
                caller: 0,
                target: 0,
                registration: 0,
                args: None,
                method: String::new(),
                started: false,
                deadline,
                result: None,
                error_details: None,
                remote: None,
            },
        );
        s
    }

    #[test]
    fn error_envelope_validates_schema_and_text_quotas() {
        assert_eq!(
            error_details(&details("reason 中文😀\0", "handler:42")),
            Ok(())
        );
        let policy = crate::resources::current();
        assert_eq!(
            error_details(&details(&"x".repeat(policy.call.error_message_bytes), "")),
            Ok(())
        );
        assert_eq!(
            error_details(&details(
                &"x".repeat(policy.call.error_message_bytes + 1),
                ""
            )),
            Err(13)
        );
        assert_eq!(
            error_details(&details("", &"x".repeat(policy.call.error_stack_bytes + 1))),
            Err(13)
        );
        let wrong = crate::data::build_map(Default::default(), |m| {
            m.put_int64("message", 1)?;
            m.put_string("stackTrace", "")
        })
        .unwrap();
        assert_eq!(error_details(&wrong.0), Err(22));
        let missing =
            crate::data::build_map(Default::default(), |m| m.put_string("message", "")).unwrap();
        assert_eq!(error_details(&missing.0), Err(20));
        let extra = crate::data::build_map(Default::default(), |m| {
            m.put_string("message", "")?;
            m.put_string("stackTrace", "")?;
            m.put_string("extra", "")
        })
        .unwrap();
        assert_eq!(error_details(&extra.0), Err(20));
    }

    #[test]
    fn deadline_cancellation_and_late_errors_do_not_replace_winning_result() {
        let mut signals = vec![];
        let mut s = state(None);
        finish_detailed(
            &mut s,
            1,
            Err(9001),
            Some(details("first", "origin:42")),
            &mut signals,
        );
        finish_detailed(
            &mut s,
            1,
            Err(9002),
            Some(details("late", "wrong")),
            &mut signals,
        );
        assert_eq!(
            s.requests[&1].result.as_ref().unwrap().as_ref().err(),
            Some(&9001)
        );
        let map = crate::data::FlexMap(s.requests[&1].error_details.clone().unwrap());
        assert_eq!(map.get_string("message").unwrap().as_str(), "first");
        let mut s = state(Some(Instant::now()));
        finish_detailed(
            &mut s,
            1,
            Err(9001),
            Some(details("late", "wrong")),
            &mut signals,
        );
        assert_eq!(
            s.requests[&1].result.as_ref().unwrap().as_ref().err(),
            Some(&DEADLINE)
        );
        assert!(s.requests[&1].error_details.is_none());
        let mut s = state(None);
        finish(&mut s, 1, Err(CANCELED), &mut signals);
        finish_detailed(
            &mut s,
            1,
            Err(9001),
            Some(details("late", "wrong")),
            &mut signals,
        );
        assert!(s.requests[&1].error_details.is_none());
    }

    #[test]
    fn detail_publication_exhaustion_still_returns_original_code() {
        const FLAG: &str = "FLEX_ERROR_PUBLICATION_TEST";
        if std::env::var_os(FLAG).is_none() {
            assert!(std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "rpc::error_tests::detail_publication_exhaustion_still_returns_original_code"])
                .env(FLAG, "1").status().unwrap().success());
            return;
        }
        let mut policy = crate::resources::Config::default();
        policy.data.handles = 1;
        policy.call.error_message_bytes = 7;
        policy.call.error_stack_bytes = 9;
        let _config = crate::resources::configure(&policy);
        assert_eq!(error_details(&details("1234567", "123456789")), Ok(()));
        assert_eq!(error_details(&details("12345678", "")), Err(13));
        assert_eq!(error_details(&details("", "1234567890")), Err(13));
        let occupied = data::publish(details("full", "table")).unwrap();
        let mut s = lock();
        s.requests.extend(state(None).requests);
        finish_detailed(
            &mut s,
            1,
            Err(9001),
            Some(details("reason", "origin")),
            &mut vec![],
        );
        drop(s);
        let mut out = u64::MAX;
        let code = unsafe { flex_rpc(6, 1, 0, 0, std::ptr::null(), 0, &mut out) };
        assert_eq!((code, out), (9001, 0));
        assert!(!lock().requests.contains_key(&1));
        data::flex_data_release(occupied);
    }
}
