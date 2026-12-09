//! Bounded, explicitly typed FlexBuffers writer. Builders are callback leases.
use super::{
    Error, FlexType, Limits, Result,
    reader::{FlexList, FlexMap},
    valid_key,
    wire::Budget,
};
use std::{
    cell::RefCell,
    collections::HashSet,
    rc::{Rc, Weak},
};

#[derive(Clone, Copy)]
struct Value {
    ty: u8,
    bits: u64,
    width: usize,
}

impl Value {
    fn int(x: i64) -> Self {
        Self {
            ty: 1,
            bits: x as u64,
            width: if i8::try_from(x).is_ok() {
                1
            } else if i16::try_from(x).is_ok() {
                2
            } else if i32::try_from(x).is_ok() {
                4
            } else {
                8
            },
        }
    }

    fn float(x: f64) -> Self {
        Self {
            ty: 3,
            bits: x.to_bits(),
            width: if !x.is_nan() && (x as f32 as f64).to_bits() == x.to_bits() {
                4
            } else {
                8
            },
        }
    }

    fn uint(x: usize) -> Self {
        Self {
            ty: 2,
            bits: x as u64,
            width: unsigned_width(x as u64),
        }
    }

    fn reference(self) -> bool {
        !matches!(self.ty, 0 | 1 | 2 | 3 | 26)
    }

    fn packed(self, parent: usize) -> u8 {
        (self.ty << 2)
            | if self.reference() {
                log_width(self.width)
            } else {
                log_width(parent)
            }
    }

    fn fits(self, slot: usize, w: usize) -> bool {
        if self.reference() {
            slot.checked_sub(self.bits as usize)
                .is_some_and(|x| unsigned_width(x as u64) <= w)
        } else {
            self.width <= w
        }
    }
}

fn unsigned_width(x: u64) -> usize {
    if x <= u8::MAX as u64 {
        1
    } else if x <= u16::MAX as u64 {
        2
    } else if x <= u32::MAX as u64 {
        4
    } else {
        8
    }
}

fn log_width(w: usize) -> u8 {
    w.trailing_zeros() as u8
}

#[derive(Clone, Copy)]
struct Key {
    at: usize,
    len: usize,
}

#[derive(Clone, Copy)]
struct Entry {
    key: Option<Key>,
    value: Value,
}

struct Frame {
    id: u64,
    ty: u8,
    entries: Vec<Entry>,
    keys: HashSet<String>,
}

struct Encoder {
    metadata: crate::memory::Ticket,
    metadata_used: usize,
    metadata_capacity: usize,
    policy: std::sync::Arc<crate::resources::Config>,
    bytes: Vec<u8>,
    capacity: crate::memory::Ticket,
    frames: Vec<Frame>,
    limits: Limits,
    budget: Budget,
    next: u64,
    error: Option<Error>,
}

impl Encoder {
    // Conservative per-entry/frame reservations cover descriptor Vec growth,
    // duplicate-key table buckets, and finish-time scratch; UTF-8 key storage
    // is charged separately. Reservation ends with this Encoder, not the View.
    fn metadata(&mut self, bytes: usize) -> Result<()> {
        let total = self
            .metadata_used
            .checked_add(bytes)
            .ok_or(Error::ResourceExhausted)?;
        let policy = &self.policy;
        if total > policy.data.metadata_bytes {
            return Err(Error::ResourceExhausted);
        }
        if total > self.metadata_capacity {
            let capacity = total
                .checked_next_power_of_two()
                .ok_or(Error::ResourceExhausted)?
                .max(policy.data.initial_metadata_bytes)
                .min(policy.data.metadata_bytes);
            self.metadata
                .resize(capacity)
                .map_err(|_| Error::ResourceExhausted)?;
            self.metadata_capacity = capacity;
        }
        self.metadata_used = total;
        Ok(())
    }

    fn lease(&self, id: u64) -> Result<()> {
        if let Some(e) = self.error {
            return Err(e);
        }
        match self.frames.last() {
            Some(f) if f.id == id => Ok(()),
            _ if self.frames.iter().any(|f| f.id == id) => Err(Error::BuilderScope),
            _ => Err(Error::BuilderEnded),
        }
    }

