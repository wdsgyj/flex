use super::{
    Error, FlexType, Limits, Result, valid_key,
    wire::{self, Budget, Node},
};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

// Backend implementations must keep the same immutable bytes alive for the
// entire Owner lifetime, including after link retirement.
pub(crate) trait Storage: Send + Sync {
    fn bytes(&self) -> &[u8];

    fn capacity(&self) -> usize;

    fn ticket(&self) -> Option<u64> {
        None
    }

    fn accounted(&self) -> bool {
        false
    }
}

impl Storage for Vec<u8> {
    fn bytes(&self) -> &[u8] {
        self
    }

    fn capacity(&self) -> usize {
        Vec::capacity(self)
    }
}

pub(crate) struct OwnedBytes {
    pub bytes: Vec<u8>,
    pub _capacity: crate::memory::Ticket,
}

impl OwnedBytes {
    pub(crate) fn copy(bytes: &[u8]) -> Result<Self> {
        let mut ticket = crate::memory::Ticket::new(bytes.len(), crate::memory::Phase::Building, 0)
            .map_err(|_| Error::ResourceExhausted)?;
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(bytes.len())
            .map_err(|_| Error::ResourceExhausted)?;
        ticket
            .resize(owned.capacity())
            .map_err(|_| Error::ResourceExhausted)?;
        owned.extend_from_slice(bytes);
        Ok(Self {
            bytes: owned,
            _capacity: ticket,
        })
    }
}

impl Storage for OwnedBytes {
    fn ticket(&self) -> Option<u64> {
        Some(self._capacity.id())
    }

    fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    fn capacity(&self) -> usize {
        self.bytes.capacity()
    }

    fn accounted(&self) -> bool {
        true
    }
}

pub(crate) struct Owner {
    pub id: u64,
    pub storage: Box<dyn Storage>,
    pub limits: Limits,
    _capacity: Option<crate::memory::Ticket>,
}

#[derive(Clone)]
pub(crate) struct View {
    pub owner: Arc<Owner>,
    pub node: Node,
}

impl View {
    pub fn import(bytes: Vec<u8>, limits: Limits) -> Result<Self> {
        Self::storage(Box::new(bytes), limits)
    }

    pub(crate) fn storage(storage: Box<dyn Storage>, limits: Limits) -> Result<Self> {
        let limits = limits.check()?;
        if storage.bytes().len() > limits.max_bytes {
            return Err(Error::ResourceExhausted);
        }
        let capacity = if storage.accounted() {
            None
        } else {
            Some(
                crate::memory::Ticket::new(storage.capacity(), crate::memory::Phase::Active, 0)
                    .map_err(|_| Error::ResourceExhausted)?,
            )
        };
        let node = if crate::resources::current().data.validate_data {
            wire::validate(storage.bytes(), limits)?
        } else {
            wire::root(storage.bytes())?
        };
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let ticket = capacity
            .as_ref()
            .map(|t| t.id())
            .or_else(|| storage.ticket());
        let bytes = storage.bytes().len();
        let cap = storage.capacity();
        let owner = Arc::new(Owner {
            id,
            storage,
            limits,
            _capacity: capacity,
        });
        owners().lock().unwrap_or_else(|e| e.into_inner()).insert(
            id,
            OwnerMeta {
                ticket,
                bytes,
                capacity: cap,
                weak: Arc::downgrade(&owner),
                created_us: crate::debug::now(),
            },
        );
        Ok(Self { owner, node })
    }

    pub fn bytes(&self) -> &[u8] {
        self.owner.storage.bytes()
    }

    pub fn expect(&self, ty: FlexType) -> Result<()> {
        if self.node.ty == ty {
            Ok(())
        } else {
            Err(Error::TypeMismatch)
        }
    }

    pub fn child_node(&self, index: usize) -> Result<Node> {
        wire::child(self.bytes(), self.node, index)
    }

    pub fn child(&self, node: Node) -> Self {
        Self {
            owner: self.owner.clone(),
            node,
        }
    }

