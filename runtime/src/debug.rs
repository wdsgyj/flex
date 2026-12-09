//! Read-only, bounded metadata collection. No snapshot contains an Arc<View>,
//! address, method name, payload, credential or private route.
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Mutex, OnceLock},
    time::Instant,
};

#[derive(Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub enabled: bool,
    pub remote: bool,
}

#[derive(Clone, Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Query {
    pub action: String,
    pub id: String,
    pub cursor: String,
    pub limit: usize,
    pub source: String,
    pub include_peers: bool,
    pub timeout_ms: u64,
    pub event_after: u64,
}

impl Default for Query {
    fn default() -> Self {
        Self {
            action: "snapshot".into(),
            id: String::new(),
            cursor: String::new(),
            limit: crate::resources::current().diagnostics.default_rows,
            source: String::new(),
            include_peers: false,
            timeout_ms: crate::resources::current().diagnostics.default_timeout_ms as u64,
            event_after: 0,
        }
    }
}

pub(crate) fn now() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START
        .get_or_init(Instant::now)
        .elapsed()
        .as_micros()
        .min(u64::MAX as u128) as u64
}

pub(crate) fn source() -> String {
    crate::bootstrap::shared()
        .instance()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(crate) fn id(kind: &str, n: u64) -> String {
    format!("{kind}:{n}")
}

pub(crate) fn edge(relation: &str, target: String) -> Value {
    json!({"relation":relation,"target":target})
}

pub(crate) fn record(
    id: String,
    kind: &str,
    state: &str,
    attributes: Value,
    mut links: Vec<Value>,
) -> Value {
    let truncated = links.len() > crate::resources::current().diagnostics.resource_links;
    links.truncate(crate::resources::current().diagnostics.resource_links);
    json!({"id":id,"kind":kind,"state":state,"attributes":attributes,"links":links,"linksTruncated":truncated})
}

/// Keep at most a page while scanning independently locked sources. No global
/// consistency is implied; the source epoch and monotonic collection interval say so.
pub(crate) struct Collector {
    after: String,
    exact: Option<String>,
    related: Option<BTreeSet<String>>,
    pub rows: BTreeMap<String, Value>,
    pub total: usize,
    limit: usize,
}

impl Collector {
    fn new(after: &str, exact: Option<&str>, limit: usize) -> Self {
        Self {
            after: after.into(),
            exact: exact.map(str::to_owned),
            related: None,
            rows: BTreeMap::new(),
            total: 0,
            limit,
        }
    }

    pub fn push(&mut self, row: Value) {
        if self.related.as_ref().is_some_and(|set| {
            !set.contains(row["id"].as_str().unwrap())
                && !row["links"].as_array().unwrap().iter().any(|e| {
                    e["relation"] == "holds" && set.contains(e["target"].as_str().unwrap())
                })
        }) {
            return;
        }
        self.total += 1;
        let key = row["id"].as_str().unwrap().to_owned();
        if self.exact.as_ref().is_some_and(|e| e != &key) || key <= self.after {
            return;
        }
        self.rows.insert(key, row);
        if self.rows.len() > self.limit {
            self.rows.pop_last();
        }
    }
}

fn collect(c: &mut Collector) {
    crate::bootstrap::shared().catalog(c);
    crate::rpc::catalog(c);
    crate::data::reader::catalog(c);
    crate::data::abi::catalog(c);
    crate::data::writer::catalog(c);
    crate::memory::catalog(c);
}

#[derive(Default)]
struct History {
    sequence: u64,
    dropped: u64,
    events: VecDeque<Value>,
    errors: BTreeMap<u32, u64>,
}

fn history() -> &'static Mutex<History> {
    static H: OnceLock<Mutex<History>> = OnceLock::new();
    H.get_or_init(Mutex::default)
}

pub(crate) fn event(kind: &str, resource: String, code: u32) {
    let mut h = history().lock().unwrap_or_else(|e| e.into_inner());
    h.sequence = h.sequence.saturating_add(1);
    while h.events.len() >= crate::resources::current().diagnostics.events {
        h.events.pop_front();
        h.dropped = h.dropped.saturating_add(1);
    }
    // Re-bin retained diagnostics when a later initialization lowers the quota.
    let buckets = crate::resources::current().diagnostics.error_buckets as u32;
    if buckets < u32::MAX {
        let excess = h.errors.split_off(&(buckets + 1));
        if !excess.is_empty() {
            let count = h.errors.entry(buckets).or_default();
            for n in excess.into_values() {
                *count = count.saturating_add(n);
            }
        }
    }
    // Bound even unrecognized application error codes.
    if code != 0 {
        let count = h
            .errors
            .entry(code.min(crate::resources::current().diagnostics.error_buckets as u32))
            .or_default();
        *count = count.saturating_add(1);
    }
    let seq = h.sequence;
    h.events.push_back(
        json!({"sequence":seq,"at_us":now(),"kind":kind,"resource":resource,"code":code}),
    );
}

fn events(after: u64) -> Value {
    let h = history().lock().unwrap_or_else(|e| e.into_inner());
    let list: Vec<_> = h
        .events
        .iter()
        .filter(|e| e["sequence"].as_u64().unwrap() > after)
        .take(crate::resources::current().diagnostics.event_page)
        .cloned()
        .collect();
    json!({"items":list,"dropped":h.dropped,"latest":h.sequence,"errors":h.errors})
}

