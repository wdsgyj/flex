//! Whole-region leases. A slot is writable only by its producer, and is reused
//! only after Ack + descriptor commit + the receiver's final DropExport.
use super::*;
use crate::{
    data::{
        Limits,
        reader::{Storage, View},
    },
    memory::{Phase, Ticket},
};
#[cfg(any(target_os = "linux", target_os = "android"))]
use std::os::fd::FromRawFd;
use std::{os::fd::OwnedFd, ptr::NonNull};
pub(super) const OFFER: u8 = 10;
pub(super) const ACK_REGION: u8 = 11;
pub(super) const DROP_EXPORT: u8 = 12;
pub(super) const SHARED_REQUEST: u8 = 13;
pub(super) const SHARED_RESPONSE: u8 = 14;
const PAGE: usize = 16384;

fn max_exports() -> usize {
    crate::resources::current().shared.exports
}

#[cfg(test)]
thread_local! {static FAIL_MAP:std::cell::Cell<bool>=const{std::cell::Cell::new(false)};}

struct Mapping {
    ptr: NonNull<u8>,
    capacity: usize,
}

// No mutation is possible through this type. The sole producer uses the private
// Slot write lease, only while the export ledger proves absence of readers.
unsafe impl Send for Mapping {}

unsafe impl Sync for Mapping {}

impl Mapping {
    fn new(fd: &OwnedFd, capacity: usize, write: bool) -> io::Result<Self> {
        #[cfg(test)]
        if FAIL_MAP.with(|flag| flag.replace(false)) {
            return Err(io::Error::from(io::ErrorKind::OutOfMemory));
        }
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                capacity,
                libc::PROT_READ | if write { libc::PROT_WRITE } else { 0 },
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            ptr: NonNull::new(p.cast()).ok_or_else(bad)?,
            capacity,
        })
    }

    fn bytes(&self, len: usize) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), len) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr.as_ptr().cast(), self.capacity);
        }
    }
}

struct Slot {
    region: u64,
    generation: u64,
    mapping: Mapping,
    fd: Arc<OwnedFd>,
    ticket: Ticket,
}

impl Slot {
    fn new(region: u64, capacity: usize, peer: u64, directory: &str) -> io::Result<Self> {
        let ticket = Ticket::new(capacity, Phase::Building, peer)
            .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let (mapping, fd) = {
            let raw = unsafe {
                libc::syscall(
                    libc::SYS_memfd_create,
                    c"flex-region".as_ptr(),
                    libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
                )
            } as i32;
            if raw < 0 {
                return Err(io::Error::last_os_error());
            }
            let fd = unsafe { OwnedFd::from_raw_fd(raw) };
            if unsafe { libc::ftruncate(raw, capacity as libc::off_t) } != 0 {
                return Err(io::Error::last_os_error());
            }
            let mapping = Mapping::new(&fd, capacity, true)?;
            // FUTURE_WRITE preserves only our existing private write mapping.
            // Peers cannot write(), truncate(), or create writable mappings.
            if unsafe {
                libc::fcntl(
                    raw,
                    libc::F_ADD_SEALS,
                    libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL | 0x10,
                )
            } < 0
            {
                return Err(io::Error::last_os_error());
            }
            let _ = directory;
            (mapping, fd)
        };
        #[cfg(target_os = "macos")]
        let (mapping, fd) = {
            use std::os::unix::fs::OpenOptionsExt;
            let mut random = [0; 16];
            getrandom::getrandom(&mut random).map_err(|_| bad())?;
            let name: String = random.iter().map(|b| format!("{b:02x}")).collect();
            let dir = if directory.is_empty() {
                std::env::temp_dir()
            } else {
                directory.into()
            };
            let path = dir.join(format!("m{name}"));
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
                .open(&path)?;
            // Open the receiver's independent read-only capability, then unlink.
            let readonly = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
                .open(&path);
            let unlink = std::fs::remove_file(&path);
            let readonly = readonly?;
            unlink?;
            file.set_len(capacity as u64)?;
            let mapping = Mapping::new(&file.into(), capacity, true)?;
            (mapping, OwnedFd::from(readonly))
        };
        Ok(Self {
            region,
            generation: 1,
            mapping,
            fd: Arc::new(fd),
            ticket,
        })
    }