    pub fn index(&self, key: &str) -> Result<usize> {
        self.expect(FlexType::Map)?;
        valid_key(key)?;
        let mut budget = Budget {
            remaining: self.owner.limits.max_work,
        };
        budget.charge(key.len())?;
        let (mut lo, mut hi) = (0, self.node.len);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            // Use budget-aware scanning even after validation. Repeated long
            // prefix comparisons must not turn one getter into unbounded work.
            let slot = self.node.keys + mid * self.node.key_width;
            let at = slot
                .checked_sub(wire::size(self.bytes(), slot, self.node.key_width)?)
                .ok_or(Error::InvalidData)?;
            let available = slot - at;
            let scan = available.min(budget.remaining.saturating_add(1));
            let tail = wire::range(self.bytes(), at, scan)?;
            let len = match tail.iter().position(|&b| b == 0) {
                Some(n) => n,
                None if scan < available => return Err(Error::ResourceExhausted),
                None => return Err(Error::InvalidData),
            };
            budget.charge(len + 1)?;
            budget.charge(len.min(key.len()) + 1)?;
            match tail[..len].cmp(key.as_bytes()) {
                std::cmp::Ordering::Equal => return Ok(mid),
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
            }
        }
        Err(Error::MissingKey)
    }

    pub fn int(&self, n: Node) -> Result<i64> {
        if n.ty != FlexType::Int64 {
            return Err(Error::TypeMismatch);
        }
        wire::int(self.bytes(), n)
    }

    pub fn float(&self, n: Node) -> Result<f64> {
        if n.ty != FlexType::Float64 {
            return Err(Error::TypeMismatch);
        }
        wire::float(self.bytes(), n)
    }

    pub fn boolean(&self, n: Node) -> Result<bool> {
        if n.ty != FlexType::Bool {
            return Err(Error::TypeMismatch);
        }
        Ok(wire::uint(self.bytes(), n.at, n.width)? == 1)
    }

    pub fn selected(&self, key: &str) -> Result<Node> {
        self.child_node(self.index(key)?)
    }

    pub fn typed_child(&self, node: Node, ty: FlexType) -> Result<Self> {
        if node.ty != ty {
            return Err(Error::TypeMismatch);
        }
        Ok(self.child(node))
    }
}

macro_rules! view_type {
    ($name:ident,$ty:ident) => {
        #[derive(Clone)]
        pub struct $name(pub(crate) View);
        impl $name {
            pub fn len(&self) -> usize {
                self.0.node.len
            }
            pub fn is_empty(&self) -> bool {
                self.len() == 0
            }
        }
    };
}

view_type!(FlexMap, Map);
view_type!(FlexList, List);
view_type!(FlexString, String);
view_type!(FlexBytes, Bytes);
view_type!(FlexInt64List, Int64List);
view_type!(FlexFloat64List, Float64List);

