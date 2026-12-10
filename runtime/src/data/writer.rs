//! Binding storage lease. Encoding stays in the language; admission and
//! immutable ownership stay here. A lease is confined to its creating thread.
use super::{
    Error, FlexType, Result, abi,
    reader::{OwnedBytes, View},
};
use crate::memory::{self, Phase, Ticket};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    sync::{Mutex, OnceLock},
};

#[repr(C)]
#[derive(Default)]
pub struct FlexWriteBuffer {
    pub token: u64,
    pub bytes: *mut u8,
    pub capacity: u64,
    pub metadata: u64,
}

struct LeaseMeta {
    bytes: usize,
    metadata: usize,
    storage: u64,
    reservation: u64,
    thread: String,
}

fn catalog_table() -> &'static Mutex<BTreeMap<u64, LeaseMeta>> {
    static TABLE: OnceLock<Mutex<BTreeMap<u64, LeaseMeta>>> = OnceLock::new();
    TABLE.get_or_init(Mutex::default)
}

#[derive(Default)]
struct Registration(u64);

impl Drop for Registration {
    fn drop(&mut self) {
        if self.0 != 0 {
            catalog_table()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.0);
        }
    }
}

pub(crate) fn catalog(out: &mut crate::debug::Collector) {
    use crate::debug::{edge, id, record};
    for (token, m) in catalog_table()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
    {
        out.push(record(id("writer",*token),"writer","building",serde_json::json!({"capacity":m.bytes,"metadata_capacity":m.metadata,"thread":m.thread}),
            vec![edge("managedBy","process:0".into()),edge("holds",id("storage",m.storage)),edge("holds",id("storage",m.reservation))]));
    }
}

struct Writer {
    storage: OwnedBytes,
    metadata: Ticket,
    metadata_capacity: usize,
    metadata_limit: usize,
    limits: super::Limits,
    kind: FlexType,
    registration: Registration,
}

thread_local! {
    #[allow(clippy::missing_const_for_thread_local)]
    static WRITERS: RefCell<BTreeMap<u64, Writer>> = const { RefCell::new(BTreeMap::new()) };
}