    fn grow(&mut self, n: usize) -> Result<()> {
        let end = self
            .bytes
            .len()
            .checked_add(n)
            .ok_or(Error::ResourceExhausted)?;
        if end > self.limits.max_bytes {
            return Err(Error::ResourceExhausted);
        }
        self.budget.charge(n)?;
        if end > self.bytes.capacity() {
            // Grow geometrically, but never reserve beyond the configured cap.
            let capacity = end
                .max(self.bytes.capacity().saturating_mul(2))
                .min(self.limits.max_bytes);
            self.capacity
                .resize(capacity)
                .map_err(|_| Error::ResourceExhausted)?;
            self.bytes
                .try_reserve_exact(capacity - self.bytes.len())
                .map_err(|_| Error::ResourceExhausted)?;
            self.capacity
                .resize(self.bytes.capacity())
                .map_err(|_| Error::ResourceExhausted)?;
        }
        Ok(())
    }

    fn append(&mut self, b: &[u8]) -> Result<()> {
        self.grow(b.len())?;
        self.bytes.extend_from_slice(b);
        Ok(())
    }

    fn raw(&mut self, x: u64, w: usize) -> Result<()> {
        self.append(&x.to_le_bytes()[..w])
    }

    fn align(&mut self, w: usize) -> Result<()> {
        let padding = (w - self.bytes.len() % w) % w;
        self.append(&[0; 8][..padding])
    }

    fn value(&mut self, v: Value, w: usize) -> Result<()> {
        let bits = if v.reference() {
            self.bytes
                .len()
                .checked_sub(v.bits as usize)
                .ok_or(Error::InvalidData)? as u64
        } else if v.ty == 3 && w == 4 {
            (f64::from_bits(v.bits) as f32).to_bits() as u64
        } else {
            v.bits
        };
        self.raw(bits, w)
    }

    fn prepare(&mut self, id: u64, key: Option<&str>) -> Result<Option<Key>> {
        self.lease(id)?;
        let frame = self.frames.last().ok_or(Error::BuilderEnded)?;
        if frame.entries.len() >= self.limits.max_elements {
            return Err(Error::ResourceExhausted);
        }
        if frame.ty == 9
            && let Some(k) = key
        {
            valid_key(k)?;
            if frame.keys.contains(k) {
                return Err(Error::DuplicateKey);
            }
        }
        self.metadata(
            256usize
                .checked_add(key.map_or(0, str::len))
                .ok_or(Error::ResourceExhausted)?,
        )?;
        let frame = self.frames.last_mut().ok_or(Error::BuilderEnded)?;
        match (frame.ty, key) {
            (9, Some(k)) => {
                if k.len() >= self.limits.max_bytes.saturating_sub(self.bytes.len()) {
                    return Err(Error::ResourceExhausted);
                }
                self.budget.charge(k.len() + 1)?;
                frame
                    .keys
                    .try_reserve(1)
                    .map_err(|_| Error::ResourceExhausted)?;
                let mut owned = String::new();
                owned
                    .try_reserve_exact(k.len())
                    .map_err(|_| Error::ResourceExhausted)?;
                owned.push_str(k);
                frame.keys.insert(owned);
                let out = Key {
                    at: self.bytes.len(),
                    len: k.len(),
                };
                self.append(k.as_bytes())?;
                self.raw(0, 1)?;
                Ok(Some(out))
            }
            (10, None) => Ok(None),
            _ => Err(Error::BuilderScope),
        }
    }

    fn push(&mut self, key: Option<Key>, value: Value) -> Result<()> {
        let f = self.frames.last_mut().ok_or(Error::BuilderEnded)?;
        f.entries
            .try_reserve(1)
            .map_err(|_| Error::ResourceExhausted)?;
        f.entries.push(Entry { key, value });
        Ok(())
    }

    fn blob(&mut self, bytes: &[u8], string: bool) -> Result<Value> {
        let w = unsigned_width(bytes.len() as u64);
        self.align(w)?;
        self.raw(bytes.len() as u64, w)?;
        let at = self.bytes.len();
        self.append(bytes)?;
        if string {
            self.raw(0, 1)?;
        }
        Ok(Value {
            ty: if string { 5 } else { 25 },
            bits: at as u64,
            width: w,
        })
    }

    fn start(&mut self, ty: u8) -> Result<u64> {
        if self.frames.len() >= self.limits.max_depth {
            return Err(Error::ResourceExhausted);
        }
        self.metadata(256)?;
        self.next = self.next.checked_add(1).ok_or(Error::ResourceExhausted)?;
        let id = self.next;
        self.frames.push(Frame {
            id,
            ty,
            entries: Vec::new(),
            keys: HashSet::new(),
        });
        Ok(id)
    }