macro_rules! collection {
    ($name:ident,$key:ty,$select:ident,$root:ident) => {
        impl $name {
            pub fn from_bytes(bytes: &[u8], limits: Limits) -> Result<Self> {
                limits.check()?;
                if bytes.len() > limits.max_bytes {
                    return Err(Error::ResourceExhausted);
                }
                let owned = OwnedBytes::copy(bytes)?;
                owned._capacity.phase(crate::memory::Phase::Active);
                let view = View::storage(Box::new(owned), limits)?;
                view.expect(FlexType::$root)?;
                Ok(Self(view))
            }
            /// Transfers immutable storage into Core without a mandatory copy.
            pub fn from_owned(bytes: Vec<u8>, limits: Limits) -> Result<Self> {
                let view = View::import(bytes, limits)?;
                view.expect(FlexType::$root)?;
                Ok(Self(view))
            }
            /// Entire immutable backing message; a child view is not serialized
            /// as a new root. Binding-only inspection, not subtree export.
            pub fn wire_bytes(&self) -> &[u8] {
                self.0.bytes()
            }
            pub fn type_of(&self, key: $key) -> Result<FlexType> {
                Ok(self.0.$select(key)?.ty)
            }
            pub fn is_null(&self, key: $key) -> Result<bool> {
                Ok(self.type_of(key)? == FlexType::Null)
            }
            pub fn get_int64(&self, key: $key) -> Result<i64> {
                self.0.int(self.0.$select(key)?)
            }
            pub fn get_float64(&self, key: $key) -> Result<f64> {
                self.0.float(self.0.$select(key)?)
            }
            pub fn get_bool(&self, key: $key) -> Result<bool> {
                self.0.boolean(self.0.$select(key)?)
            }
            pub fn get_map(&self, key: $key) -> Result<FlexMap> {
                Ok(FlexMap(
                    self.0.typed_child(self.0.$select(key)?, FlexType::Map)?,
                ))
            }
            pub fn get_list(&self, key: $key) -> Result<FlexList> {
                Ok(FlexList(
                    self.0.typed_child(self.0.$select(key)?, FlexType::List)?,
                ))
            }
            pub fn get_string(&self, key: $key) -> Result<FlexString> {
                Ok(FlexString(
                    self.0.typed_child(self.0.$select(key)?, FlexType::String)?,
                ))
            }
            pub fn get_bytes(&self, key: $key) -> Result<FlexBytes> {
                Ok(FlexBytes(
                    self.0.typed_child(self.0.$select(key)?, FlexType::Bytes)?,
                ))
            }
            pub fn get_int64_list(&self, key: $key) -> Result<FlexInt64List> {
                Ok(FlexInt64List(
                    self.0
                        .typed_child(self.0.$select(key)?, FlexType::Int64List)?,
                ))
            }
            pub fn get_float64_list(&self, key: $key) -> Result<FlexFloat64List> {
                Ok(FlexFloat64List(self.0.typed_child(
                    self.0.$select(key)?,
                    FlexType::Float64List,
                )?))
            }
        }
    };
}

collection!(FlexMap, &str, selected, Map);
collection!(FlexList, usize, child_node, List);