impl Writer {
    fn reserve(&mut self, bytes: usize, metadata: usize) -> Result<()> {
        if bytes > self.limits.max_bytes || metadata > self.metadata_limit {
            return Err(Error::ResourceExhausted);
        }
        let previous = self.metadata_capacity;
        let result = (|| {
            if metadata > self.metadata_capacity {
                self.metadata
                    .resize(metadata)
                    .map_err(|_| Error::ResourceExhausted)?;
                self.metadata_capacity = metadata;
            }
            if bytes > self.storage.bytes.len() {
                let capacity = bytes
                    .max(self.storage.bytes.len().saturating_mul(2))
                    .min(self.limits.max_bytes);
                // Account both allocations while moving: no live foreign aliases may
                // be used during reserve. On any failure the original buffer survives.
                let mut next = Ticket::new(capacity, Phase::Building, 0)
                    .map_err(|_| Error::ResourceExhausted)?;
                let mut buffer = Vec::new();
                buffer
                    .try_reserve_exact(capacity)
                    .map_err(|_| Error::ResourceExhausted)?;
                next.resize(buffer.capacity())
                    .map_err(|_| Error::ResourceExhausted)?;
                // Vec::resize's size-optimized clone loop can initialize one
                // byte at a time. Initialize the admitted range in one memset.
                // SAFETY: reserve above provides capacity bytes; initialize all
                // of them before extending len or exposing the foreign pointer.
                unsafe {
                    std::ptr::write_bytes(buffer.as_mut_ptr(), 0, capacity);
                    buffer.set_len(capacity);
                }
                buffer[..self.storage.bytes.len()].copy_from_slice(&self.storage.bytes);
                self.storage = OwnedBytes {
                    bytes: buffer,
                    _capacity: next,
                };
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = self.metadata.resize(previous);
            self.metadata_capacity = previous;
        }
        result
    }

    fn info(&mut self, token: u64) -> FlexWriteBuffer {
        self.registration.0 = token;
        catalog_table()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                token,
                LeaseMeta {
                    bytes: self.storage.bytes.len(),
                    metadata: self.metadata_capacity,
                    storage: self.storage._capacity.id(),
                    reservation: self.metadata.id(),
                    thread: format!("{:?}", std::thread::current().id()),
                },
            );
        FlexWriteBuffer {
            token,
            bytes: self.storage.bytes.as_mut_ptr(),
            capacity: self.storage.bytes.len() as u64,
            metadata: self.metadata_capacity as u64,
        }
    }
}

unsafe fn output(ptr: *mut FlexWriteBuffer, f: impl FnOnce() -> Result<FlexWriteBuffer>) -> u32 {
    if ptr.is_null() {
        return 1;
    }
    unsafe {
        ptr.write(FlexWriteBuffer::default());
    }
    abi::status(|| {
        unsafe {
            ptr.write(f()?);
        }
        Ok(())
    })
}

/// Begin a thread-confined writer with a positive initial byte reservation.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_writer_begin(
    version: u32,
    expected: *const u8,
    kind: u32,
    limits: *const abi::FlexDataLimits,
    initial_capacity: u64,
    result: *mut FlexWriteBuffer,
) -> u32 {
    unsafe {
        output(result, || {
            if version != crate::abi::VERSION {
                return Err(Error::AbiMismatch);
            }
            if expected.is_null() {
                return Err(Error::InvalidData);
            }
            if std::slice::from_raw_parts(expected, 16) != crate::bootstrap::shared().instance() {
                return Err(Error::AbiMismatch);
            }
            let kind = match kind {
                6 => FlexType::Map,
                7 => FlexType::List,
                _ => return Err(Error::TypeMismatch),
            };
            let limits = abi::limits(limits)?;
            if initial_capacity == 0 {
                return Err(Error::InvalidData);
            }
            let initial_capacity =
                usize::try_from(initial_capacity).map_err(|_| Error::ResourceExhausted)?;
            if initial_capacity > limits.max_bytes {
                return Err(Error::ResourceExhausted);
            }
            WRITERS.with(|writers| {
                let mut writers = writers.borrow_mut();
                if writers.len() >= crate::resources::current().data.writers_per_thread {
                    return Err(Error::ResourceExhausted);
                }
                let mut writer = Writer {
                    storage: OwnedBytes {
                        bytes: Vec::new(),
                        _capacity: Ticket::new(0, Phase::Building, 0)
                            .map_err(|_| Error::ResourceExhausted)?,
                    },
                    metadata: memory::metadata(0).map_err(|_| Error::ResourceExhausted)?,
                    metadata_capacity: 0,
                    metadata_limit: crate::resources::current().data.metadata_bytes,
                    limits,
                    kind,
                    registration: Registration::default(),
                };
                let settings = crate::resources::current();
                writer.reserve(initial_capacity, settings.data.initial_metadata_bytes)?;
                let token = abi::token()?;
                let info = writer.info(token);
                writers.insert(token, writer);
                Ok(info)
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_writer_reserve(
    token: u64,
    bytes: u64,
    metadata: u64,
    result: *mut FlexWriteBuffer,
) -> u32 {
    unsafe {
        output(result, || {
            WRITERS.with(|writers| {
                let mut writers = writers.borrow_mut();
                let writer = writers.get_mut(&token).ok_or(Error::BuilderEnded)?;
                writer.reserve(
                    usize::try_from(bytes).map_err(|_| Error::ResourceExhausted)?,
                    usize::try_from(metadata).map_err(|_| Error::ResourceExhausted)?,
                )?;
                Ok(writer.info(token))
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_writer_commit(token: u64, length: u64, result: *mut u64) -> u32 {
    if result.is_null() {
        return 1;
    }
    unsafe {
        result.write(0);
    }
    abi::status(|| {
        // Commit consumes the lease on both success and failure. Retired tokens
        // are never recycled; old reserve/commit calls cannot reach a new owner.
        let mut writer = WRITERS
            .with(|w| w.borrow_mut().remove(&token))
            .ok_or(Error::BuilderEnded)?;
        let length = usize::try_from(length).map_err(|_| Error::ResourceExhausted)?;
        if length > writer.storage.bytes.len() {
            return Err(Error::InvalidData);
        }
        writer.storage.bytes.truncate(length);
        // Our language builders already enforce structure and resource budgets.
        // The process-wide validation policy applies equally to published and received data.
        writer.storage._capacity.phase(Phase::Active);
        let view = View::storage(Box::new(writer.storage), writer.limits)?;
        view.expect(writer.kind)?;
        let token = abi::publish(view)?;
        unsafe {
            result.write(token);
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn flex_writer_abort(token: u64) -> u32 {
    abi::status(|| {
        WRITERS
            .with(|w| w.borrow_mut().remove(&token))
            .ok_or(Error::BuilderEnded)?;
        Ok(())
    })
}