    fn vector(&mut self, values: &[Value], ty: u8, keys: Option<Value>) -> Result<Value> {
        self.budget.charge(values.len().saturating_mul(4))?;
        let prefix = if keys.is_some() { 3 } else { 1 };
        let len = Value::uint(values.len());
        let w = [1, 2, 4, 8]
            .into_iter()
            .find(|&w| {
                let start = self.bytes.len() + (w - self.bytes.len() % w) % w;
                (ty != 13 || w >= 4)
                    && len.width <= w
                    && keys.is_none_or(|k| k.fits(start, w))
                    && values
                        .iter()
                        .enumerate()
                        .all(|(i, v)| v.fits(start + (prefix + i) * w, w))
            })
            .ok_or(Error::ResourceExhausted)?;
        self.align(w)?;
        if let Some(k) = keys {
            self.value(k, w)?;
            self.raw(k.width as u64, w)?;
        }
        self.value(len, w)?;
        let at = self.bytes.len();
        for &v in values {
            self.value(v, w)?;
        }
        if matches!(ty, 9 | 10) {
            for &v in values {
                self.raw(v.packed(w) as u64, 1)?;
            }
        }
        Ok(Value {
            ty,
            bits: at as u64,
            width: w,
        })
    }

    fn finish(&mut self, id: u64) -> Result<Value> {
        self.lease(id)?;
        let mut frame = self.frames.pop().ok_or(Error::BuilderEnded)?;
        let keys = if frame.ty == 9 {
            sort_keys(&mut frame.entries, &self.bytes, &mut self.budget)?;
            let mut values = Vec::new();
            values
                .try_reserve_exact(frame.entries.len())
                .map_err(|_| Error::ResourceExhausted)?;
            for e in &frame.entries {
                let k = e.key.ok_or(Error::InvalidData)?;
                values.push(Value {
                    ty: 4,
                    bits: k.at as u64,
                    width: 1,
                });
            }
            Some(self.vector(&values, 14, None)?)
        } else {
            None
        };
        let mut values = Vec::new();
        values
            .try_reserve_exact(frame.entries.len())
            .map_err(|_| Error::ResourceExhausted)?;
        values.extend(frame.entries.iter().map(|e| e.value));
        self.vector(&values, frame.ty, keys)
    }

    #[cfg(all(unix, not(target_os = "ios")))]
    fn copy_node(&mut self, v: &super::reader::View, n: super::wire::Node) -> Result<Value> {
        self.budget.charge(1)?;
        Ok(match n.ty {
            FlexType::Null => Value {
                ty: 0,
                bits: 0,
                width: 1,
            },
            FlexType::Bool => Value {
                ty: 26,
                bits: u64::from(v.boolean(n)?),
                width: 1,
            },
            FlexType::Int64 => Value::int(v.int(n)?),
            FlexType::Float64 => Value::float(v.float(n)?),
            FlexType::String | FlexType::Bytes => self.blob(
                super::wire::range(v.bytes(), n.at, n.len)?,
                n.ty == FlexType::String,
            )?,
            FlexType::Map | FlexType::List => {
                let id = self.start(if n.ty == FlexType::Map { 9 } else { 10 })?;
                for i in 0..n.len {
                    let key = if n.ty == FlexType::Map {
                        Some(
                            std::str::from_utf8(super::wire::key(
                                v.bytes(),
                                n.keys + i * n.key_width,
                                n.key_width,
                            )?)
                            .map_err(|_| Error::InvalidString)?,
                        )
                    } else {
                        None
                    };
                    let k = self.prepare(id, key)?;
                    let value = self.copy_node(v, super::wire::child(v.bytes(), n, i)?)?;
                    self.push(k, value)?;
                }
                self.finish(id)?
            }
            FlexType::Int64List | FlexType::Float64List => {
                self.budget.charge(n.len)?;
                let _scratch = crate::memory::metadata(
                    n.len
                        .checked_mul(std::mem::size_of::<Value>())
                        .ok_or(Error::ResourceExhausted)?,
                )
                .map_err(|_| Error::ResourceExhausted)?;
                let mut values = Vec::new();
                values
                    .try_reserve_exact(n.len)
                    .map_err(|_| Error::ResourceExhausted)?;
                for i in 0..n.len {
                    let child = super::wire::child(v.bytes(), n, i)?;
                    values.push(if n.ty == FlexType::Int64List {
                        Value::int(v.int(child)?)
                    } else {
                        Value::float(v.float(child)?)
                    });
                }
                self.vector(
                    &values,
                    if n.ty == FlexType::Int64List { 11 } else { 13 },
                    None,
                )?
            }
        })
    }