impl FlexMap {
    /// Position in this Map's UTF-8 key order; None if absent.
    pub fn index_of(&self, key: &str) -> Result<Option<usize>> {
        match self.0.index(key) {
            Ok(index) => Ok(Some(index)),
            Err(Error::MissingKey) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn type_at(&self, index: usize) -> Result<FlexType> {
        Ok(self.0.child_node(index)?.ty)
    }

    pub fn is_null_at(&self, index: usize) -> Result<bool> {
        Ok(self.type_at(index)? == FlexType::Null)
    }

    pub fn get_int64_at(&self, index: usize) -> Result<i64> {
        self.0.int(self.0.child_node(index)?)
    }

    pub fn get_float64_at(&self, index: usize) -> Result<f64> {
        self.0.float(self.0.child_node(index)?)
    }

    pub fn get_bool_at(&self, index: usize) -> Result<bool> {
        self.0.boolean(self.0.child_node(index)?)
    }

    pub fn get_map_at(&self, index: usize) -> Result<FlexMap> {
        Ok(FlexMap(
            self.0
                .typed_child(self.0.child_node(index)?, FlexType::Map)?,
        ))
    }

    pub fn get_list_at(&self, index: usize) -> Result<FlexList> {
        Ok(FlexList(
            self.0
                .typed_child(self.0.child_node(index)?, FlexType::List)?,
        ))
    }

    pub fn get_string_at(&self, index: usize) -> Result<FlexString> {
        Ok(FlexString(self.0.typed_child(
            self.0.child_node(index)?,
            FlexType::String,
        )?))
    }

    pub fn get_bytes_at(&self, index: usize) -> Result<FlexBytes> {
        Ok(FlexBytes(
            self.0
                .typed_child(self.0.child_node(index)?, FlexType::Bytes)?,
        ))
    }

    pub fn get_int64_list_at(&self, index: usize) -> Result<FlexInt64List> {
        Ok(FlexInt64List(self.0.typed_child(
            self.0.child_node(index)?,
            FlexType::Int64List,
        )?))
    }

    pub fn get_float64_list_at(&self, index: usize) -> Result<FlexFloat64List> {
        Ok(FlexFloat64List(self.0.typed_child(
            self.0.child_node(index)?,
            FlexType::Float64List,
        )?))
    }

    pub fn contains_key(&self, key: &str) -> Result<bool> {
        match self.0.index(key) {
            Ok(_) => Ok(true),
            Err(Error::MissingKey) => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub fn get_int64_or(&self, key: &str, fallback: i64) -> Result<i64> {
        match self.get_int64(key) {
            Err(Error::MissingKey) => Ok(fallback),
            r => r,
        }
    }

    pub fn key_at(&self, index: usize) -> Result<FlexString> {
        Ok(FlexString(self.0.child(wire::key_node(
            self.0.bytes(),
            self.0.node,
            index,
        )?)))
    }
}

impl FlexString {
    pub fn as_str(&self) -> &str {
        // Owner implementations are internal and immutable after publication.
        std::str::from_utf8(&self.0.bytes()[self.0.node.at..self.0.node.at + self.len()])
            .expect("validated UTF-8")
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.as_str().as_bytes()
    }
}

impl FlexBytes {
    pub fn as_slice(&self) -> &[u8] {
        &self.0.bytes()[self.0.node.at..self.0.node.at + self.len()]
    }
}

impl FlexInt64List {
    pub fn get(&self, index: usize) -> Result<i64> {
        self.0.int(self.0.child_node(index)?)
    }
}

impl FlexFloat64List {
    pub fn get(&self, index: usize) -> Result<f64> {
        self.0.float(self.0.child_node(index)?)
    }
}

struct OwnerMeta {
    ticket: Option<u64>,
    bytes: usize,
    capacity: usize,
    weak: std::sync::Weak<Owner>,
    created_us: u64,
}

fn owners() -> &'static std::sync::Mutex<std::collections::BTreeMap<u64, OwnerMeta>> {
    static O: std::sync::OnceLock<std::sync::Mutex<std::collections::BTreeMap<u64, OwnerMeta>>> =
        std::sync::OnceLock::new();
    O.get_or_init(Default::default)
}

impl Drop for Owner {
    fn drop(&mut self) {
        owners()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

pub(crate) fn catalog(out: &mut crate::debug::Collector) {
    use crate::debug::{edge, id, record};
    let owners = owners().lock().unwrap_or_else(|e| e.into_inner());
    for (n, o) in owners.iter() {
        out.push(record(id("owner",*n),"owner","immutable",serde_json::json!({"bytes":o.bytes,"capacity":o.capacity,"references":o.weak.strong_count(),"created_us":o.created_us,"external_holds":"language views share one handle; Rust views share this owner"}),o.ticket.map(|t|vec![edge("holds",id("storage",t))]).unwrap_or_default()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternative_storage_is_kept_alive_only_by_views() {
        struct Backend(Vec<u8>, Arc<std::sync::atomic::AtomicBool>);
        impl Storage for Backend {
            fn bytes(&self) -> &[u8] {
                &self.0
            }

            fn capacity(&self) -> usize {
                self.0.capacity()
            }
        }
        impl Drop for Backend {
            fn drop(&mut self) {
                self.1.store(true, Ordering::Release)
            }
        }
        let map =
            super::super::build_map(Limits::default(), |m| m.put_string("k", "hello")).unwrap();
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let root = FlexMap(
            View::storage(
                Box::new(Backend(map.wire_bytes().to_vec(), dropped.clone())),
                Limits::default(),
            )
            .unwrap(),
        );
        let child = root.get_string("k").unwrap();
        assert_eq!(root.0.owner.id, child.0.owner.id);
        assert!(root.0.owner.storage.capacity() >= root.wire_bytes().len());
        drop(root);
        assert!(!dropped.load(Ordering::Acquire));
        assert_eq!(child.as_str(), "hello");
        drop(child);
        assert!(dropped.load(Ordering::Acquire));
    }
}