    fn fill(&mut self, bytes: &[u8]) {
        self.ticket.phase(Phase::Building);
        // No exported/local Views of this slot exist while it is in the idle pool.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.mapping.ptr.as_ptr(), bytes.len());
            std::ptr::write_bytes(
                self.mapping.ptr.as_ptr().add(bytes.len()),
                0,
                self.mapping.capacity - bytes.len(),
            );
        }
        std::sync::atomic::fence(Ordering::Release);
        self.ticket.phase(Phase::Sending);
    }
}

struct Export {
    id: u64,
    slot: Slot,
    committed: bool,
    acked: bool,
    returned: bool,
}

fn describe_export(e: &Export) {
    e.slot.ticket.describe(json!({"region":e.slot.region,"generation":e.slot.generation,"export":e.id,"direction":"send","committed":e.committed,"acked":e.acked,"returned":e.returned,"reason":"await_commit_ack_final_drop"}));
}

struct Incoming {
    mapping: Mapping,
    ticket: Ticket,
    descriptor: Descriptor,
}

struct Received {
    mapping: Mapping,
    _ticket: Ticket,
    state: std::sync::Weak<Mutex<State>>,
    region: u64,
    peer: u64,
    export: u64,
    len: usize,
}

impl Storage for Received {
    fn ticket(&self) -> Option<u64> {
        Some(self._ticket.id())
    }

    fn bytes(&self) -> &[u8] {
        self.mapping.bytes(self.len)
    }

    fn capacity(&self) -> usize {
        self.mapping.capacity
    }

    fn accounted(&self) -> bool {
        true
    }
}