    fn root(&mut self, v: Value) -> Result<()> {
        let w = [1, 2, 4, 8]
            .into_iter()
            .find(|&w| v.fits(self.bytes.len() + (w - self.bytes.len() % w) % w, w))
            .ok_or(Error::ResourceExhausted)?;
        self.align(w)?;
        self.value(v, w)?;
        self.raw(v.packed(w) as u64, 1)?;
        self.raw(w as u64, 1)
    }
}

// Fallible heapsort bounds long common-prefix key comparisons and can stop
// immediately when the work budget runs out. No sort-time scratch allocation.
fn sort_keys(entries: &mut [Entry], bytes: &[u8], budget: &mut Budget) -> Result<()> {
    fn greater(a: Entry, b: Entry, bytes: &[u8], budget: &mut Budget) -> Result<bool> {
        let (a, b) = (
            a.key.ok_or(Error::InvalidData)?,
            b.key.ok_or(Error::InvalidData)?,
        );
        budget.charge(a.len.min(b.len) + 1)?;
        Ok(bytes[a.at..a.at + a.len] > bytes[b.at..b.at + b.len])
    }
    fn sift(
        a: &mut [Entry],
        mut root: usize,
        end: usize,
        bytes: &[u8],
        b: &mut Budget,
    ) -> Result<()> {
        while root * 2 + 1 < end {
            let mut child = root * 2 + 1;
            if child + 1 < end && greater(a[child + 1], a[child], bytes, b)? {
                child += 1;
            }
            if !greater(a[child], a[root], bytes, b)? {
                break;
            }
            a.swap(root, child);
            root = child;
        }
        Ok(())
    }
    for root in (0..entries.len() / 2).rev() {
        sift(entries, root, entries.len(), bytes, budget)?;
    }
    for end in (1..entries.len()).rev() {
        entries.swap(0, end);
        sift(entries, 0, end, bytes, budget)?;
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct Lease {
    state: Weak<RefCell<Encoder>>,
    id: u64,
}

impl Lease {
    pub(crate) fn fail(&self, error: Error) {
        let _ = self.run::<()>(|_| Err(error));
    }

    fn run<T>(&self, f: impl FnOnce(&mut Encoder) -> Result<T>) -> Result<T> {
        let state = self.state.upgrade().ok_or(Error::BuilderEnded)?;
        let mut encoder = state.try_borrow_mut().map_err(|_| Error::BuilderScope)?;
        let r = encoder.lease(self.id).and_then(|()| f(&mut encoder));
        if let Err(e) = r {
            encoder.error.get_or_insert(e);
        }
        r
    }

    fn scalar(&self, key: Option<&str>, value: Value) -> Result<()> {
        self.run(|s| {
            let k = s.prepare(self.id, key)?;
            s.push(k, value)
        })
    }

    fn blob(&self, key: Option<&str>, bytes: &[u8], string: bool) -> Result<()> {
        self.run(|s| {
            let k = s.prepare(self.id, key)?;
            let v = s.blob(bytes, string)?;
            s.push(k, v)
        })
    }

    fn numeric(
        &self,
        key: Option<&str>,
        values: impl ExactSizeIterator<Item = Value>,
        ty: u8,
    ) -> Result<()> {
        self.run(|s| {
            let k = s.prepare(self.id, key)?;
            if values.len() > s.limits.max_elements {
                return Err(Error::ResourceExhausted);
            }
            // Temporary numeric descriptors are bounded before allocation.
            s.budget.charge(values.len())?;
            let _scratch = crate::memory::metadata(
                values
                    .len()
                    .checked_mul(std::mem::size_of::<Value>())
                    .ok_or(Error::ResourceExhausted)?,
            )
            .map_err(|_| Error::ResourceExhausted)?;
            let mut list = Vec::new();
            list.try_reserve_exact(values.len())
                .map_err(|_| Error::ResourceExhausted)?;
            list.extend(values);
            let v = s.vector(&list, ty, None)?;
            s.push(k, v)
        })
    }

    fn nested(
        &self,
        key: Option<&str>,
        ty: u8,
        callback: impl FnOnce(Lease) -> Result<()>,
    ) -> Result<()> {
        let (k, id) = self.run(|s| {
            let k = s.prepare(self.id, key)?;
            let id = s.start(ty)?;
            Ok((k, id))
        })?;
        let child = Self {
            state: self.state.clone(),
            id,
        };
        if let Err(e) = callback(child.clone()) {
            let _ = child.run::<()>(|_| Err(e));
            return Err(e);
        }
        child.run(|s| {
            let v = s.finish(id)?;
            s.push(k, v)
        })
    }
}

#[derive(Clone)]
pub struct MapBuilder(pub(crate) Lease);

#[derive(Clone)]
pub struct ListBuilder(pub(crate) Lease);

impl MapBuilder {
    pub fn put_null(&self, key: &str) -> Result<()> {
        self.0.scalar(
            Some(key),
            Value {
                ty: 0,
                bits: 0,
                width: 1,
            },
        )
    }

    pub fn put_bool(&self, key: &str, x: bool) -> Result<()> {
        self.0.scalar(
            Some(key),
            Value {
                ty: 26,
                bits: u64::from(x),
                width: 1,
            },
        )
    }

    pub fn put_int64(&self, key: &str, x: i64) -> Result<()> {
        self.0.scalar(Some(key), Value::int(x))
    }

    pub fn put_float64(&self, key: &str, x: f64) -> Result<()> {
        self.0.scalar(Some(key), Value::float(x))
    }

    pub fn put_string(&self, key: &str, x: &str) -> Result<()> {
        self.0.blob(Some(key), x.as_bytes(), true)
    }

    pub fn put_bytes(&self, key: &str, x: &[u8]) -> Result<()> {
        self.0.blob(Some(key), x, false)
    }

    pub fn put_int64_list(&self, key: &str, x: &[i64]) -> Result<()> {
        self.0
            .numeric(Some(key), x.iter().copied().map(Value::int), 11)
    }

    pub fn put_float64_list(&self, key: &str, x: &[f64]) -> Result<()> {
        self.0
            .numeric(Some(key), x.iter().copied().map(Value::float), 13)
    }

    pub fn put_map(&self, key: &str, f: impl FnOnce(MapBuilder) -> Result<()>) -> Result<()> {
        self.0.nested(Some(key), 9, |l| f(MapBuilder(l)))
    }

    pub fn put_list(&self, key: &str, f: impl FnOnce(ListBuilder) -> Result<()>) -> Result<()> {
        self.0.nested(Some(key), 10, |l| f(ListBuilder(l)))
    }
}

impl ListBuilder {
    pub fn add_null(&self) -> Result<()> {
        self.0.scalar(
            None,
            Value {
                ty: 0,
                bits: 0,
                width: 1,
            },
        )
    }

    pub fn add_bool(&self, x: bool) -> Result<()> {
        self.0.scalar(
            None,
            Value {
                ty: 26,
                bits: u64::from(x),
                width: 1,
            },
        )
    }

    pub fn add_int64(&self, x: i64) -> Result<()> {
        self.0.scalar(None, Value::int(x))
    }

    pub fn add_float64(&self, x: f64) -> Result<()> {
        self.0.scalar(None, Value::float(x))
    }

    pub fn add_string(&self, x: &str) -> Result<()> {
        self.0.blob(None, x.as_bytes(), true)
    }

    pub fn add_bytes(&self, x: &[u8]) -> Result<()> {
        self.0.blob(None, x, false)
    }

    pub fn add_int64_list(&self, x: &[i64]) -> Result<()> {
        self.0.numeric(None, x.iter().copied().map(Value::int), 11)
    }

    pub fn add_float64_list(&self, x: &[f64]) -> Result<()> {
        self.0
            .numeric(None, x.iter().copied().map(Value::float), 13)
    }

    pub fn add_map(&self, f: impl FnOnce(MapBuilder) -> Result<()>) -> Result<()> {
        self.0.nested(None, 9, |l| f(MapBuilder(l)))
    }

    pub fn add_list(&self, f: impl FnOnce(ListBuilder) -> Result<()>) -> Result<()> {
        self.0.nested(None, 10, |l| f(ListBuilder(l)))
    }
}

fn build(
    limits: Limits,
    ty: u8,
    f: impl FnOnce(Lease) -> Result<()>,
) -> Result<super::reader::View> {
    let limits = limits.check()?;
    let state = Rc::new(RefCell::new(Encoder {
        metadata: crate::memory::metadata(0).map_err(|_| Error::ResourceExhausted)?,
        metadata_used: 0,
        metadata_capacity: 0,
        policy: crate::resources::current(),
        bytes: Vec::new(),
        capacity: crate::memory::Ticket::new(0, crate::memory::Phase::Building, 0)
            .map_err(|_| Error::ResourceExhausted)?,
        frames: Vec::new(),
        limits,
        budget: Budget {
            remaining: limits.max_work,
        },
        next: 0,
        error: None,
    }));
    let id = state.borrow_mut().start(ty)?;
    let lease = Lease {
        state: Rc::downgrade(&state),
        id,
    };
    f(lease)?;
    let mut encoder = Rc::try_unwrap(state)
        .map_err(|_| Error::BuilderScope)?
        .into_inner();
    let root = encoder.finish(id)?;
    encoder.root(root)?;
    encoder.capacity.phase(crate::memory::Phase::Active);
    super::reader::View::storage(
        Box::new(super::reader::OwnedBytes {
            bytes: encoder.bytes,
            _capacity: encoder.capacity,
        }),
        limits,
    )
}

pub fn build_map(limits: Limits, f: impl FnOnce(MapBuilder) -> Result<()>) -> Result<FlexMap> {
    build(limits, 9, |l| f(MapBuilder(l))).map(FlexMap)
}

pub fn build_list(limits: Limits, f: impl FnOnce(ListBuilder) -> Result<()>) -> Result<FlexList> {
    build(limits, 10, |l| f(ListBuilder(l))).map(FlexList)
}

pub(crate) fn build_view(
    limits: Limits,
    kind: FlexType,
    f: impl FnOnce(MapBuilder, ListBuilder) -> Result<()>,
) -> Result<super::reader::View> {
    let ty = match kind {
        FlexType::Map => 9,
        FlexType::List => 10,
        _ => return Err(Error::TypeMismatch),
    };
    build(limits, ty, |l| f(MapBuilder(l.clone()), ListBuilder(l)))
}

/// Encode just the selected map. Root views already have a standalone wire form.
#[cfg(all(unix, not(target_os = "ios")))]
pub(crate) fn inline(view: &super::reader::View) -> Result<super::reader::OwnedBytes> {
    let root = super::wire::root(view.bytes())?;
    if root.at == view.node.at && root.ty == view.node.ty && root.width == view.node.width {
        return super::reader::OwnedBytes::copy(view.bytes());
    }
    let limits = Limits::default();
    let mut encoder = Encoder {
        metadata: crate::memory::metadata(0).map_err(|_| Error::ResourceExhausted)?,
        metadata_used: 0,
        metadata_capacity: 0,
        policy: crate::resources::current(),
        bytes: Vec::new(),
        capacity: crate::memory::Ticket::new(0, crate::memory::Phase::Building, 0)
            .map_err(|_| Error::ResourceExhausted)?,
        frames: Vec::new(),
        limits,
        budget: Budget {
            remaining: limits.max_work,
        },
        next: 0,
        error: None,
    };
    let v = encoder.copy_node(view, view.node)?;
    encoder.root(v)?;
    Ok(super::reader::OwnedBytes {
        bytes: encoder.bytes,
        _capacity: encoder.capacity,
    })
}

#[cfg(all(test, unix, not(target_os = "ios")))]
mod inline_tests {
    use super::*;

    #[test]
    fn child_export_preserves_types_and_excludes_unrelated_parent_fields() {
        let map = build_map(Limits::default(), |m| {
            m.put_string("private", "parent-secret")?;
            m.put_map("child", |m| {
                m.put_int64("n", 42)?;
                m.put_list("list", |l| {
                    l.add_null()?;
                    l.add_bool(true)?;
                    l.add_float64(-0.0)?;
                    l.add_bytes(&[1, 2, 3])
                })?;
                m.put_int64_list("ints", &[i64::MIN, i64::MAX])?;
                m.put_float64_list("floats", &[f64::NAN, 3.5])
            })
        })
        .unwrap();
        let child = map.get_map("child").unwrap();
        let bytes = inline(&child.0).unwrap();
        assert!(!bytes.bytes.windows(13).any(|b| b == b"parent-secret"));
        let copy = FlexMap(
            super::super::reader::View::storage(Box::new(bytes), Limits::default()).unwrap(),
        );
        assert_eq!(copy.get_int64("n"), Ok(42));
        assert_eq!(copy.get_int64_list("ints").unwrap().get(1), Ok(i64::MAX));
        assert!(
            copy.get_float64_list("floats")
                .unwrap()
                .get(0)
                .unwrap()
                .is_nan()
        );
        assert_eq!(
            copy.get_list("list")
                .unwrap()
                .get_float64(2)
                .unwrap()
                .to_bits(),
            (-0.0f64).to_bits()
        );
    }
}
