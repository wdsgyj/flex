//! Process-wide resource policy. Defaults live here; wire/ABI layouts are not quotas.
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock, RwLock};

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub storage: crate::memory::Config,
    pub rpc: crate::rpc::Limits,
    pub bootstrap: Bootstrap,
    pub registry: Registry,
    pub data: Data,
    pub transport: Transport,
    pub shared: Shared,
    pub diagnostics: Diagnostics,
    pub call: Call,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Bootstrap {
    /// 进程内 Context 数量上限；达到上限时 openContext 返回 ResourceExhausted。 默认 128。
    pub contexts: usize,
    /// 未 forget 的异步 bootstrap 任务数上限；已完成但未领取的任务仍计数。 默认 128。
    pub tasks: usize,
    /// Kotlin/Swift bootstrap 适配器的并发工作数，默认 2；Dart 工作 isolate 由 VM 调度。
    pub binding_workers: usize,
    /// 单次 bootstrap 请求的 UTF-8 字节上限；初始化请求按本次输入中的配额校验。 默认 8192。
    pub input_bytes: usize,
    /// bootstrap 可变长回复的字节上限。 默认 16384。
    pub result_bytes: usize,
    /// bootstrap 生命周期诊断环形队列容量；满时丢弃最旧事件。 默认 64。
    pub events: usize,
}

