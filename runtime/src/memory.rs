//! Process-local capacity ledger. Never uses a shared-memory reference count.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Mutex, OnceLock},
};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// 进程托管存储总容量，默认 128 MiB；超限返回 ResourceExhausted。
    pub budget_bytes: usize,
    /// 单个远程会话存储容量，默认 32 MiB；本地 owner 不计会话配额。
    pub session_bytes: usize,
    /// 池中 idle 容量上限，默认 16 MiB；归还不承诺立即释放物理内存。
    pub idle_bytes: usize,
    /// RPC inline/shared 选择阈值，默认 64 KiB；0 表示尽可能使用 shared。
    pub inline_bytes: usize,
    /// 是否允许共享内存传输，默认 true；不支持的平台自动降级。
    pub shared: bool,
    /// 同时存活的存储记账记录数上限，默认 32768；零字节记录也计数。
    pub records: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            budget_bytes: 128 << 20,
            session_bytes: 32 << 20,
            idle_bytes: 16 << 20,
            inline_bytes: 64 << 10,
            shared: true,
            records: 32768,
        }
    }
}

impl Config {
    pub fn valid(&self) -> bool {
        self.budget_bytes > 0
            && self.budget_bytes <= isize::MAX as usize
            && self.session_bytes > 0
            && self.session_bytes <= self.budget_bytes
            && self.idle_bytes <= self.budget_bytes
            && self.records > 0
    }
}

#[cfg_attr(target_os = "ios", allow(dead_code))]
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Building,
    Active,
    Sending,
    Receiving,
    Idle,
    Retired,
}

struct Record {
    bytes: usize,
    phase: Phase,
    peer: u64,
    created_us: u64,
    detail: Value,
    retirement: Option<&'static str>,
}

struct Ledger {
    config: Config,
    next: u64,
    used: usize,
    session_used: BTreeMap<u64, usize>,
    rejected: u64,
    records: BTreeMap<u64, Record>,
}

impl Ledger {
    fn session_bytes(&self, peer: u64) -> usize {
        self.session_used.get(&peer).copied().unwrap_or(0)
    }

    // Updated under the same lock as admission and records. Local storage (peer
    // 0) has no session quota; never scan unrelated records on the build path.
    fn account(&mut self, peer: u64, old: usize, bytes: usize) {
        self.used = self.used - old + bytes;
        if peer != 0 {
            let total = self.session_bytes(peer) - old + bytes;
            if total == 0 {
                self.session_used.remove(&peer);
            } else {
                self.session_used.insert(peer, total);
            }
        }
    }

    fn insert(&mut self, bytes: usize, phase: Phase, peer: u64) -> Result<u64, u32> {
        let session = self.session_bytes(peer);
        if bytes > self.config.budget_bytes.saturating_sub(self.used)
            || (peer != 0 && bytes > self.config.session_bytes.saturating_sub(session))
            || self.records.len() >= self.config.records
        {
            self.rejected += 1;
            crate::debug::event("storage_budget_rejected", "pool:0".into(), 13);
            return Err(13);
        }
        self.next = self.next.checked_add(1).ok_or(13u32)?;
        let id = self.next;
        self.account(peer, 0, bytes);
        self.records.insert(
            id,
            Record {
                bytes,
                phase,
                peer,
                created_us: crate::debug::now(),
                detail: json!({}),
                retirement: None,
            },
        );
        Ok(id)
    }

    fn resize(&mut self, id: u64, bytes: usize) -> Result<(), u32> {
        let r = &self.records[&id];
        let old = r.bytes;
        let peer = r.peer;
        let extra = bytes.saturating_sub(old);
        let session = self.session_bytes(peer);
        if extra > self.config.budget_bytes.saturating_sub(self.used)
            || (peer != 0 && extra > self.config.session_bytes.saturating_sub(session))
        {
            self.rejected += 1;
            crate::debug::event("storage_budget_rejected", "pool:0".into(), 13);
            return Err(13);
        }
        self.account(peer, old, bytes);
        self.records.get_mut(&id).unwrap().bytes = bytes;
        Ok(())
    }

    fn remove(&mut self, id: u64) -> Option<Record> {
        let r = self.records.remove(&id)?;
        self.account(r.peer, r.bytes, 0);
        Some(r)
    }
}

fn ledger() -> &'static Mutex<Ledger> {
    static L: OnceLock<Mutex<Ledger>> = OnceLock::new();
    L.get_or_init(|| {
        Mutex::new(Ledger {
            config: Config::default(),
            next: 0,
            used: 0,
            session_used: BTreeMap::new(),
            rejected: 0,
            records: BTreeMap::new(),
        })
    })
}

fn lock() -> std::sync::MutexGuard<'static, Ledger> {
    ledger().lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) struct Configuration(Option<Config>);

impl Configuration {
    pub fn commit(mut self) {
        self.0 = None;
    }
}

impl Drop for Configuration {
    fn drop(&mut self) {
        if let Some(old) = self.0.take() {
            lock().config = old;
        }
    }
}

