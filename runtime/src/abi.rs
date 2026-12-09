//! Binding-only ABI. Synchronous commands must run on a binding worker.
use crate::registry::ErrorCode;
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
static FAILED: AtomicBool = AtomicBool::new(false);

pub(crate) fn mark_faulted() {
    FAILED.store(true, Ordering::Release);
}

pub(crate) fn data_boundary(f: impl FnOnce() -> u32) -> u32 {
    if FAILED.load(Ordering::Acquire) {
        return 16;
    }
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| {
        mark_faulted();
        16
    })
}

use std::sync::{Arc, Condvar, Mutex, OnceLock};

pub const VERSION: u32 = 1;

type CommandResult = (u32, u64, Vec<u8>);

pub fn error_code(code: ErrorCode) -> u32 {
    match code {
        ErrorCode::InvalidConfig => 1,
        ErrorCode::ConfigurationConflict => 2,
        ErrorCode::AddressInUse => 3,
        ErrorCode::AddressTooLong => 4,
        ErrorCode::PermissionDenied => 5,
        ErrorCode::RegistryUnavailable => 6,
        ErrorCode::AuthenticationFailed => 7,
        ErrorCode::ProtocolMismatch => 8,
        ErrorCode::MalformedMessage => 9,
        ErrorCode::DuplicateService => 10,
        ErrorCode::ServiceNotFound => 11,
        ErrorCode::EndpointGone => 12,
        ErrorCode::ResourceExhausted => 13,
        ErrorCode::DeadlineExceeded => 14,
        ErrorCode::ShuttingDown => 15,
        ErrorCode::Internal => 16,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flex_runtime_abi_version() -> u32 {
    VERSION
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_runtime_info(out: *mut u8) -> u32 {
    if out.is_null() {
        return 1;
    }
    data_boundary(|| {
        let instance = crate::bootstrap::shared().instance();
        unsafe {
            std::ptr::copy_nonoverlapping(instance.as_ptr(), out, 16);
        }
        0
    })
}

// Optional lifecycle task notifications. Result ownership is represented by an
// integer token, never a Rust pointer or callback stack address.
pub type Notify = unsafe extern "C" fn(u64, u64);

struct JobState {
    result: Option<CommandResult>,
    callback_done: bool,
}

struct Job {
    state: Mutex<JobState>,
    ready: Condvar,
}

fn jobs() -> &'static Mutex<BTreeMap<u64, Arc<Job>>> {
    static JOBS: OnceLock<Mutex<BTreeMap<u64, Arc<Job>>>> = OnceLock::new();
    JOBS.get_or_init(Mutex::default)
}

fn guard<T>(v: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    v.lock().unwrap_or_else(|e| e.into_inner())
}

thread_local! { #[allow(clippy::missing_const_for_thread_local)] static CALLBACK:std::cell::Cell<u64>=const { std::cell::Cell::new(0) }; }

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_task_submit(
    abi: u32,
    expected: *const u8,
    op: u32,
    handle: u64,
    data: *const u8,
    length: u64,
    notify: Option<Notify>,
    user: u64,
    out: *mut u64,
) -> u32 {
    if out.is_null() || expected.is_null() {
        return 1;
    }
    catch_unwind(AssertUnwindSafe(|| {
        if abi != VERSION {
            return 19;
        }
        let id: [u8; 16] = unsafe { std::slice::from_raw_parts(expected, 16) }
            .try_into()
            .unwrap();
        if id != crate::bootstrap::shared().instance() {
            return 19;
        }
        if length > isize::MAX as u64 || (length != 0 && data.is_null()) {
            return 1;
        }
        let bytes = if length == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(data, length as usize) }
        };
        let limit = match input_limit(op, bytes) {
            Ok(limit) => limit,
            Err((code, _, _)) => return code,
        };
        if bytes.len() > limit {
            return 13;
        }
        let bytes = bytes.to_vec();
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut table = guard(jobs());
        if table.len() >= crate::resources::current().bootstrap.tasks {
            return 13;
        }
        let token =
            match NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1)) {
                Ok(n) => n,
                Err(_) => return 13,
            };
        let job = Arc::new(Job {
            state: Mutex::new(JobState {
                result: None,
                callback_done: false,
            }),
            ready: Condvar::new(),
        });
        table.insert(token, job.clone());
        drop(table);
        unsafe { out.write(token) };
        let spawned = std::thread::Builder::new()
            .name("flex-bootstrap-task".into())
            .spawn(move || {
                let reply = run(id, op, handle, &bytes);
                guard(&job.state).result = Some(reply);
                // May notify before submit returns. Caller owns callback/user until
                // forget returns. No Core locks are held while foreign code runs.
                if let Some(callback) = notify {
                    CALLBACK.with(|v| v.set(token));
                    unsafe { callback(token, user) };
                    CALLBACK.with(|v| v.set(0));
                }
                guard(&job.state).callback_done = true;
                job.ready.notify_all();
            });
        if spawned.is_err() {
            guard(jobs()).remove(&token);
            return 16;
        }
        0
    }))
    .unwrap_or(16)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_task_take(token: u64, out: *mut FlexReply) -> u32 {
    if out.is_null() {
        return 1;
    }
    let job = match guard(jobs()).get(&token).cloned() {
        Some(j) => j,
        None => return 17,
    };
    let mut state = guard(&job.state);
    match state.result.take() {
        Some(reply) => unsafe { write_reply(out, reply) },
        None => 18,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flex_task_forget(token: u64) -> u32 {
    if CALLBACK.with(|v| v.get() == token) {
        return 1;
    }
    let job = match guard(jobs()).get(&token).cloned() {
        Some(j) => j,
        None => return 0,
    };
    let mut state = guard(&job.state);
    while !state.callback_done {
        state = job.ready.wait(state).unwrap_or_else(|e| e.into_inner());
    }
    drop(state);
    guard(jobs()).remove(&token);
    0
}

/// Internal NativeFinalizer hook. The pointer encodes a context integer; it is
/// never dereferenced and no foreign runtime callback is invoked.
#[unsafe(no_mangle)]
pub extern "C" fn flex_context_finalizer(token: *mut std::ffi::c_void) {
    let handle = token as usize as u64;
    let _ = data_boundary(
        || match crate::bootstrap::shared().execute(3, handle, b"null") {
            Ok(_) => 0,
            Err(error) => error_code(error.code),
        },
    );
}

/// Binding-owned reply. Return ownership with flex_reply_release after each command.
#[repr(C)]
#[derive(Default)]
pub struct FlexReply {
    pub code: u32,
    pub reserved: u32,
    pub handle: u64,
    pub data: *mut u8,
    pub length: u64,
}

fn input_limit(op: u32, bytes: &[u8]) -> Result<usize, CommandResult> {
    if op == 1 && bytes != b"null" {
        crate::bootstrap::parse_config(bytes)
            .map(|c| c.resources.bootstrap.input_bytes)
            .map_err(|e| (error_code(e.code), 0, e.message.into_bytes()))
    } else {
        Ok(crate::resources::current().bootstrap.input_bytes)
    }
}

fn boundary(f: impl FnOnce() -> CommandResult) -> CommandResult {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| {
        mark_faulted();
        (16, 0, b"internal bootstrap failure".to_vec())
    })
}

pub fn run(expected: [u8; 16], op: u32, handle: u64, bytes: &[u8]) -> CommandResult {
    boundary(|| {
        if FAILED.load(Ordering::Acquire) {
            return (16, 0, b"Core is faulted; restart the process".to_vec());
        }
        if expected != crate::bootstrap::shared().instance() {
            return (19, 0, b"Core instance mismatch".to_vec());
        }
        let limit = match input_limit(op, bytes) {
            Ok(limit) => limit,
            Err(reply) => return reply,
        };
        if bytes.len() > limit {
            return (13, 0, b"bootstrap input exceeds configured limit".to_vec());
        }
        match crate::bootstrap::shared().execute(op, handle, bytes) {
            Ok(reply) => {
                let data = serde_json::to_vec(&reply.data).expect("JSON serialization");
                if data.len() > crate::resources::current().bootstrap.result_bytes {
                    (13, 0, b"bootstrap result exceeds configured limit".to_vec())
                } else {
                    (0, reply.handle, data)
                }
            }
            Err(e) => (error_code(e.code), 0, e.message.into_bytes()),
        }
    })
}

unsafe fn write_reply(out: *mut FlexReply, reply: CommandResult) -> u32 {
    let (code, handle, bytes) = reply;
    let bytes = bytes.into_boxed_slice();
    let length = bytes.len() as u64;
    let data = Box::into_raw(bytes).cast::<u8>();
    unsafe {
        out.write(FlexReply {
            code,
            reserved: 0,
            handle,
            data,
            length,
        });
    }
    code
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_command(
    expected: *const u8,
    op: u32,
    handle: u64,
    input: *const u8,
    length: u64,
    out: *mut FlexReply,
) -> u32 {
    if out.is_null() {
        return 1;
    }
    let result = boundary(|| {
        if expected.is_null() || length > isize::MAX as u64 || (length != 0 && input.is_null()) {
            return (1, 0, b"invalid input".to_vec());
        }
        let id = unsafe { std::slice::from_raw_parts(expected, 16) }
            .try_into()
            .unwrap();
        let bytes = if length == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(input, length as usize) }
        };
        run(id, op, handle, bytes)
    });
    unsafe { write_reply(out, result) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_reply_release(reply: *mut FlexReply) {
    if reply.is_null() {
        return;
    }
    let r = unsafe { &mut *reply };
    if !r.data.is_null() {
        unsafe {
            drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                r.data,
                r.length as usize,
            )));
        }
    }
    *r = FlexReply::default();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caught_panic_faults_core_instead_of_continuing_with_partial_state() {
        assert_eq!(boundary(|| panic!("injected ABI failure")).0, 16);
        assert!(FAILED.load(Ordering::Acquire));
        assert_eq!(data_boundary(|| 0), 16);
        assert_eq!(run([0; 16], 8, 0, b"null").0, 16);
    }
}