impl Default for Bootstrap {
    fn default() -> Self {
        Self {
            contexts: 128,
            tasks: 128,
            binding_workers: 2,
            input_bytes: 8192,
            result_bytes: 16384,
            events: 64,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Registry {
    /// 注册中心同时存活的会话上限；连接认证后仍须通过此配额。 默认 128。
    pub sessions: usize,
    /// 注册中心 Endpoint 总数上限；超限注册返回 ResourceExhausted。 默认 4096。
    pub endpoints: usize,
    /// 单个注册中心会话持有的 Endpoint 数量上限。 默认 256。
    pub session_endpoints: usize,
    /// realm、Context 标签和 Endpoint 名称的 UTF-8 字节上限；名称仍禁止空值与 NUL。 默认 255。
    pub name_bytes: usize,
    /// 发现协议单帧正文上限；双端分别校验，不能超过 u16 帧长度表示范围。 默认 1024。
    pub frame_bytes: usize,
    /// 注册中心 Unix 监听 socket 请求的 backlog；操作系统可以进一步裁剪。 默认 128。
    pub listen_backlog: usize,
    /// 创建注册中心等待就绪的期限，毫秒；超时保留回滚与地址所有权规则。 默认 5000。
    pub startup_ms: usize,
    /// 发现连接认证与单帧收发的期限，毫秒；已认证且没有数据的空闲连接不超时。 默认 5000。
    pub handshake_ms: usize,
    /// 注册中心退出等待排空的期限，毫秒；超时后保持 Draining，不释放仍在使用的地址。 默认 5000。
    pub shutdown_ms: usize,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            sessions: 128,
            endpoints: 4096,
            session_endpoints: 256,
            name_bytes: 255,
            frame_bytes: 1024,
            listen_backlog: 128,
            startup_ms: 5000,
            handshake_ms: 5000,
            shutdown_ms: 5000,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Data {
    /// 单个序列化对象/字符串/字节序列的最大字节数；构建和导入均执行校验。 默认 16777216。
    pub max_bytes: usize,
    /// Map/List 最大嵌套层数；根容器计一层；超限构建或导入失败。 默认 64。
    pub max_depth: usize,
    /// 单个容器的最大元素数；总遍历量另外受 max_work 约束。 默认 1000000。
    pub max_elements: usize,
    /// 构建、验证、单次键查询的工作预算；UTF-8 扫描和键比较按扫描字节计费。 默认 67108864。
    pub max_work: usize,
    /// 每个语言侧 builder 的保守元数据记账上限；同时受进程 storage 预算约束。 默认 268435456。
    pub metadata_bytes: usize,
    /// 进程内数据句柄数上限；子视图共享 owner，不重复计入底层字节容量。 默认 4096。
    pub handles: usize,
    /// 每个线程同时存在的 native callback builder 数量上限；嵌套作用域不另算 builder。 默认 128。
    pub builders_per_thread: usize,
    /// 每个线程同时存在的 language writer 数量上限；线程退出会放弃未完成的 writer。 默认 128。
    pub writers_per_thread: usize,
    /// writer 首次元数据预留与语言绑定增长的最小申请量；实际值不超过 metadata_bytes。 默认 4096。
    pub initial_metadata_bytes: usize,
    /// 是否完整验证数据 wire；默认 false。统一作用于构建发布、导入与跨进程接收。
    pub validate_data: bool,
}

impl Default for Data {
    fn default() -> Self {
        Self {
            max_bytes: 16777216,
            max_depth: 64,
            max_elements: 1000000,
            max_work: 67108864,
            metadata_bytes: 268435456,
            handles: 4096,
            builders_per_thread: 128,
            writers_per_thread: 128,
            initial_metadata_bytes: 4096,
            validate_data: false,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Transport {
    /// 每进程活跃的跨进程 RPC 链路数上限；同进程直调不占此配额。 默认 64。
    pub links: usize,
    /// 同时进行的入站 RPC 握手数上限；超限立即关闭新连接。 默认 8。
    pub handshakes: usize,
    /// RPC Unix 监听 socket 请求的 backlog；操作系统可裁剪。 默认 64。
    pub listen_backlog: usize,
    /// RPC 单帧正文最大字节数；不能超过 u32 长度表示范围。 默认 16777216。
    pub body_bytes: usize,
    /// RPC 单帧元信息最大字节数；双端分别验证。 默认 1024。
    pub metadata_bytes: usize,
    /// 每条链路普通发送队列的累计帧字节数上限，包含帧头和元信息。 默认 33554432。
    pub queue_bytes: usize,
    /// 每条链路普通发送队列的帧数上限；与 queue_bytes 同时执行。 默认 64。
    pub queue_frames: usize,
    /// 每条链路独立控制队列的帧数上限；不受普通数据队列堵塞影响。 默认 64。
    pub control_frames: usize,
    /// native 回调分派队列的批次数上限；满时返回 ResourceExhausted。 默认 64。
    pub dispatch_batches: usize,
    /// 跨进程 native 回调工作线程数；同步同进程调用仍在调用线程执行。 默认 4。
    pub dispatch_workers: usize,
    /// RPC 连接、握手、部分帧读取和单帧写入期限，毫秒；空闲连接不触发。 默认 5000。
    pub io_ms: usize,
    /// RPC 非阻塞监听器无连接时的轮询间隔，毫秒。 默认 5。
    pub accept_poll_ms: usize,
    /// RPC 建链、退出等待进度的轮询间隔，毫秒。 默认 1。
    pub progress_poll_ms: usize,
    /// 启动时最多检查的历史 RPC socket 目录项数；不影响活跃 socket。 默认 4096。
    pub cleanup_entries: usize,
    /// 清理候选旧 socket 时连接探测的期限，毫秒。 默认 1。
    pub cleanup_probe_ms: usize,
}

impl Default for Transport {
    fn default() -> Self {
        Self {
            links: 64,
            handshakes: 8,
            listen_backlog: 64,
            body_bytes: 16777216,
            metadata_bytes: 1024,
            queue_bytes: 33554432,
            queue_frames: 64,
            control_frames: 64,
            dispatch_batches: 64,
            dispatch_workers: 4,
            io_ms: 5000,
            accept_poll_ms: 5,
            progress_poll_ms: 1,
            cleanup_entries: 4096,
            cleanup_probe_ms: 1,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Shared {
    /// 每条链路未退休共享内存 export 数量上限；对端仍引用的 export 不得回收。 默认 4096。
    pub exports: usize,
    /// 每条链路接收后尚未被数据描述符消费的 Offer 数量上限。 默认 64。
    pub offers: usize,
    /// 每条链路用于防止旧共享区域重放的 generation 历史容量；超限结束链路。 默认 4096。
    pub generation_history: usize,
    /// 单个 DropExport 控制帧最多携带的 export ID 数量；每个 ID 占 8 字节。 默认 64。
    pub return_batch: usize,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            exports: 4096,
            offers: 64,
            generation_history: 4096,
            return_batch: 64,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Diagnostics {
    /// 内部资源快照中每类 owner 的最大明细条数；总数计数仍完整。 默认 16。
    pub snapshot_rows: usize,
    /// 内部数据句柄/存储快照的最大明细条数。 默认 32。
    pub data_snapshot_rows: usize,
    /// 每条链路共享内存 export 快照的最大明细条数。 默认 8。
    pub export_snapshot_rows: usize,
    /// 资源诊断事件环形队列容量；满时丢弃最旧事件并累计 dropped。 默认 128。
    pub events: usize,
    /// 每次 debug 查询返回的最大事件条数。 默认 8。
    pub event_page: usize,
    /// 诊断错误直方图的独立数字桶上限；更大的错误码聚合到最后一桶。 默认 64。
    pub error_buckets: usize,
    /// 公开 debug 查询每页最大资源数；超限查询返回 InvalidConfig。 默认 16。
    pub page_rows: usize,
    /// 未指定 debug 页大小时的默认值；必须不大于 page_rows。 默认 12。
    pub default_rows: usize,
    /// 单次 debug 查询允许的最大超时，毫秒。 默认 1000。
    pub timeout_ms: usize,
    /// 未指定 debug 超时时的默认值，毫秒；必须不超过 timeout_ms。 默认 250。
    pub default_timeout_ms: usize,
    /// debug 资源 ID 和游标的最大 UTF-8 字节数。 默认 96。
    pub id_bytes: usize,
    /// 进程内同时运行的 debug 收集器数量上限。 默认 4。
    pub collectors: usize,
    /// explainRetention 的最大图扩展轮数；超过后返回 partial。 默认 8。
    pub graph_depth: usize,
    /// explainRetention 最多保留的资源节点数。 默认 16。
    pub graph_rows: usize,
    /// explainRetention 最多追踪的节点与关联 ID 数量。 默认 32。
    pub graph_visited: usize,
    /// 单个 debug 源响应的最大 JSON 字节数；同时受 RPC/ABI 的适用容量限制。 默认 12000。
    pub response_bytes: usize,
    /// 每条链路独立 debug 发送队列的帧数上限。 默认 8。
    pub queue_frames: usize,
    /// 远程 debug 后台工作队列长度上限；饱和时返回 ResourceExhausted。 默认 8。
    pub worker_jobs: usize,
    /// 远程 debug 后台收集线程数；不在 RPC 读取线程执行收集。 默认 1。
    pub workers: usize,
    /// 同时等待远程 debug 回复的请求数上限。 默认 8。
    pub pending: usize,
    /// 远程 debug 请求正文的最大 JSON 字节数，默认 1024；解析前校验。
    pub request_bytes: usize,
    /// 单个 debug 资源允许的关联边数量上限，默认 8；接收端也执行验证。
    pub resource_links: usize,
}

impl Default for Diagnostics {
    fn default() -> Self {
        Self {
            snapshot_rows: 16,
            data_snapshot_rows: 32,
            export_snapshot_rows: 8,
            events: 128,
            event_page: 8,
            error_buckets: 64,
            page_rows: 16,
            default_rows: 12,
            timeout_ms: 1000,
            default_timeout_ms: 250,
            id_bytes: 96,
            collectors: 4,
            graph_depth: 8,
            graph_rows: 16,
            graph_visited: 32,
            response_bytes: 12000,
            queue_frames: 8,
            worker_jobs: 8,
            workers: 1,
            pending: 8,
            request_bytes: 1024,
            resource_links: 8,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Call {
    /// RPC 方法名最大 UTF-8 字节数；绑定按此值准备接收缓冲区。 默认 256。
    pub method_bytes: usize,
    /// 单次 RPC 可指定的最大期限，毫秒；调用传 0 仍表示不设置期限。 默认 86400000。
    pub timeout_ms: usize,
    /// 没有最近期限时，截止时间后台线程的最长休眠时间，毫秒。 默认 60000。
    pub deadline_idle_ms: usize,
    /// RPC 错误原因的最大 UTF-8 字节数，默认 4096；绑定在字符边界截断，接收端验证。
    pub error_message_bytes: usize,
    /// RPC 远端调用栈的最大 UTF-8 字节数，默认 32768；绑定在字符边界截断，接收端验证。
    pub error_stack_bytes: usize,
}

impl Default for Call {
    fn default() -> Self {
        Self {
            method_bytes: 256,
            timeout_ms: 86400000,
            deadline_idle_ms: 60000,
            error_message_bytes: 4096,
            error_stack_bytes: 32768,
        }
    }
}

fn slot() -> &'static RwLock<Arc<Config>> {
    static SLOT: OnceLock<RwLock<Arc<Config>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(Arc::new(Config::default())))
}

pub fn current() -> Arc<Config> {
    slot().read().unwrap_or_else(|e| e.into_inner()).clone()
}

pub(crate) struct Configuration(Option<Arc<Config>>);

impl Configuration {
    pub fn commit(mut self) {
        self.0 = None;
    }
}

impl Drop for Configuration {
    fn drop(&mut self) {
        if let Some(old) = self.0.take() {
            *slot().write().unwrap_or_else(|e| e.into_inner()) = old;
        }
    }
}

pub(crate) fn configure(config: &Config) -> Configuration {
    let old = std::mem::replace(
        &mut *slot().write().unwrap_or_else(|e| e.into_inner()),
        Arc::new(config.clone()),
    );
    Configuration(Some(old))
}

impl Config {
    pub(crate) fn valid(&self) -> bool {
        if [
            self.bootstrap.contexts,
            self.bootstrap.tasks,
            self.bootstrap.input_bytes,
            self.bootstrap.result_bytes,
            self.bootstrap.events,
            self.registry.sessions,
            self.registry.endpoints,
            self.registry.session_endpoints,
            self.registry.name_bytes,
            self.registry.frame_bytes,
            self.registry.listen_backlog,
            self.registry.startup_ms,
            self.registry.handshake_ms,
            self.registry.shutdown_ms,
            self.data.max_bytes,
            self.data.max_depth,
            self.data.max_elements,
            self.data.max_work,
            self.data.metadata_bytes,
            self.data.handles,
            self.data.builders_per_thread,
            self.data.writers_per_thread,
            self.data.initial_metadata_bytes,
            self.transport.links,
            self.transport.handshakes,
            self.transport.listen_backlog,
            self.transport.body_bytes,
            self.transport.metadata_bytes,
            self.transport.queue_bytes,
            self.transport.queue_frames,
            self.transport.control_frames,
            self.transport.dispatch_batches,
            self.transport.dispatch_workers,
            self.transport.io_ms,
            self.transport.accept_poll_ms,
            self.transport.progress_poll_ms,
            self.transport.cleanup_entries,
            self.transport.cleanup_probe_ms,
            self.shared.exports,
            self.shared.offers,
            self.shared.generation_history,
            self.shared.return_batch,
            self.diagnostics.snapshot_rows,
            self.diagnostics.data_snapshot_rows,
            self.diagnostics.export_snapshot_rows,
            self.diagnostics.events,
            self.diagnostics.event_page,
            self.diagnostics.error_buckets,
            self.diagnostics.page_rows,
            self.diagnostics.default_rows,
            self.diagnostics.timeout_ms,
            self.diagnostics.default_timeout_ms,
            self.diagnostics.id_bytes,
            self.diagnostics.collectors,
            self.diagnostics.graph_depth,
            self.diagnostics.graph_rows,
            self.diagnostics.graph_visited,
            self.diagnostics.response_bytes,
            self.diagnostics.queue_frames,
            self.diagnostics.worker_jobs,
            self.diagnostics.workers,
            self.diagnostics.pending,
            self.call.method_bytes,
            self.call.timeout_ms,
            self.call.deadline_idle_ms,
            self.call.error_message_bytes,
            self.call.error_stack_bytes,
        ]
        .contains(&0)
        {
            return false;
        }
        if self.bootstrap.binding_workers == 0 || self.bootstrap.binding_workers > i32::MAX as usize
        {
            return false;
        }
        if self.diagnostics.request_bytes == 0 || self.diagnostics.resource_links == 0 {
            return false;
        }
        let r = &self.registry;
        let d = &self.data;
        let t = &self.transport;
        let x = &self.diagnostics;
        let millis = [
            r.startup_ms,
            r.handshake_ms,
            r.shutdown_ms,
            t.io_ms,
            t.accept_poll_ms,
            t.progress_poll_ms,
            t.cleanup_probe_ms,
            x.timeout_ms,
            self.call.timeout_ms,
            self.call.deadline_idle_ms,
        ];
        self.storage.valid()
            && self.rpc.valid()
            && self.rpc.stream_sends <= i32::MAX as usize
            && millis.into_iter().all(|ms| {
                std::time::Instant::now()
                    .checked_add(std::time::Duration::from_millis(ms as u64))
                    .is_some()
            })
            && r.frame_bytes <= u16::MAX as usize
            && r.listen_backlog <= i32::MAX as usize
            && t.listen_backlog <= i32::MAX as usize
            && t.body_bytes <= u32::MAX as usize
            && t.metadata_bytes <= u32::MAX as usize
            && d.max_bytes <= isize::MAX as usize
            && d.max_depth <= u32::MAX as usize
            && d.max_work <= isize::MAX as usize
            && d.max_elements <= isize::MAX as usize
            && d.metadata_bytes <= isize::MAX as usize
            && d.initial_metadata_bytes <= d.metadata_bytes
            && x.default_rows <= x.page_rows
            && x.default_timeout_ms <= x.timeout_ms
            && x.graph_rows <= x.graph_visited
            && self.call.method_bytes <= u32::MAX as usize
            && self.call.error_message_bytes <= i32::MAX as usize
            && self.call.error_stack_bytes <= i32::MAX as usize
            && x.error_buckets <= u32::MAX as usize
            && self.shared.return_batch <= (u32::MAX as usize) / 8
            && self.bootstrap.result_bytes <= isize::MAX as usize
            && self.bootstrap.input_bytes <= u32::MAX as usize
            && self
                .rpc
                .requests
                .checked_mul(5)
                .and_then(|n| n.checked_add(self.rpc.registrations))
                .is_some()
    }
}

/// Binding-only snapshot, once per builder/owner, never per field operation.
///
/// # Safety
/// `out` must point to fourteen aligned writable u64 entries, valid for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn flex_resource_limits(out: *mut u64) -> u32 {
    crate::abi::data_boundary(|| {
        if out.is_null() {
            return 1;
        }
        let c = current();
        let d = &c.data;
        let values = [
            d.max_bytes as u64,
            d.max_depth as u64,
            d.max_elements as u64,
            d.max_work as u64,
            d.metadata_bytes as u64,
            d.initial_metadata_bytes as u64,
            c.call.method_bytes as u64,
            c.call.timeout_ms as u64,
            c.diagnostics.default_rows as u64,
            c.diagnostics.default_timeout_ms as u64,
            c.bootstrap.binding_workers as u64,
            c.call.error_message_bytes as u64,
            c.call.error_stack_bytes as u64,
            c.rpc.stream_sends as u64,
        ];
        unsafe {
            std::ptr::copy_nonoverlapping(values.as_ptr(), out, values.len());
        }
        0
    })
}
