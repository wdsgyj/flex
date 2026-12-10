//! Binding-only typed data ABI. Tokens never contain Rust addresses.
use super::{
    Error, FlexType, Limits, Result,
    builder::{self, ListBuilder, MapBuilder},
    reader::View,
    wire,
};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FlexDataLimits {
    pub max_bytes: u64,
    pub max_work: u64,
    pub max_elements: u64,
    pub max_depth: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FlexSelect {
    pub key: *const u8,
    pub key_length: u64,
    pub index: u64,
    /// 0 self / builder append, 1 map key, 2 list index.
    pub mode: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct FlexDataInfo {
    pub bytes: *const u8,
    pub byte_length: u64,
    pub owner: u64,
    pub capacity: u64,
    pub offset: u64,
    pub length: u64,
    pub keys_offset: u64,
    pub kind: u32,
    pub width: u32,
    pub key_width: u32,
    pub reserved: u32,
}

pub type BuildCallback = unsafe extern "C" fn(u64, u64) -> u32;

#[derive(Clone)]
struct Handle {
    view: View,
    context: u64,
    request: u64,
}

impl std::ops::Deref for Handle {
    type Target = View;

    fn deref(&self) -> &View {
        &self.view
    }
}

fn table() -> &'static Mutex<BTreeMap<u64, Handle>> {
    static TABLE: OnceLock<Mutex<BTreeMap<u64, Handle>>> = OnceLock::new();
    TABLE.get_or_init(Mutex::default)
}

pub(super) fn token() -> Result<u64> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |x| x.checked_add(1))
        .map_err(|_| Error::ResourceExhausted)
}

pub(crate) fn publish(view: View) -> Result<u64> {
    publish_owned(view, 0, 0)
}

pub(crate) fn publish_owned(view: View, context: u64, request: u64) -> Result<u64> {
    let mut table = table().lock().map_err(|_| Error::InvalidHandle)?;
    if table.len() >= crate::resources::current().data.handles {
        return Err(Error::ResourceExhausted);
    }
    let token = token()?;
    table.insert(
        token,
        Handle {
            view,
            context,
            request,
        },
    );
    Ok(token)
}

pub(crate) fn view(token: u64) -> Result<View> {
    table()
        .lock()
        .map_err(|_| Error::InvalidHandle)?
        .get(&token)
        .map(|h| h.view.clone())
        .ok_or(Error::InvalidHandle)
}

/// Metadata only; no Arc clones and no payload contents. Snapshots cannot keep
/// data alive. Snapshot row counts follow the configured diagnostic limits.
pub(crate) fn snapshot() -> serde_json::Value {
    use serde_json::json;
    let Ok(table) = table().lock() else {
        return json!({"error":"poisoned"});
    };
    let mut owners = BTreeMap::<u64, (usize, usize, usize)>::new();
    let mut handles = Vec::new();
    for (token, v) in table.iter() {
        let entry =
            owners
                .entry(v.owner.id)
                .or_insert((v.bytes().len(), v.owner.storage.capacity(), 0));
        entry.2 += 1;
        if handles.len() < crate::resources::current().diagnostics.data_snapshot_rows {
            handles.push(json!({"handle":token,"owner":v.owner.id,"kind":v.node.ty as u32}));
        }
    }
    let mut storage = Vec::new();
    let (mut bytes, mut capacity) = (0u64, 0u64);
    for (owner, (len, cap, views)) in &owners {
        bytes = bytes.saturating_add(*len as u64);
        capacity = capacity.saturating_add(*cap as u64);
        if storage.len() < crate::resources::current().diagnostics.data_snapshot_rows {
            storage.push(json!({"owner":owner,"bytes":len,"capacity":cap,"views":views}));
        }
    }
    json!({"handle_count":table.len(),"storage_count":owners.len(),"bytes":bytes,"capacity":capacity,
        "truncated":table.len()>crate::resources::current().diagnostics.data_snapshot_rows || owners.len()>crate::resources::current().diagnostics.data_snapshot_rows,"handles":handles,"storage":storage})
}

