//! Test-only small-buffer allocator experiment; never linked into the SDK.
//! Compare System, shared size buckets, and thread buckets with a shared fallback.
use flex_runtime::{
    bootstrap::shared,
    data::{self, abi::*, writer::*},
    rpc::*,
};
use serde_json::json;
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::RefCell,
    hint::black_box,
    ptr::null,
    sync::{
        Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
    time::Instant,
};

const CLASSES: usize = 5;
const LOCAL_SLOTS: usize = 16;
const SHARED_SLOTS: usize = 64;
static MODE: AtomicUsize = AtomicUsize::new(0);
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
static SERVER: AtomicU64 = AtomicU64::new(0);

struct Buckets<const N: usize> {
    pointers: [[usize; N]; CLASSES],
    lengths: [usize; CLASSES],
}

impl<const N: usize> Buckets<N> {
    const fn new() -> Self {
        Self {
            pointers: [[0; N]; CLASSES],
            lengths: [0; CLASSES],
        }
    }

    fn take(&mut self, class: usize) -> Option<*mut u8> {
        if self.lengths[class] == 0 {
            return None;
        }
        self.lengths[class] -= 1;
        Some(self.pointers[class][self.lengths[class]] as *mut u8)
    }

    fn put(&mut self, class: usize, p: *mut u8) -> bool {
        if self.lengths[class] == N {
            return false;
        }
        self.pointers[class][self.lengths[class]] = p as usize;
        self.lengths[class] += 1;
        true
    }
}

struct Local(Buckets<LOCAL_SLOTS>);

impl Drop for Local {
    fn drop(&mut self) {
        for class in 0..CLASSES {
            while let Some(p) = self.0.take(class) {
                // SAFETY: pointers retain their original exact size/alignment.
                unsafe { System.dealloc(p, Layout::from_size_align(256 << class, 1).unwrap()) };
            }
        }
    }
}

static CENTRAL: Mutex<Buckets<SHARED_SLOTS>> = Mutex::new(Buckets::new());
thread_local! { static LOCAL: RefCell<Local> = const { RefCell::new(Local(Buckets::new())) }; }

fn class(layout: Layout) -> Option<usize> {
    let n = layout.size();
    (layout.align() == 1 && (256..=4096).contains(&n) && n.is_power_of_two())
        .then(|| n.trailing_zeros() as usize - 8)
}

struct Experimental;

#[global_allocator]
static ALLOCATOR: Experimental = Experimental;

