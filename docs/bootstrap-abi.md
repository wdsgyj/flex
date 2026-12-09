# Bootstrap / C ABI

仅供宿主与绑定内部使用，权威声明见 [flex_runtime.h](../runtime/include/flex_runtime.h)。数据与本地 RPC 已接入；JSON 只承载 bootstrap/发现元数据，RPC 载荷使用数据句柄。

- 每进程一个 Rust 动态 Core，Dart、Swift、Kotlin 共享。库保持装载到进程退出。
- 默认惰性初始化仅 local；可主动 initialize 配置配额/Debug，再 enableCrossProcess 原地升级 server/client。Core 生成随机凭证；server 导出私有 client 配置，由 App 可信转交。
- 跨进程显式 server/client，无选主、自动接管或业务重试。iOS 仅 local。
- backend：local、pathname、Android abstract。pathname 为私有 canonical 短目录 + `r.sock/r.lock`；不改变 cwd，过长报错。abstract 为 `flex.registry.` + SHA256(`uid:realm`) 前 16 字节十六进制，不充当凭证。
- 连接两端检查内核 UID；Android 只支持同 UID 非 isolated 私有进程，配置通过可信私有通路交付。macOS 宿主负责 sandbox 目录访问。
- 资源输入统一为 `resources`，完整字段、默认值、作用范围和超限行为见[带注释配置](../config/runtime.example.jsonc)。只传需要覆盖的字段；省略使用默认值，未知字段拒绝。
- 首次成功初始化确定进程配置；重复主动初始化报错。升级同有效配置并发共享结果、成功后幂等，冲突报错。修改配额需显式 shutdown/detach 后重新初始化；现有数据视图继续有效，低于已有占用的存储预算会拒绝初始化。local 初始化失败回滚资源配置；crossProcess 失败保留已经提交的 local。
- 整数宽度、整数表示范围、协议类型、共享区域对齐和内核 socket 地址容量属于结构约束。其他容量、工作量、期限和线程池并发数均通过 `resources` 配置；不再把默认值作为不可提高的上限。

| op | 输入 / handle | 结果 |
| --- | --- | --- |
| 1 bootstrap | realm、role、backend、directory、credential、可选预算 | host capability；重复主动初始化报错；null/省略字段使用默认值 |
| 2 open | label | 独立 context handle |
| 3 close | context handle | 幂等撤销所属服务 |
| 4 register / 5 lookup | name + context handle | Endpoint `{name,epoch,sequence}`，无方法列表 |
| 6 unregister | 原 Endpoint + context handle | 拒绝外来/过期身份 |
| 12 broker stop | host capability | 只关闭注册中心；保留 context、handler 与已有直连；恢复前显式 shutdown |
| 7 shutdown | host capability | 显式关闭；超时保留 Draining/地址租约 |
| 8 内部资源快照 | 无 | phase、资源归属、启动/回滚状态、有界事件，无凭证/正文 |
| 9 detach | client | 结束该进程客户端上下文；host 必须用 7 |
| 10 publish RPC | `{name,registration}` + context | 已安装 handler 的发布事务；失败撤销 |
| 11 lookup RPC | name + context | 绑定具体本地 Endpoint 的 Connection handle |
| 14 资源配置 | 无 | 当前生效的完整资源配置，不含凭证 |
| 15 enableCrossProcess | role=server/client、可选 realm/backend/directory/credential | 原地升级；有效配置一致时幂等；无降级 |
| 16 exportClientConfiguration | 无 | 仅 server 返回 client 私有配置；无资源配额 |
| 17 shutdown | 无 | 进程关闭；协调升级与回调；关闭后不被动重启 |
| 13 Debug | action、id、source、cursor、limit、include_peers、timeout_ms、event_after | 有界分页/检查/持有图，需宿主授权 |

context 始终对应 LocalSession；跨进程另加一个进程级长期注册连接（远端 session_endpoints 配额按该进程汇总）。宿主管理 Engine 上下文；Dart 退出监听与 NativeFinalizer、Swift ARC、Kotlin PhantomReference 兜底，进程死亡靠 EOF 撤销。关闭后旧 context/Endpoint 失效；恢复必须显式 bootstrap、创建上下文并注册。数据内存寿命不绑定注册中心，不公开释放/归还池语义。