pub(super) fn status(f: impl FnOnce() -> Result<()>) -> u32 {
    crate::abi::data_boundary(|| match f() {
        Ok(()) => 0,
        Err(e) => e as u32,
    })
}

fn kind(n: u32) -> Result<FlexType> {
    match n {
        0 => Ok(FlexType::Null),
        1 => Ok(FlexType::Bool),
        2 => Ok(FlexType::Int64),
        3 => Ok(FlexType::Float64),
        4 => Ok(FlexType::String),
        5 => Ok(FlexType::Bytes),
        6 => Ok(FlexType::Map),
        7 => Ok(FlexType::List),
        8 => Ok(FlexType::Int64List),
        9 => Ok(FlexType::Float64List),
        _ => Err(Error::UnsupportedType),
    }
}

unsafe fn input<'a>(ptr: *const u8, len: u64, max: usize) -> Result<&'a [u8]> {
    let len = usize::try_from(len).map_err(|_| Error::ResourceExhausted)?;
    if len > max || len > isize::MAX as usize {
        return Err(Error::ResourceExhausted);
    }
    if len == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err(Error::InvalidData);
    }
    Ok(unsafe { std::slice::from_raw_parts(ptr, len) })
}

pub(super) unsafe fn limits(ptr: *const FlexDataLimits) -> Result<Limits> {
    if ptr.is_null() {
        return Ok(Limits::default());
    }
    let l = unsafe { *ptr };
    if l.reserved != 0 {
        return Err(Error::InvalidData);
    }
    let policy = Limits::default();
    let explicit = Limits {
        max_bytes: usize::try_from(l.max_bytes).map_err(|_| Error::ResourceExhausted)?,
        max_work: usize::try_from(l.max_work).map_err(|_| Error::ResourceExhausted)?,
        max_elements: usize::try_from(l.max_elements).map_err(|_| Error::ResourceExhausted)?,
        max_depth: l.max_depth as usize,
    }
    .check()?;
    Ok(Limits {
        max_bytes: explicit.max_bytes.min(policy.max_bytes),
        max_depth: explicit.max_depth.min(policy.max_depth),
        max_elements: explicit.max_elements.min(policy.max_elements),
        max_work: explicit.max_work.min(policy.max_work),
    })
}

unsafe fn selection(ptr: *const FlexSelect) -> Result<FlexSelect> {
    if ptr.is_null() {
        return Err(Error::InvalidData);
    }
    let s = unsafe { *ptr };
    if s.reserved != 0 || s.mode > 2 {
        return Err(Error::InvalidData);
    }
    if s.mode != 1 && (!s.key.is_null() || s.key_length != 0) {
        return Err(Error::InvalidData);
    }
    if s.mode != 2 && s.index != 0 {
        return Err(Error::InvalidData);
    }
    Ok(s)
}

unsafe fn key<'a>(s: &FlexSelect, max: usize) -> Result<&'a str> {
    let bytes = unsafe { input(s.key, s.key_length, max) }?;
    let key = std::str::from_utf8(bytes).map_err(|_| Error::InvalidString)?;
    super::valid_key(key)?;
    Ok(key)
}

unsafe fn select(token: u64, ptr: *const FlexSelect) -> Result<View> {
    let v = view(token)?;
    let s = unsafe { selection(ptr) }?;
    let n = match s.mode {
        0 => v.node,
        1 => v.selected(unsafe { key(&s, v.owner.limits.max_bytes) }?)?,
        2 => {
            if !matches!(
                v.node.ty,
                FlexType::List | FlexType::Int64List | FlexType::Float64List
            ) {
                return Err(Error::TypeMismatch);
            }
            v.child_node(usize::try_from(s.index).map_err(|_| Error::IndexOutOfRange)?)?
        }
        _ => return Err(Error::InvalidData),
    };
    Ok(v.child(n))
}