impl Drop for Received {
    fn drop(&mut self) {
        if let Some(s) = self.state.upgrade() {
            mutex(&s).live.remove(&self.region);
        }
        return_export(self.peer, self.export);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Descriptor {
    export: u64,
    region: u64,
    generation: u64,
    offset: u64,
    len: u64,
}

impl Descriptor {
    fn bytes(self) -> Vec<u8> {
        [
            self.export,
            self.region,
            self.generation,
            self.offset,
            self.len,
        ]
        .into_iter()
        .flat_map(u64::to_be_bytes)
        .collect()
    }

    fn parse(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() != 40 {
            return Err(bad());
        }
        let n: Vec<_> = bytes
            .as_chunks::<8>()
            .0
            .iter()
            .map(|b| u64::from_be_bytes(*b))
            .collect();
        if n[0] == 0 || n[1] == 0 || n[2] == 0 || n[3] != 0 || n[4] == 0 || n[4] > max_body() as u64
        {
            return Err(bad());
        }
        Ok(Self {
            export: n[0],
            region: n[1],
            generation: n[2],
            offset: n[3],
            len: n[4],
        })
    }
}

#[derive(Default)]
struct State {
    stopped: bool,
    next: u64,
    high: u64,
    region_high: u64,
    generations: BTreeMap<u64, u64>,
    live: std::collections::BTreeSet<u64>,
    exports: BTreeMap<u64, Export>,
    offers: BTreeMap<u64, Incoming>,
    idle: Vec<Slot>,
    reused: u64,
    offered: u64,
    imported: u64,
}

pub(super) struct Session {
    state: Arc<Mutex<State>>,
    peer: u64,
    directory: String,
    pub enabled: bool,
    pub threshold: usize,
}

impl Session {
    pub fn supported(directory: &str) -> bool {
        Slot::new(0, PAGE, 0, directory).is_ok()
    }

    pub fn new(peer: u64, directory: String, enabled: bool, threshold: usize) -> Self {
        Self {
            state: Arc::new(Mutex::new(State::default())),
            peer,
            directory,
            enabled,
            threshold,
        }
    }

    pub fn export(&self, bytes: &[u8]) -> R<(Frame, Frame)> {
        if bytes.is_empty() || bytes.len() > max_body() {
            return Err(13);
        }
        let mut s = mutex(&self.state);
        if s.stopped {
            return Err(UNAVAILABLE);
        }
        if s.exports.len() >= max_exports() {
            return Err(13);
        }
        let capacity = bytes.len().checked_next_multiple_of(PAGE).ok_or(13u32)?;
        s.next = s.next.checked_add(1).ok_or(13u32)?;
        let export = s.next;
        let mut slot = if let Some(i) = s
            .idle
            .iter()
            .position(|slot| slot.mapping.capacity == capacity)
        {
            s.reused += 1;
            let mut slot = s.idle.swap_remove(i);
            slot.generation = slot.generation.checked_add(1).ok_or(13u32)?;
            slot
        } else {
            // An unsuitable cache must never cause new work to exceed the budget.
            s.idle.clear();
            Slot::new(export, capacity, self.peer, &self.directory).map_err(|_| 13u32)?
        };
        slot.fill(bytes);
        let d = Descriptor {
            export,
            region: slot.region,
            generation: slot.generation,
            offset: 0,
            len: bytes.len() as u64,
        };
        slot.ticket.describe(json!({"region":d.region,"generation":d.generation,"export":d.export,"length":d.len,"direction":"send","committed":false,"acked":false,"returned":false,"request":0,"context":0,"link":self.peer}));
        let mut offer = Frame::control(OFFER, export, capacity as u64);
        offer.body = d.bytes();
        offer.handle = Some(slot.fd.clone());
        let mut descriptor = Frame::control(0, 0, 0);
        descriptor.body = d.bytes();
        s.exports.insert(
            export,
            Export {
                id: export,
                slot,
                committed: false,
                acked: false,
                returned: false,
            },
        );
        s.offered += 1;
        Ok((offer, descriptor))
    }

    pub fn attribute(&self, export: u64, from: Option<u64>) {
        if let Some(from) = from
            && let Some(e) = mutex(&self.state).exports.get(&export)
        {
            crate::memory::copy_attribution(from, e.slot.ticket.id());
        }
    }

    fn recycle(s: &mut State, id: u64) {
        if s.exports
            .get(&id)
            .is_some_and(|e| e.committed && e.acked && e.returned)
        {
            let e = s.exports.remove(&id).unwrap();
            if !s.stopped && e.slot.ticket.phase(Phase::Idle) {
                s.idle.push(e.slot);
            }
        }
    }

    pub fn commit(&self, id: u64) {
        let mut s = mutex(&self.state);
        if let Some(e) = s.exports.get_mut(&id) {
            e.committed = true;
            e.slot.ticket.phase(Phase::Active);
            describe_export(e);
        }
        Self::recycle(&mut s, id);
    }

    pub fn control(&self, mut f: Frame) -> R<Option<Frame>> {
        if !self.enabled || !f.meta.is_empty() {
            return Err(9);
        }
        let mut s = mutex(&self.state);
        match f.kind {
            OFFER => {
                let d = Descriptor::parse(&f.body).map_err(|_| 9u32)?;
                let cap = usize::try_from(f.aux).map_err(|_| 9u32)?;
                if f.id != d.export
                    || d.export <= s.high
                    || cap == 0
                    || cap > max_body().checked_next_multiple_of(PAGE).ok_or(9u32)?
                    || !cap.is_multiple_of(PAGE)
                    || d.len > cap as u64
                    || s.offers.len() >= crate::resources::current().shared.offers
                {
                    return Err(9);
                }
                if s.live.contains(&d.region) {
                    return Err(9);
                }
                if let Some(last) = s.generations.get(&d.region) {
                    if d.generation <= *last {
                        return Err(9);
                    }
                } else if d.region <= s.region_high || d.generation != 1 {
                    return Err(9);
                }
                let fd = f.handle.take().ok_or(9u32)?;
                let mut stat = unsafe { std::mem::zeroed::<libc::stat>() };
                if unsafe { libc::fstat(fd.as_raw_fd(), &mut stat) } != 0
                    || stat.st_size != cap as i64
                    || stat.st_mode & libc::S_IFMT != libc::S_IFREG
                {
                    return Err(9);
                }
                #[cfg(target_os = "macos")]
                if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) } & libc::O_ACCMODE
                    != libc::O_RDONLY
                {
                    return Err(9);
                }
                #[cfg(any(target_os = "android", target_os = "linux"))]
                {
                    let seals = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GET_SEALS) };
                    if seals < 0
                        || seals & (libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | 0x10)
                            != (libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | 0x10)
                    {
                        return Err(9);
                    }
                }
                let ticket = Ticket::new(cap, Phase::Receiving, self.peer)?;
                ticket.describe(json!({"region":d.region,"generation":d.generation,"export":d.export,"length":d.len,"direction":"receive","reason":"pending_descriptor"}));
                let mapping = Mapping::new(&fd, cap, false).map_err(|_| 13u32)?;
                std::sync::atomic::fence(Ordering::Acquire);
                s.high = d.export;
                s.region_high = s.region_high.max(d.region);
                s.generations.insert(d.region, d.generation);
                s.live.insert(d.region);
                if s.generations.len() > crate::resources::current().shared.generation_history {
                    if let Some(id) = s
                        .generations
                        .keys()
                        .find(|id| !s.live.contains(id))
                        .copied()
                    {
                        s.generations.remove(&id);
                    } else {
                        return Err(13);
                    }
                }
                s.offers.insert(
                    d.export,
                    Incoming {
                        mapping,
                        ticket,
                        descriptor: d,
                    },
                );
                drop(s);
                return Ok(Some(Frame::control(ACK_REGION, f.id, 0)));
            }
            ACK_REGION => {
                if f.id == 0 || f.id > s.next || f.aux != 0 || !f.body.is_empty() {
                    return Err(9);
                }
                if let Some(e) = s.exports.get_mut(&f.id) {
                    e.acked = true;
                    describe_export(e);
                }
                Self::recycle(&mut s, f.id);
            }
            DROP_EXPORT => {
                if f.id != 0
                    || f.aux != 0
                    || f.body.is_empty()
                    || f.body.len()
                        > crate::resources::current()
                            .shared
                            .return_batch
                            .saturating_mul(8)
                    || !f.body.len().is_multiple_of(8)
                {
                    return Err(9);
                }
                for id in f
                    .body
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|b| u64::from_be_bytes(*b))
                {
                    if id == 0 || id > s.next {
                        return Err(9);
                    }
                    if let Some(e) = s.exports.get_mut(&id) {
                        e.returned = true;
                        describe_export(e);
                    }
                    Self::recycle(&mut s, id);
                }
            }
            _ => return Err(9),
        }
        Ok(None)
    }

    pub fn import(&self, bytes: &[u8]) -> R<View> {
        let d = Descriptor::parse(bytes).map_err(|_| 9u32)?;
        let mut s = mutex(&self.state);
        let offer = s.offers.remove(&d.export).ok_or(9u32)?;
        if d != offer.descriptor {
            return Err(9);
        }
        offer.ticket.phase(Phase::Active);
        offer.ticket.describe(json!({"region":d.region,"generation":d.generation,"export":d.export,"length":d.len,"direction":"receive","reason":"reader_hold"}));
        s.imported += 1;
        drop(s);
        View::storage(
            Box::new(Received {
                mapping: offer.mapping,
                _ticket: offer.ticket,
                state: Arc::downgrade(&self.state),
                region: d.region,
                peer: self.peer,
                export: d.export,
                len: d.len as usize,
            }),
            Limits::default(),
        )
        .map_err(|e| e as u32)
    }

    pub fn stop(&self) {
        let mut s = mutex(&self.state);
        s.stopped = true;
        crate::memory::retire(self.peer);
        // Drop only our mappings/handles; never truncate or write retired slots.
        s.exports.clear();
        s.idle.clear();
        s.offers.clear();
        s.generations.clear();
        s.live.clear();
    }

    pub fn snapshot(&self) -> Value {
        let s = mutex(&self.state);
        json!({"shared":self.enabled,"exports":s.exports.len(),"receiving":s.offers.len(),"idle_regions":s.idle.len(),"reused":s.reused,"offered":s.offered,"imported":s.imported,
            "export_owners":s.exports.iter().take(crate::resources::current().diagnostics.export_snapshot_rows).map(|(id,e)|json!({"export":id,"region":e.slot.region,"generation":e.slot.generation,"capacity":e.slot.mapping.capacity,"committed":e.committed,"acked":e.acked,"returned":e.returned})).collect::<Vec<_>>()})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{self, FlexType};

    fn session(peer: u64) -> Session {
        Session::new(
            peer,
            std::env::temp_dir().to_str().unwrap().into(),
            true,
            4096,
        )
    }

    fn data(size: usize) -> Vec<u8> {
        data::build_map(Limits::default(), |m| {
            m.put_bytes("payload", &vec![0x5a; size])?;
            m.put_map("child", |m| m.put_string("text", "中文🦀 retained"))
        })
        .unwrap()
        .wire_bytes()
        .to_vec()
    }

    fn pass(offer: &Frame) -> Frame {
        let (mut a, mut b) = UnixStream::pair().unwrap();
        write_frame(&mut a, offer).unwrap();
        read_frame(&mut b, false).unwrap()
    }

    fn drop_frame(id: u64) -> Frame {
        let mut f = Frame::control(DROP_EXPORT, 0, 0);
        f.body = id.to_be_bytes().to_vec();
        f
    }

    fn accept(tx: &Session, rx: &Session, bytes: &[u8]) -> (u64, View) {
        let (offer, descriptor) = tx.export(bytes).unwrap();
        let received = pass(&offer);
        assert_ne!(
            offer.handle.as_ref().unwrap().as_raw_fd(),
            received.handle.as_ref().unwrap().as_raw_fd()
        );
        assert_eq!(
            unsafe { libc::fcntl(received.handle.as_ref().unwrap().as_raw_fd(), libc::F_GETFD) }
                & libc::FD_CLOEXEC,
            libc::FD_CLOEXEC
        );
        let fd = received.handle.as_ref().unwrap().as_raw_fd();
        assert_eq!(unsafe { libc::write(fd, b"x".as_ptr().cast(), 1) }, -1);
        assert_eq!(unsafe { libc::ftruncate(fd, 0) }, -1);
        let write_mapping = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                offer.aux as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        assert_eq!(write_mapping, libc::MAP_FAILED);
        let ack = rx.control(received).unwrap().unwrap();
        tx.control(ack).unwrap();
        tx.commit(offer.id);
        (offer.id, rx.import(&descriptor.body).unwrap())
    }

    #[test]
    fn data_validation_policy_applies_to_inline_and_shared_receive() {
        const FLAG: &str = "FLEX_RECEIVE_VALIDATION_TEST";
        if std::env::var_os(FLAG).is_none() {
            assert!(std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "rpc::remote::shared::tests::data_validation_policy_applies_to_inline_and_shared_receive"])
                .env(FLAG, "1").status().unwrap().success());
            return;
        }
        assert!(!crate::resources::current().data.validate_data);
        let mut bytes = data(5000);
        let text = "中文🦀 retained".as_bytes();
        let at = bytes.windows(text.len()).position(|s| s == text).unwrap();
        bytes[at] = 0xff;
        for validate in [false, true, false] {
            let mut config = crate::resources::Config::default();
            config.data.validate_data = validate;
            let _policy = crate::resources::configure(&config);
            let mut inline = Frame::control(REQUEST, 1, 0);
            inline.body = bytes.clone();
            let received = inline.into_view();
            assert_eq!(received.err(), if validate { Some(25) } else { None });
            let tx = session(70901);
            let rx = session(70902);
            let (offer, descriptor) = tx.export(&bytes).unwrap();
            let ack = rx.control(pass(&offer)).unwrap().unwrap();
            tx.control(ack).unwrap();
            tx.commit(offer.id);
            let received = rx.import(&descriptor.body);
            // Do not read the deliberately malformed nested text in unchecked mode.
            assert_eq!(received.err(), if validate { Some(25) } else { None });
            tx.stop();
            rx.stop();
            assert_eq!(tx.snapshot()["exports"], 0);
        }
    }

    #[test]
    fn real_fd_delivery_child_lifetime_retirement_and_new_storage() {
        let tx = session(70001);
        let rx = session(70002);
        let bytes = data(65536);
        let (_, v) = accept(&tx, &rx, &bytes);
        let child = v
            .typed_child(v.selected("child").unwrap(), FlexType::Map)
            .unwrap();
        drop(v);
        tx.stop();
        rx.stop();
        let next = session(70003);
        let other = data(65537);
        let (offer, _) = next.export(&other).unwrap();
        drop(offer);
        next.stop();
        assert_eq!(child.bytes(), bytes);
        let text = child.selected("text").unwrap();
        assert_eq!(
            &child.bytes()[text.at..text.at + text.len],
            "中文🦀 retained".as_bytes()
        );
        let storage_id = crate::debug::id("storage", child.owner.storage.ticket().unwrap());
        let query = crate::debug::Query {
            action: "inspect".into(),
            id: storage_id.clone(),
            ..Default::default()
        };
        let metadata = crate::debug::local(&query).unwrap();
        assert_eq!(metadata["data"]["resource"]["state"], "retired");
        assert!(metadata["data"]["resource"]["attributes"]["retirement_reason"].is_string());
        let graph = crate::debug::local(&crate::debug::Query {
            action: "explainRetention".into(),
            id: storage_id,
            ..Default::default()
        })
        .unwrap();
        assert!(
            graph["data"]["resources"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["kind"] == "owner")
        );
        assert!(
            crate::memory::snapshot()["phases"]["retired"]
                .as_u64()
                .unwrap()
                > 0
        );
    }

    #[test]
    fn commit_ack_return_order_duplicate_late_return_and_generation_reuse() {
        let tx = session(70011);
        let rx = session(70012);
        let bytes = data(5000);
        let (offer, descriptor) = tx.export(&bytes).unwrap();
        let ack = rx.control(pass(&offer)).unwrap().unwrap();
        let v = rx.import(&descriptor.body).unwrap();
        drop(v);
        // A finalizer can return before the writer records its commit or sees Ack.
        tx.control(drop_frame(offer.id)).unwrap();
        assert_eq!(tx.snapshot()["exports"], 1);
        tx.commit(offer.id);
        assert_eq!(tx.snapshot()["exports"], 1);
        tx.control(ack).unwrap();
        assert_eq!(tx.snapshot()["exports"], 0);
        tx.control(drop_frame(offer.id)).unwrap();
        tx.control(Frame::control(ACK_REGION, offer.id, 0)).unwrap();
        let (next, desc) = tx.export(&data(6000)).unwrap();
        let first = Descriptor::parse(&descriptor.body).unwrap();
        let second = Descriptor::parse(&desc.body).unwrap();
        assert_eq!(first.region, second.region);
        assert_eq!(second.generation, first.generation + 1);
        tx.control(drop_frame(offer.id)).unwrap();
        assert_eq!(tx.snapshot()["exports"], 1);
        rx.control(pass(&next)).unwrap();
        let v = rx.import(&desc.body).unwrap();
        assert_eq!(v.bytes(), data(6000));
        assert!(rx.import(&desc.body).is_err()); // descriptor cannot be replayed
        assert_eq!(tx.snapshot()["reused"], 1);
        tx.stop();
        rx.stop();
        assert_eq!(v.bytes(), data(6000));
    }

    #[test]
    fn batch_returns_are_idempotent_and_idle_retention_is_bounded() {
        let tx = session(70081);
        let rx = session(70082);
        let bytes = data(5000);
        let (a, va) = accept(&tx, &rx, &bytes);
        let (b, vb) = accept(&tx, &rx, &bytes);
        drop(va);
        drop(vb);
        let mut batch = Frame::control(DROP_EXPORT, 0, 0);
        batch.body = [a, b, a].into_iter().flat_map(u64::to_be_bytes).collect();
        tx.control(batch).unwrap();
        assert_eq!(tx.snapshot()["exports"], 0);
        assert_eq!(tx.snapshot()["idle_regions"], 2);
        tx.control(drop_frame(b)).unwrap();
        assert_eq!(tx.snapshot()["idle_regions"], 2);
        tx.stop();
        rx.stop();
    }

    #[test]
    fn descriptor_range_generation_permissions_and_malformed_payload_are_validated() {
        for field in 0..5 {
            let tx = session(70020 + field * 2);
            let rx = session(70021 + field * 2);
            let bytes = data(5000);
            let (offer, mut desc) = tx.export(&bytes).unwrap();
            rx.control(pass(&offer)).unwrap();
            desc.body[field as usize * 8 + 7] ^= 1;
            assert!(rx.import(&desc.body).is_err());
            tx.stop();
            rx.stop();
        }
        let tx = session(70031);
        let rx = session(70032);
        let (mut offer, _) = tx.export(&data(5000)).unwrap();
        offer.aux += PAGE as u64;
        assert!(rx.control(pass(&offer)).is_err());
        assert_eq!(rx.snapshot()["receiving"], 0);
        tx.stop();
        rx.stop();
        let tx = session(70033);
        let rx = session(70034);
        let (offer, desc) = tx.export(&[0xff; 5000]).unwrap();
        rx.control(pass(&offer)).unwrap();
        assert!(rx.import(&desc.body).is_err());
        tx.stop();
        rx.stop();
        let rx = session(70035);
        let fd = std::fs::File::open("/dev/null").unwrap();

        let mut offer = Frame::control(OFFER, 1, PAGE as u64);
        offer.body = Descriptor {
            export: 1,
            region: 1,
            generation: 1,
            offset: 0,
            len: 5,
        }
        .bytes();
        offer.handle = Some(Arc::new(fd.into()));
        assert!(rx.control(pass(&offer)).is_err());
    }

    #[test]
    fn missing_returns_and_delayed_gc_are_bounded_without_reclaiming_readers() {
        let tx = session(70041);
        let rx = session(70042);
        let bytes = data((2 << 20) - 100);
        let mut held = Vec::new();
        let mut returns = Vec::new();
        for _ in 0..16 {
            let (id, v) = accept(&tx, &rx, &bytes);
            returns.extend_from_slice(&id.to_be_bytes());
            held.push(v);
        }
        assert!(tx.export(&bytes).is_err());
        for v in &held {
            assert_eq!(v.bytes(), bytes);
        }
        held.clear(); // simulate lost DropExport: sender must still keep the holds
        assert!(tx.export(&bytes).is_err());
        assert_eq!(tx.snapshot()["exports"], 16);
        // Late batched returns restore admission; only the bounded idle cache stays.
        let mut batch = Frame::control(DROP_EXPORT, 0, 0);
        batch.body = returns;
        tx.control(batch).unwrap();
        assert_eq!(tx.snapshot()["exports"], 0);
        assert!(tx.snapshot()["idle_regions"].as_u64().unwrap() <= 8);
        assert!(
            crate::memory::snapshot()["phases"]["idle"]
                .as_u64()
                .unwrap()
                <= 16 << 20
        );
        tx.stop();
        rx.stop();
    }

    #[test]
    fn long_lived_region_survives_bounded_generation_history_churn() {
        let tx = session(70071);
        let rx = session(70072);
        let bytes = data(5000);
        let other = data(20000);
        let (old, held) = accept(&tx, &rx, &bytes);
        for i in 0..4100 {
            let (id, v) = accept(&tx, &rx, if i % 2 == 0 { &bytes } else { &other });
            drop(v);
            tx.control(drop_frame(id)).unwrap();
        }
        assert!(mutex(&rx.state).generations.len() <= 4096);
        assert_eq!(held.bytes(), bytes);
        drop(held);
        tx.control(drop_frame(old)).unwrap();
        let (_, v) = accept(&tx, &rx, &bytes);
        assert_eq!(v.bytes(), bytes);
        tx.stop();
        rx.stop();
    }

    #[test]
    fn failed_mapping_and_writable_capability_never_publish_an_owner() {
        let tx = session(70061);
        let rx = session(70062);
        let (offer, _) = tx.export(&data(8000)).unwrap();
        let frame = pass(&offer);
        FAIL_MAP.with(|f| f.set(true));
        assert!(rx.control(frame).is_err());
        assert_eq!(rx.snapshot()["receiving"], 0);
        tx.stop();
        rx.stop();
        let tx = session(70063);
        let rx = session(70064);
        let (mut offer, _) = tx.export(&data(8000)).unwrap();
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(std::env::temp_dir().join(format!("flex-map-negative-{}", std::process::id())))
            .unwrap();
        std::fs::remove_file(
            std::env::temp_dir().join(format!("flex-map-negative-{}", std::process::id())),
        )
        .unwrap();
        file.set_len(offer.aux).unwrap();
        offer.handle = Some(Arc::new(file.into()));
        assert!(rx.control(pass(&offer)).is_err());
        assert_eq!(rx.snapshot()["receiving"], 0);
        tx.stop();
        rx.stop();
    }

    #[test]
    fn pending_offer_mapping_survives_sender_close_and_stale_generation_fails() {
        let tx = session(70051);
        let rx = session(70052);
        let bytes = data(8000);
        let (offer, desc) = tx.export(&bytes).unwrap();
        rx.control(pass(&offer)).unwrap();
        tx.stop();
        let v = rx.import(&desc.body).unwrap();
        assert_eq!(v.bytes(), bytes);
        drop(v);
        // Reusing a physical region requires a strictly newer generation.
        let tx = session(70053);
        let rx = session(70054);
        let (id, v) = accept(&tx, &rx, &bytes);
        drop(v);
        tx.control(drop_frame(id)).unwrap();
        let (mut offer, _) = tx.export(&bytes).unwrap();
        let mut d = Descriptor::parse(&offer.body).unwrap();
        d.generation = 1;
        offer.body = d.bytes();
        assert!(rx.control(pass(&offer)).is_err());
        tx.stop();
        rx.stop();
    }
}