pub(crate) fn validate(q: &Query) -> Result<(), u32> {
    if !matches!(
        q.action.as_str(),
        "snapshot" | "inspect" | "explainRetention"
    ) || q.limit == 0
        || q.limit > crate::resources::current().diagnostics.page_rows
        || q.timeout_ms == 0
        || q.timeout_ms > crate::resources::current().diagnostics.timeout_ms as u64
        || q.id.len() > crate::resources::current().diagnostics.id_bytes
        || q.cursor.len() > crate::resources::current().diagnostics.id_bytes
        || q.source.len() > 32
        || (q.action != "snapshot" && q.id.is_empty())
    {
        return Err(1);
    }
    Ok(())
}

static ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct Active;

impl Drop for Active {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

pub(crate) fn local(q: &Query) -> Result<Value, u32> {
    use std::sync::atomic::Ordering;
    ACTIVE
        .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < crate::resources::current().diagnostics.collectors).then_some(n + 1)
        })
        .map_err(|_| 13u32)?;
    let _active = Active;
    validate(q)?;
    let start = now();
    let mut c = Collector::new(
        &q.cursor,
        (q.action == "inspect").then_some(q.id.as_str()),
        q.limit,
    );
    let data = match q.action.as_str() {
        "snapshot" => {
            collect(&mut c);
            let next = c.rows.last_key_value().map(|(k, _)| k.clone());
            // Fetch one bounded probe to distinguish final pages, without retaining a scan.
            let more = if let Some(last) = &next {
                let mut probe = Collector::new(last, None, 1);
                collect(&mut probe);
                !probe.rows.is_empty()
            } else {
                false
            };
            json!({"resources":c.rows.into_values().collect::<Vec<_>>(),"total":c.total,"nextCursor":if more{next}else{None},"events":events(q.event_after)})
        }
        "inspect" => {
            collect(&mut c);
            let row = c.rows.remove(&q.id);
            json!({"gone":row.is_none(),"resource":row})
        }
        _ => {
            // Reverse holds, then management/creation edges. Bounded graph work;
            // a wide graph is explicitly partial and can be explored with inspect.
            let mut seen = BTreeSet::from([q.id.clone()]);
            let mut root = Collector::new("", Some(&q.id), 1);
            collect(&mut root);
            let mut rows = root.rows;
            let mut partial = false;
            for level in 0..crate::resources::current().diagnostics.graph_depth {
                let before = seen.len();
                let mut scan =
                    Collector::new("", None, crate::resources::current().diagnostics.graph_rows);
                scan.related = Some(seen.clone());
                collect(&mut scan);
                partial |= scan.total > crate::resources::current().diagnostics.graph_rows;
                for (key, row) in scan.rows {
                    if rows.len() >= crate::resources::current().diagnostics.graph_rows
                        && !rows.contains_key(&key)
                    {
                        partial = true;
                        continue;
                    }
                    seen.insert(key.clone());
                    for link in row["links"].as_array().unwrap() {
                        if seen.len() < crate::resources::current().diagnostics.graph_visited {
                            seen.insert(link["target"].as_str().unwrap().into());
                        } else {
                            partial = true;
                        }
                    }
                    rows.insert(key, row);
                }
                if seen.len() == before {
                    break;
                }
                if level + 1 == crate::resources::current().diagnostics.graph_depth {
                    partial = true;
                }
            }
            json!({"resources":rows.into_values().collect::<Vec<_>>(),"partial":partial,"semantics":"holds and capacity; no OS reclamation guarantee"})
        }
    };
    let result = json!({"source":source(),"started_us":start,"collected_us":now(),"atomic":false,"data":data});
    if serde_json::to_vec(&result).unwrap().len()
        > crate::resources::current().diagnostics.response_bytes
    {
        return Err(13);
    }
    Ok(result)
}

pub(crate) fn execute(q: &Query) -> Result<Value, u32> {
    validate(q)?;
    if !crate::bootstrap::shared().debug_permission(false) {
        return Err(5);
    }
    let own = source();
    let local = q.source.is_empty() || q.source == own;
    let mut sources = Vec::new();
    let mut missing = Vec::new();
    if local {
        sources.push(local_collect(q)?);
    }
    #[cfg(all(unix, not(target_os = "ios")))]
    if (q.include_peers && q.source.is_empty()) || !local {
        let (s, m) = crate::rpc::debug_peers(q)?;
        for report in s {
            if serde_json::to_vec(&sources).unwrap().len()
                + serde_json::to_vec(&report).unwrap().len()
                <= 11000
            {
                sources.push(report);
            } else {
                missing.push(json!({"source":report["source"],"code":13}));
            }
        }
        missing.extend(m);
    }
    #[cfg(target_os = "ios")]
    if !local {
        missing.push(json!({"source":q.source,"code":37}));
    }
    if serde_json::to_vec(&sources).unwrap().len()
        > crate::resources::current().diagnostics.response_bytes
    {
        return Err(13);
    }
    Ok(json!({"sources":sources,"missingSources":missing,"complete":missing.is_empty()}))
}

fn local_collect(q: &Query) -> Result<Value, u32> {
    local(q)
}