unsafe fn out<T: Default>(ptr: *mut T, f: impl FnOnce() -> Result<T>) -> u32 {
    if ptr.is_null() {
        return 1;
    }
    unsafe {
        ptr.write(T::default());
    }
    status(|| {
        unsafe {
            ptr.write(f()?);
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_data_import(
    abi: u32,
    expected: *const u8,
    bytes: *const u8,
    length: u64,
    settings: *const FlexDataLimits,
    root_kind: u32,
    result: *mut u64,
) -> u32 {
    unsafe {
        out(result, || {
            if expected.is_null() {
                return Err(Error::InvalidData);
            }
            if abi != crate::abi::VERSION {
                return Err(Error::AbiMismatch);
            }
            let id = input(expected, 16, 16)?;
            if id != crate::bootstrap::shared().instance() {
                return Err(Error::AbiMismatch);
            }
            let limits = limits(settings)?;
            let ty = kind(root_kind)?;
            if !matches!(ty, FlexType::Map | FlexType::List) {
                return Err(Error::TypeMismatch);
            }
            let bytes = input(bytes, length, limits.max_bytes)?;
            // In checked mode reject malformed input before allocating a copy.
            if crate::resources::current().data.validate_data {
                wire::validate(bytes, limits)?;
            }
            let owned = super::reader::OwnedBytes::copy(bytes)?;
            owned._capacity.phase(crate::memory::Phase::Active);
            let v = View::storage(Box::new(owned), limits)?;
            v.expect(ty)?;
            publish(v)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_data_retain(handle: u64, result: *mut u64) -> u32 {
    unsafe {
        out(result, || {
            let h = table()
                .lock()
                .map_err(|_| Error::InvalidHandle)?
                .get(&handle)
                .cloned()
                .ok_or(Error::InvalidHandle)?;
            publish_owned(h.view, h.context, h.request)
        })
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flex_data_release(handle: u64) -> u32 {
    status(|| {
        table()
            .lock()
            .map_err(|_| Error::InvalidHandle)?
            .remove(&handle);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn flex_data_finalizer(token: *mut std::ffi::c_void) {
    let _ = flex_data_release(token as usize as u64);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_data_info(handle: u64, result: *mut FlexDataInfo) -> u32 {
    unsafe {
        out(result, || {
            let v = view(handle)?;
            Ok(FlexDataInfo {
                bytes: v.bytes().as_ptr(),
                byte_length: v.bytes().len() as u64,
                owner: v.owner.id,
                capacity: v.owner.storage.capacity() as u64,
                offset: v.node.at as u64,
                length: v.node.len as u64,
                keys_offset: v.node.keys as u64,
                kind: v.node.ty as u32,
                width: v.node.width as u32,
                key_width: v.node.key_width as u32,
                reserved: 0,
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_data_type(
    handle: u64,
    selection: *const FlexSelect,
    result: *mut u32,
) -> u32 {
    unsafe { out(result, || Ok(select(handle, selection)?.node.ty as u32)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_data_child(
    handle: u64,
    selection: *const FlexSelect,
    expected_kind: u32,
    result: *mut u64,
) -> u32 {
    unsafe {
        out(result, || {
            let ty = kind(expected_kind)?;
            if matches!(
                ty,
                FlexType::Null | FlexType::Bool | FlexType::Int64 | FlexType::Float64
            ) {
                return Err(Error::TypeMismatch);
            }
            let v = select(handle, selection)?;
            v.expect(ty)?;
            publish(v)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_data_key(handle: u64, index: u64, result: *mut u64) -> u32 {
    unsafe {
        out(result, || {
            let v = view(handle)?;
            v.expect(FlexType::Map)?;
            let node = wire::key_node(
                v.bytes(),
                v.node,
                usize::try_from(index).map_err(|_| Error::IndexOutOfRange)?,
            )?;
            publish(v.child(node))
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_data_int64(
    handle: u64,
    selection: *const FlexSelect,
    result: *mut i64,
) -> u32 {
    unsafe {
        out(result, || {
            let v = select(handle, selection)?;
            v.int(v.node)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_data_float64(
    handle: u64,
    selection: *const FlexSelect,
    result: *mut f64,
) -> u32 {
    unsafe {
        out(result, || {
            let v = select(handle, selection)?;
            v.float(v.node)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_data_bool(
    handle: u64,
    selection: *const FlexSelect,
    result: *mut u32,
) -> u32 {
    unsafe {
        out(result, || {
            let v = select(handle, selection)?;
            Ok(u32::from(v.boolean(v.node)?))
        })
    }
}

#[derive(Clone)]
struct Builder {
    map: MapBuilder,
    list: ListBuilder,
    kind: FlexType,
    limits: Limits,
}

// Android's emulated TLS expansion triggers Clippy despite this const block.
thread_local! {#[allow(clippy::missing_const_for_thread_local)] static BUILDERS: RefCell<BTreeMap<u64, Builder>> = const {RefCell::new(BTreeMap::new())};}

struct Scope(u64);

impl Drop for Scope {
    fn drop(&mut self) {
        BUILDERS.with(|b| {
            b.borrow_mut().remove(&self.0);
        });
    }
}

fn callback(builder: Builder, f: BuildCallback, user: u64) -> Result<()> {
    let t = token()?;
    BUILDERS.with(|b| {
        let mut b = b.borrow_mut();
        if b.len() >= crate::resources::current().data.builders_per_thread {
            return Err(Error::ResourceExhausted);
        }
        b.insert(t, builder);
        Ok(())
    })?;
    let _scope = Scope(t);
    let code = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { f(t, user) }))
        .map_err(|_| Error::BuilderAborted)?;
    if code == 0 {
        Ok(())
    } else {
        Err(Error::BuilderAborted)
    }
}

fn builder(t: u64) -> Result<Builder> {
    BUILDERS.with(|b| b.borrow().get(&t).cloned().ok_or(Error::BuilderEnded))
}

unsafe fn edit(
    t: u64,
    selector: *const FlexSelect,
    f: impl FnOnce(&Builder, Option<&str>) -> Result<()>,
) -> u32 {
    status(|| {
        let b = builder(t)?;
        let r = (|| {
            let s = unsafe { selection(selector) }?;
            let k = match (b.kind, s.mode) {
                (FlexType::Map, 1) => Some(unsafe { key(&s, b.limits.max_bytes) }?),
                (FlexType::List, 0) => None,
                _ => return Err(Error::BuilderScope),
            };
            f(&b, k)
        })();
        if let Err(e) = r {
            b.map.0.fail(e);
        }
        r
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_data_build(
    abi: u32,
    expected: *const u8,
    root_kind: u32,
    settings: *const FlexDataLimits,
    f: Option<BuildCallback>,
    user: u64,
    result: *mut u64,
) -> u32 {
    unsafe {
        out(result, || {
            if expected.is_null() {
                return Err(Error::InvalidData);
            }
            if abi != crate::abi::VERSION {
                return Err(Error::AbiMismatch);
            }
            if input(expected, 16, 16)? != crate::bootstrap::shared().instance() {
                return Err(Error::AbiMismatch);
            }
            let f = f.ok_or(Error::InvalidData)?;
            let limits = limits(settings)?;
            let kind = kind(root_kind)?;
            let v = builder::build_view(limits, kind, |map, list| {
                callback(
                    Builder {
                        map,
                        list,
                        kind,
                        limits,
                    },
                    f,
                    user,
                )
            })?;
            publish(v)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_builder_null(t: u64, s: *const FlexSelect) -> u32 {
    unsafe {
        edit(t, s, |b, k| match k {
            Some(k) => b.map.put_null(k),
            None => b.list.add_null(),
        })
    }
}

macro_rules! scalar_builder {
    ($name:ident, $ty:ty, $put:ident, $add:ident) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(t: u64, s: *const FlexSelect, value: $ty) -> u32 {
            unsafe {
                edit(t, s, |b, k| match k {
                    Some(k) => b.map.$put(k, value),
                    None => b.list.$add(value),
                })
            }
        }
    };
}

scalar_builder!(flex_builder_int64, i64, put_int64, add_int64);
scalar_builder!(flex_builder_float64, f64, put_float64, add_float64);

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_builder_bool(t: u64, s: *const FlexSelect, value: u32) -> u32 {
    unsafe {
        edit(t, s, |b, k| {
            if value > 1 {
                return Err(Error::InvalidData);
            }
            match k {
                Some(k) => b.map.put_bool(k, value == 1),
                None => b.list.add_bool(value == 1),
            }
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_builder_string(
    t: u64,
    s: *const FlexSelect,
    bytes: *const u8,
    length: u64,
) -> u32 {
    unsafe {
        edit(t, s, |b, k| {
            let v = std::str::from_utf8(input(bytes, length, b.limits.max_bytes)?)
                .map_err(|_| Error::InvalidString)?;
            match k {
                Some(k) => b.map.put_string(k, v),
                None => b.list.add_string(v),
            }
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_builder_bytes(
    t: u64,
    s: *const FlexSelect,
    bytes: *const u8,
    length: u64,
) -> u32 {
    unsafe {
        edit(t, s, |b, k| {
            let v = input(bytes, length, b.limits.max_bytes)?;
            match k {
                Some(k) => b.map.put_bytes(k, v),
                None => b.list.add_bytes(v),
            }
        })
    }
}

macro_rules! numeric_builder {
    ($name:ident, $ty:ty, $put:ident, $add:ident) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(
            t: u64,
            s: *const FlexSelect,
            values: *const $ty,
            length: u64,
        ) -> u32 {
            unsafe {
                edit(t, s, |b, k| {
                    let n = usize::try_from(length).map_err(|_| Error::ResourceExhausted)?;
                    if n > b.limits.max_elements || n > b.limits.max_bytes / 8 {
                        return Err(Error::ResourceExhausted);
                    }
                    let v = if n == 0 {
                        &[]
                    } else {
                        if values.is_null() {
                            return Err(Error::InvalidData);
                        }
                        std::slice::from_raw_parts(values, n)
                    };
                    match k {
                        Some(k) => b.map.$put(k, v),
                        None => b.list.$add(v),
                    }
                })
            }
        }
    };
}

numeric_builder!(flex_builder_int64_list, i64, put_int64_list, add_int64_list);
numeric_builder!(
    flex_builder_float64_list,
    f64,
    put_float64_list,
    add_float64_list
);

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_builder_container(
    t: u64,
    s: *const FlexSelect,
    child_kind: u32,
    f: Option<BuildCallback>,
    user: u64,
) -> u32 {
    unsafe {
        edit(t, s, |b, k| {
            let f = f.ok_or(Error::InvalidData)?;
            let ty = kind(child_kind)?;
            let map_cb = |map: MapBuilder| {
                callback(
                    Builder {
                        list: ListBuilder(map.0.clone()),
                        map,
                        kind: ty,
                        limits: b.limits,
                    },
                    f,
                    user,
                )
            };
            let list_cb = |list: ListBuilder| {
                callback(
                    Builder {
                        map: MapBuilder(list.0.clone()),
                        list,
                        kind: ty,
                        limits: b.limits,
                    },
                    f,
                    user,
                )
            };
            match (k, ty) {
                (Some(k), FlexType::Map) => b.map.put_map(k, map_cb),
                (Some(k), FlexType::List) => b.map.put_list(k, list_cb),
                (None, FlexType::Map) => b.list.add_map(map_cb),
                (None, FlexType::List) => b.list.add_list(list_cb),
                _ => Err(Error::TypeMismatch),
            }
        })
    }
}

pub(crate) fn catalog(out: &mut crate::debug::Collector) {
    use crate::debug::{edge, id, record};
    if let Ok(table) = table().lock() {
        for (n, v) in table.iter() {
            out.push(record(
                id("handle", *n),
                "handle",
                "language_owned",
                serde_json::json!({"type":v.node.ty as u32}),
                {
                    let mut links = vec![
                        edge("holds", id("owner", v.owner.id)),
                        edge(
                            "managedBy",
                            if v.context == 0 {
                                "process:0".into()
                            } else {
                                id("context", v.context)
                            },
                        ),
                    ];
                    if v.request != 0 {
                        links.push(edge("createdBy", id("request", v.request)));
                    }
                    links
                },
            ));
        }
    }
}