// This allocator intercepts only byte allocations in the tested size classes.
// Runtime ledger, ownership, validation and RPC logic are the production code.
unsafe impl GlobalAlloc for Experimental {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let mode = MODE.load(Relaxed);
        if let Some(c) = class(layout) {
            let cached = if mode == 2 {
                LOCAL
                    .try_with(|local| local.try_borrow_mut().ok()?.0.take(c))
                    .ok()
                    .flatten()
            } else {
                None
            };
            let cached = cached.or_else(|| {
                (mode != 0)
                    .then(|| CENTRAL.lock().unwrap().take(c))
                    .flatten()
            });
            if let Some(p) = cached {
                HITS.fetch_add(1, Relaxed);
                return p;
            }
            MISSES.fetch_add(1, Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { self.alloc(layout) };
        if !p.is_null() {
            unsafe { p.write_bytes(0, layout.size()) };
        }
        p
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        let mode = MODE.load(Relaxed);
        if mode != 0 {
            if let Some(c) = class(layout) {
                if mode == 2
                    && LOCAL
                        .try_with(|local| {
                            local
                                .try_borrow_mut()
                                .map(|mut local| local.0.put(c, p))
                                .unwrap_or(false)
                        })
                        .unwrap_or(false)
                {
                    return;
                }
                if CENTRAL.lock().unwrap().put(c, p) {
                    return;
                }
            }
        }
        unsafe { System.dealloc(p, layout) };
    }
}

fn op(op: u32, a: u64, b: u64, c: u64, text: &str) -> u64 {
    let mut out = 0;
    assert_eq!(
        unsafe { flex_rpc(op, a, b, c, text.as_ptr(), text.len() as u32, &mut out) },
        0
    );
    out
}

unsafe extern "C" fn notify(context: u64, request: u64) {
    if request == 0 || context != SERVER.load(Relaxed) {
        return;
    }
    let mut event = FlexRpcEvent::default();
    let mut method = [0u8; 32];
    assert_eq!(
        unsafe { flex_rpc_event(context, request, &mut event, method.as_mut_ptr(), 32) },
        0
    );
    if event.kind == 1 {
        op(7, event.request, 0, event.args, "");
        assert_eq!(flex_data_release(event.args), 0);
    }
}

fn writer(wire: &[u8], initial: usize, caller: u64, connection: u64) -> u64 {
    let mut out = FlexWriteBuffer::default();
    assert_eq!(
        unsafe {
            flex_writer_begin(
                1,
                shared().instance().as_ptr(),
                6,
                null(),
                initial as u64,
                &mut out,
            )
        },
        0
    );
    if wire.len() > out.capacity as usize {
        assert_eq!(
            unsafe { flex_writer_reserve(out.token, wire.len() as u64, out.metadata, &mut out) },
            0
        );
    }
    unsafe { std::ptr::copy_nonoverlapping(wire.as_ptr(), out.bytes, wire.len()) };
    let mut handle = 0;
    assert_eq!(
        unsafe { flex_writer_commit(out.token, wire.len() as u64, &mut handle) },
        0
    );
    if connection != 0 {
        let request = op(4, caller, connection, handle, "");
        op(5, request, 0, 0, "echo");
        let result = op(6, request, 0, 0, "");
        assert_eq!(flex_data_release(handle), 0);
        handle = result;
    }
    handle
}

fn measure(
    kind: &str,
    capacity: usize,
    wire: &[u8],
    threads: usize,
    caller: u64,
    connection: u64,
) -> serde_json::Value {
    let hits = HITS.load(Relaxed);
    let misses = MISSES.load(Relaxed);
    let operation = || {
        if kind == "allocate-zero" {
            let mut b = Vec::<u8>::with_capacity(capacity);
            unsafe {
                b.as_mut_ptr().write_bytes(0, capacity);
                b.set_len(capacity);
            }
            black_box(&mut b);
        } else {
            let h = writer(wire, capacity, caller, connection);
            // Check the published bytes before allowing the last hold to end.
            let mut info = FlexDataInfo::default();
            assert_eq!(unsafe { flex_data_info(h, &mut info) }, 0);
            assert_eq!(info.byte_length, wire.len() as u64);
            assert_eq!(
                unsafe { std::slice::from_raw_parts(info.bytes, wire.len()) },
                wire
            );
            assert_eq!(flex_data_release(h), 0);
        }
    };
    let barrier = std::sync::Barrier::new(threads);
    let times = std::thread::scope(|scope| {
        let barrier = &barrier;
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                let operation = &operation;
                scope.spawn(move || {
                    for _ in 0..200 {
                        operation();
                    }
                    barrier.wait();
                    let mut times = Vec::with_capacity(300);
                    for _ in 0..300 {
                        let start = Instant::now();
                        for _ in 0..32 {
                            operation();
                        }
                        times.push(start.elapsed().as_secs_f64() * 1e6 / 32.0);
                    }
                    times
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    let mut times = times;
    times.sort_by(f64::total_cmp);
    json!({"case":kind,"capacity":capacity,"wire_bytes":wire.len(),"threads":threads,
        "batch_operations":32,"batches":times.len(),"warmups_per_thread":200,
        "p50_us":times[times.len()/2],"p95_us":times[times.len()*95/100],"p99_us":times[times.len()*99/100],
        "cache_hits":HITS.load(Relaxed)-hits,"system_allocations":MISSES.load(Relaxed)-misses})
}

fn main() {
    let mode = std::env::args().nth(1).unwrap();
    let mode_id = match mode.as_str() {
        "system" => 0,
        "shared" => 1,
        "thread" => 2,
        _ => panic!("mode must be system/shared/thread"),
    };
    MODE.store(mode_id, Relaxed);
    shared().execute(1, 0, br#"{"backend":"local"}"#).unwrap();
    let server = shared().execute(2, 0, br#""cache.server""#).unwrap().handle;
    let caller = shared().execute(2, 0, br#""cache.caller""#).unwrap().handle;
    SERVER.store(server, Relaxed);
    assert_eq!(
        unsafe { flex_rpc_attach(server, notify as *const () as usize, server, 0) },
        0
    );
    assert_eq!(
        unsafe { flex_rpc_attach(caller, notify as *const () as usize, caller, 0) },
        0
    );
    let registration = op(1, server, 0, 0, "");
    shared()
        .execute(
            10,
            server,
            json!({"name":"cache.echo","registration":registration})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    let connection = shared()
        .execute(11, caller, br#""cache.echo""#)
        .unwrap()
        .handle;
    let fixture = data::build_map(Default::default(), |m| m.put_int64("n", 42)).unwrap();
    let churn = data::build_map(Default::default(), |m| m.put_int64("n", 99)).unwrap();
    let held = writer(fixture.wire_bytes(), 256, caller, 0);
    std::thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::sync_channel(32);
        scope.spawn(move || {
            for handle in rx {
                assert_eq!(flex_data_release(handle), 0);
            }
        });
        for _ in 0..1000 {
            tx.send(writer(churn.wire_bytes(), 256, caller, 0)).unwrap();
        }
    });
    let mut info = FlexDataInfo::default();
    assert_eq!(unsafe { flex_data_info(held, &mut info) }, 0);
    assert_eq!(
        unsafe { std::slice::from_raw_parts(info.bytes, info.byte_length as usize) },
        fixture.wire_bytes()
    );
    assert_eq!(flex_data_release(held), 0);
    // Aborted and failed-growth leases must remain safe with reused buffers.
    for _ in 0..100 {
        let mut lease = FlexWriteBuffer::default();
        assert_eq!(
            unsafe {
                flex_writer_begin(1, shared().instance().as_ptr(), 6, null(), 256, &mut lease)
            },
            0
        );
        assert!(
            unsafe { std::slice::from_raw_parts(lease.bytes, lease.capacity as usize) }
                .iter()
                .all(|b| *b == 0)
        );
        unsafe { lease.bytes.write_bytes(0xff, 256) };
        assert_eq!(
            unsafe {
                flex_writer_reserve(
                    lease.token,
                    u64::MAX,
                    lease.metadata,
                    &mut FlexWriteBuffer::default(),
                )
            },
            13
        );
        assert_eq!(flex_writer_abort(lease.token), 0);
    }
    let mut rows = Vec::new();
    for capacity in [256, 512, 1024, 2048, 4096] {
        let map = data::build_map(Default::default(), |m| {
            m.put_int64("n", 42)?;
            m.put_bytes("payload", &vec![37; capacity / 2])
        })
        .unwrap();
        let wire = map.wire_bytes();
        for threads in [1, 4] {
            for case in ["allocate-zero", "writer-commit", "writer-rpc"] {
                rows.push(measure(
                    case,
                    capacity,
                    wire,
                    threads,
                    caller,
                    if case == "writer-rpc" { connection } else { 0 },
                ));
            }
        }
    }
    assert_eq!(
        shared().execute(8, 0, b"").unwrap().data["data"]["handle_count"],
        0
    );
    op(3, caller, connection, 0, "");
    shared().execute(3, server, b"").unwrap();
    shared().execute(3, caller, b"").unwrap();
    shared().execute(17, 0, b"").unwrap();
    println!(
        "{}",
        json!({"mode":mode,"results":rows,"shared_cache_bound_bytes":SHARED_SLOTS * (256 + 512 + 1024 + 2048 + 4096),
        "per_thread_cache_bound_bytes":LOCAL_SLOTS * (256 + 512 + 1024 + 2048 + 4096),
        "scope":"Native production writer/RPC ABI with test-only byte allocator; source values already encoded; no Dart/JNI encoding or GC cost. Matching exact byte sizes only. Each sample averages 32 operations; quantiles are batch quantiles.",
        "local_blocks_per_class":LOCAL_SLOTS,"shared_blocks_per_class":SHARED_SLOTS})
    );
}