pub(crate) fn configure(config: &Config) -> Option<Configuration> {
    let mut l = lock();
    if !config.valid()
        || l.used > config.budget_bytes
        || l.records.len() > config.records
        || l.session_used.values().any(|n| *n > config.session_bytes)
    {
        return None;
    }
    let old = std::mem::replace(&mut l.config, config.clone());
    Some(Configuration(Some(old)))
}

pub(crate) struct Ticket {
    id: u64,
}

impl Ticket {
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    #[cfg(all(unix, not(target_os = "ios")))]
    pub(crate) fn describe(&self, detail: Value) {
        let mut l = lock();
        let r = l.records.get_mut(&self.id).unwrap();
        for (key, value) in detail.as_object().unwrap() {
            r.detail[key] = value.clone();
        }
    }

    pub fn new(bytes: usize, phase: Phase, peer: u64) -> Result<Self, u32> {
        lock().insert(bytes, phase, peer).map(|id| Self { id })
    }

    pub fn resize(&mut self, bytes: usize) -> Result<(), u32> {
        lock().resize(self.id, bytes)
    }

    pub fn phase(&self, phase: Phase) -> bool {
        let mut l = lock();
        if phase == Phase::Idle {
            let idle: usize = l
                .records
                .values()
                .filter(|r| r.phase == Phase::Idle)
                .map(|r| r.bytes)
                .sum();
            if l.records[&self.id].bytes > l.config.idle_bytes.saturating_sub(idle) {
                return false;
            }
        }
        l.records.get_mut(&self.id).unwrap().phase = phase;
        true
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut l = lock();
        if l.remove(self.id).is_some() {
            crate::debug::event(
                "storage_hold_ended",
                crate::debug::id("storage", self.id),
                0,
            );
        }
    }
}

#[cfg(all(unix, not(target_os = "ios")))]
pub(crate) fn retire(peer: u64) {
    for r in lock().records.values_mut().filter(|r| r.peer == peer) {
        r.phase = Phase::Retired;
        r.retirement = Some("peer_disconnected_reader_may_still_hold");
        crate::debug::event("storage_retired", crate::debug::id("link", peer), 37);
    }
}

pub(crate) fn snapshot() -> Value {
    let l = lock();
    let mut phases = BTreeMap::<String, usize>::new();
    for r in l.records.values() {
        *phases
            .entry(format!("{:?}", r.phase).to_lowercase())
            .or_default() += r.bytes;
    }
    json!({"capacity":l.used,"budget":l.config.budget_bytes,"rejected":l.rejected,"phases":phases,"truncated":l.records.len()>crate::resources::current().diagnostics.snapshot_rows,
        "owners":l.records.iter().take(crate::resources::current().diagnostics.snapshot_rows).map(|(id,r)|json!({"storage":id,"link":r.peer,"capacity":r.bytes,"phase":r.phase})).collect::<Vec<_>>()})
}

pub(crate) fn catalog(out: &mut crate::debug::Collector) {
    use crate::debug::{edge, id, record};
    let l = lock();
    out.push(record("pool:0".into(),"pool","bounded",json!({"capacity":l.used,"budget":l.config.budget_bytes,"idle_budget":l.config.idle_bytes,"session_budget":l.config.session_bytes,"rejected":l.rejected,"record_limit":l.config.records}),vec![edge("managedBy","process:0".into())]));
    for (n, r) in &l.records {
        let state = format!("{:?}", r.phase).to_lowercase();
        let manager = if r.peer == 0 {
            "process:0".into()
        } else {
            id("link", r.peer)
        };
        let mut links = vec![edge("managedBy", manager.clone())];
        if let Some(request) = r.detail["request"].as_u64().filter(|n| *n != 0) {
            links.push(edge("createdBy", id("request", request)));
        }
        if let Some(context) = r.detail["context"].as_u64().filter(|n| *n != 0) {
            links.push(edge("belongsTo", id("context", context)));
        }
        if r.peer == 0
            && let Some(peer) = r.detail["link"].as_u64().filter(|n| *n != 0)
        {
            links.push(edge("managedBy", id("link", peer)));
        }
        out.push(record(
            id("storage", *n),
            "storage",
            &state,
            json!({"capacity":r.bytes,"created_us":r.created_us,"retirement_reason":r.retirement,"attribution":r.detail}),
            links,
        ));
        if r.detail["region"].is_number() {
            let region = id("region", *n);
            out.push(record(
                region.clone(),
                "region",
                &state,
                r.detail.clone(),
                vec![
                    edge("holds", id("storage", *n)),
                    edge("managedBy", manager.clone()),
                ],
            ));
            if r.phase != Phase::Idle {
                let export = format!(
                    "export:{}:{}:{}",
                    r.detail["direction"].as_str().unwrap_or("?"),
                    r.peer,
                    r.detail["export"]
                );
                out.push(record(
                    export,
                    "export",
                    &state,
                    r.detail.clone(),
                    vec![edge("holds", region), edge("managedBy", manager)],
                ));
            } else {
                // Idle is a cache policy, not a promise of returning memory to the OS.
                out.push(record(
                    format!("cache:{n}"),
                    "cache",
                    "idle",
                    json!({}),
                    vec![edge("holds", region), edge("managedBy", "pool:0".into())],
                ));
            }
        }
    }
}