ABI：固定宽度整数、不透明整数 handle；FlexReply 大小 32、对齐 8，code@0、handle@8、data 指针@16、length@24。回复容量受配置约束；绑定在每次命令或 task take 后调用 `flex_reply_release` 交还所有权。输入默认 8192 字节，可配置。成功为 UTF-8 JSON，错误为 UTF-8 文本，length 不含 NUL。外语指针必须有效、对齐且无冲突访问。启动/发现可能阻塞，三语言包装在 worker 执行。

调用检查 ABI 与宿主预期的 16 字节 Core instance；不同副本返回 19。自定义装载器必须传入预期 instance，不能靠每个库副本自查发现所有副本。Android Dart dlopen 不代替 JNI_OnLoad；后者只 RegisterNatives/保存 JavaVM，失败回滚注册并返回 JNI_ERR。

可选 task：默认最多 128 个，可配置；输入复制，callback 可先于 submit 返回、在 native worker 上执行，不持 Core 锁。take 只消费一次；forget 等待任务与 callback 退出，不取消副作用。callback/user 必须活到 forget 返回；callback 不得抛异常、直接进入 Dart 或 forget 自己。可捕获 Rust panic 转为 16 并使 Core faulted；无效指针、OOM/abort 和外语 unwind 不在恢复承诺内。

错误：1 InvalidConfig、2 ConfigurationConflict、3 AddressInUse、4 AddressTooLong、5 PermissionDenied、6 RegistryUnavailable、7 AuthenticationFailed、8 ProtocolMismatch、9 MalformedMessage、10 DuplicateService、11 ServiceNotFound、12 EndpointGone、13 ResourceExhausted、14 DeadlineExceeded、15 ShuttingDown、16 Internal、17 UnknownTask、18 PendingOrConsumed、19 AbiOrCoreMismatch。

发现协议：`u16be 长度 + 正文`，默认 1～1024 字节，受配置和 u16 表示范围共同约束；hello=`01|version:u16be|credential:32|realm`，成功=`00|epoch:16`。02/03 + name 注册/查询；04 + epoch:16 + sequence:u64be + name 撤销；05 ping。Endpoint 成功返回 `00|epoch|sequence|name`，空成功为 00，错误为 code:u8 + UTF-8 文本。坏帧/超时关闭连接，EOF 撤销所有权。06 发布私有 RPC 路由、07 查询私有 RPC 路由（请求以操作码加 JSON/名称，响应以 00 加 JSON），服务无路由时明确失败。08 STAGE 接收单个 JSON PublishedEndpoint；09 COMMIT 整批原子校验并发布，失败不部分插入；0A ABORT 放弃暂存。暂存与帧大小均有界，EOF 清理暂存及已发布条目。数据平面规格见 [RPC](rpc-wire.md)。该协议不承载 RPC；握手拒绝不匹配的协议标识。

本地请求使用 `flex_rpc_attach / flex_rpc / flex_rpc_event`，见头文件操作表和 [RPC API](rpc-api.md)。FlexRpcEvent 为 32 字节，对齐 8；回调 `(user,request)` 中 request=0 表示接入已结束。Dart 模式投递端口通知，端口关闭安全；绑定收到 ContextClosed 后清理 pending 调用。内部 handle、callback 和数据 retain/release 不属于业务 API。

`flex_command` 统一返回可变长回复；`flex_rpc_event` 把方法 UTF-8 写入调用方按配额准备的缓冲区，容量不足则终结请求并返回资源耗尽。结构中不保留固定文本数组。

`flex_writer_begin` 统一接收单次构建的初始容量，必须为正数；三语言 `initialCapacity` 默认 256。配置快照在 builder/owner 创建时取得，getter 和字段写入不增加 FFI；初始化前使用默认值。Kotlin/Swift bootstrap worker 并发数在下一次提交时更新；Dart worker isolate 由 VM 调度。RPC reader/writer、注册中心循环和 GC 清理线程的角色数量属于执行模型。