#[cfg(all(unix, not(target_os = "ios")))]
pub(crate) fn attribute(ticket: u64, request: u64, context: u64, peer: u64) {
    if let Some(r) = lock().records.get_mut(&ticket) {
        // Preserve shared-region descriptor/lease metadata.
        r.detail["request"] = json!(request);
        r.detail["context"] = json!(context);
        r.detail["link"] = json!(peer);
    }
}

#[cfg(all(unix, not(target_os = "ios")))]
pub(crate) fn copy_attribution(from: u64, to: u64) {
    let mut l = lock();
    let detail = l.records.get(&from).map(|r| r.detail.clone());
    if let Some(detail) = detail
        && let Some(r) = l.records.get_mut(&to)
    {
        for key in ["request", "context", "link"] {
            if let Some(v) = detail.get(key) {
                r.detail[key] = v.clone();
            }
        }
    }
}

pub(crate) fn metadata(bytes: usize) -> Result<Ticket, u32> {
    let ticket = Ticket::new(bytes, Phase::Building, 0)?;
    lock().records.get_mut(&ticket.id).unwrap().detail =
        json!({"category":"builder_metadata_reservation"});
    Ok(ticket)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn small_ledger() -> Ledger {
        Ledger {
            config: Config {
                budget_bytes: 256,
                session_bytes: 128,
                idle_bytes: 64,
                ..Config::default()
            },
            next: 0,
            used: 0,
            session_used: BTreeMap::new(),
            rejected: 0,
            records: BTreeMap::new(),
        }
    }

    fn check_balances(l: &Ledger) {
        assert_eq!(l.used, l.records.values().map(|r| r.bytes).sum::<usize>());
        let mut expected = BTreeMap::<u64, usize>::new();
        for r in l.records.values().filter(|r| r.peer != 0 && r.bytes != 0) {
            *expected.entry(r.peer).or_default() += r.bytes;
        }
        assert_eq!(l.session_used, expected);
    }

    #[test]
    fn session_quotas_survive_resize_rejection_and_last_hold() {
        let mut l = small_ledger();
        let local = l.insert(80, Phase::Active, 0).unwrap();
        let a = l.insert(96, Phase::Active, 1).unwrap();
        let b = l.insert(64, Phase::Active, 2).unwrap();
        l.resize(a, 112).unwrap();
        assert_eq!(l.resize(b, 65), Err(13)); // Global quota; peer 2 still has room.
        check_balances(&l);
        assert_eq!(l.records[&b].bytes, 64);
        l.resize(local, 0).unwrap();
        assert_eq!(l.resize(a, 129), Err(13)); // Per-peer quota; global has room.
        assert_eq!(l.insert(17, Phase::Building, 1), Err(13));
        check_balances(&l);
        l.resize(a, 32).unwrap();
        l.resize(b, 0).unwrap();
        let c = l.insert(128, Phase::Receiving, 2).unwrap();
        assert_eq!(l.resize(b, 1), Err(13));
        l.remove(c).unwrap();
        // A zero-byte ticket can outlive the last charged ticket of its peer.
        l.resize(b, 128).unwrap();
        check_balances(&l);
        for id in [local, a, b] {
            l.remove(id).unwrap();
        }
        check_balances(&l);
        assert_eq!(l.used, 0);
        assert!(l.session_used.is_empty());
    }

    #[test]
    fn mixed_peer_lifecycles_keep_exact_admission_balances() {
        let mut l = small_ledger();
        let mut seed = 7u64;
        for _ in 0..5000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let bytes = (seed >> 32) as usize % 96;
            let peer = (seed >> 48) % 5;
            let id = l
                .records
                .keys()
                .nth((seed as usize >> 8) % l.records.len().max(1))
                .copied();
            match (seed % 3, id) {
                (0, Some(id)) => {
                    l.remove(id);
                }
                (1, Some(id)) => {
                    let _ = l.resize(id, bytes);
                }
                _ => {
                    let _ = l.insert(bytes, Phase::Active, peer);
                }
            }
            check_balances(&l);
            assert!(l.used <= l.config.budget_bytes);
            assert!(
                l.session_used
                    .values()
                    .all(|n| *n <= l.config.session_bytes)
            );
        }
    }

    #[test]
    fn budget_rejects_without_destroying_held_storage() {
        let t = Ticket::new(4096, Phase::Active, 0).unwrap();
        assert!(Ticket::new(usize::MAX, Phase::Building, 0).is_err());
        assert!(snapshot()["capacity"].as_u64().unwrap() >= 4096);
        drop(t);
    }
}
