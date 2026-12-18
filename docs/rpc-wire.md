# RPC：Inline / Shared

本文容量与期限数字均为默认策略，可通过初始化 `resources` 覆盖，完整说明见[带注释配置](../config/runtime.example.jsonc)。接收端独立执行自己的策略；双端配额不同时，超限明确失败，不自动协商扩大配额。固定字段宽度、协议类型和区域对齐仍属于 wire 约束。

Android/macOS 私有实现协议；iOS 不编译数据平面。公共 API、错误和线程约定见 [RPC API](rpc-api.md)。Shared 使用独立导出持有，业务 API 无需选择后端。

## 发现与身份

发现仍使用独立的 `u16be`、1024 字节协议；06 发布 RPC 路由、07 查询 RPC 路由，普通 Endpoint 查询不包含私有路由。发布只允许 Endpoint 的所属会话，重复发布拒绝；会话 EOF 删除路由。RPC 注册先准备 handler，再分配 Endpoint、绑定本地入口并发布私有路由，失败回滚。pathname listener 正常关闭按 inode 清理，显式重启仅清理本实现前缀下已拒绝连接的陈旧 socket，保留活动 listener、普通文件、符号链接与被替换 inode。路由含随机进程实例、短 socket 地址和随机实例密钥，不进入普通 Endpoint 返回值、日志和 Debug。

每个进程一个 listener、每个进程对一个全双工链路。Android abstract 地址使用随机实例后缀；pathname 地址在宿主的私有短目录内，basename 为 6 个字符，不增加 `r.sock` 之外的路径长度要求。禁止 chdir、地址截断、按自报 PID 判断本地。只有当前 Core 中确实存在的 Endpoint 绑定才能选择本地路径。

双端均检查内核 UID 和平台 bootstrap 交付的 32 字节域凭证。Hello/Ack 携带实例与路由，发起方核对发现所得完整路由；实例不等于 PID。域凭证是访问边界，域内成员应由可信平台启动层配置。socket 地址和密钥不提供对域内恶意成员的独立安全隔离。

实例字节序较小的一方建立数据连接；另一方通过 Rendezvous 请求其反向建立。串行拨号与实例表消除同时建连，lookup 完成前握手和链路准备结束。现有链路独立于注册中心；不会因 broker EOF 失效。关闭/恢复均显式执行，旧 Connection 只持有原链路编号和 Endpoint 代次。

## 分帧

所有整数为大端；固定 32 字节头，随后 metadata、body。读取前校验长度；握手读写与部分帧每次 I/O 预算为 5 秒（非阻塞 I/O 与 poll 的绝对期限），空闲连接不超时，不因分段到达而重置预算。

| 偏移 | 字段 |
| --- | --- |
| 0 | `FLRP`，4 字节 |
| 4 | 主版本 u16，当前 1；其他值拒绝 |
| 6 | kind u8 |
| 7 | flags u8，必须 0 |
| 8 | request u64；按发起方向关联，控制帧为 0 |
| 16 | aux u64：能力、剩余毫秒或错误码 |
| 24 | metadata 长度 u32，最多 1024 |
| 28 | body 长度 u32，最多 16 MiB |

能力位 1=Inline（必需）、2=Shared（可选）、4=Debug 控制协议（可选，不代表已授权），采用双方交集。启动时探测共享后端；不可用或任一方关闭 Shared 时使用 Inline，仍受 16 MiB 上限约束。资源耗尽不静默降级或重试。有效能力组合为 1/3/5/7，未知能力拒绝；所有通信端随当前实现同步升级。未知 kind/flags、非法版本/长度/身份使链路终结。

| kind | 用途 |
| --- | --- |
| 1 Hello / 2 Ack / 3 Rendezvous | metadata 为私有 RpcRoute JSON，body 为域凭证，aux=能力位 |
| 4 Request | metadata 为 `[Endpoint规范JSON字符串, method]`；body 为独立 FlexMap；aux 为剩余期限毫秒，0 无期限 |
| 5 Response | body 为经验证的独立 FlexMap，其余为空/0 |
| 6 Error | aux 为非零 u32 错误码（不含 Pending=30），metadata 为空；body 可为错误详情 FlexMap：message / stackTrace 均为 String；无详情时 body 为空 |
| 7 Cancel | request 指定对方收到的请求，其余为空/0 |
| 8 EndpointGone | metadata 为 Endpoint 规范 JSON 字符串，其余为空/0 |
| 9 Goodbye | request/aux=0，无 metadata/body |
| 17 StreamOpen | metadata 为 `[Endpoint, method]`；body 为 FlexMap；aux 为剩余期限 |
| 18 StreamReady / 19 StreamStart | 宣告对端已准备/首次订阅启动，body 为空 |
| 20 StreamData | body 为当前一条 FlexMap；未收到 Accepted 前不得发送下一条 |
| 21 StreamAccepted | 接收语言入口后确认当前消息 |
| 22 StreamEnd | 正常完成，body 为空 |

Shared 新增帧：

| kind | 用途 |
| --- | --- |
| 10 RegionOffer | id=exportId，aux=容量，body=描述符；帧首字节通过 SCM_RIGHTS 附带一个真实 fd |
| 11 RegionAck | id=exportId，其余为空/0；确认接收映射成功 |
| 12 DropExport | id/aux=0，body 为 1～64 个 u64 exportId，支持批量、重复及迟到归还 |
| 13 SharedRequest / 14 SharedResponse | Request/Response 的 metadata、id、aux 语义不变，body 改为共享描述符 |
| 23 SharedStreamOpen / 24 SharedStreamData | StreamOpen/StreamData 使用相同共享描述符 |

Debug 使用 15 DebugRequest（body 为最多 1024 字节查询 JSON）、16 DebugResponse（aux=0 时 body 为最多 12000 字节来源报告，失败时 aux=错误码且 body 为空）；独立 request 编号，metadata 为空。只允许已协商能力且双方明确授权的只读操作；不递归转发。

描述符为五个 u64：`exportId, regionId, generation, offset, length`。当前每次导出独占整块区域，offset 必须为 0；容量按 16 KiB 对齐，最多 16 MiB。验证 ID、代次、实际对象大小、权限、长度及范围后映射，再验证完整 FlexMap；全部通过后才能发布用户视图。导出编号严格递增，描述符仅消费一次。每链路至多 4096 份导出、64 个未消费 Offer；代次历史有界且保留仍被读取的区域。

所有 socket 读取都使用 recvmsg；句柄只能附在 Offer 的首字节，其他位置、多余句柄或 ancillary 截断均关闭句柄并终结链路。发送或接收部分失败由本地 RAII 收敛，绝不把发送方 fd 数字当作接收方 fd。

请求编号在发送锁内分配并递增，重复或倒序请求拒绝。双向编号独立；内部语言请求 token 与 wire 编号分离。发送队列扣除等待时间后写出剩余期限，调用方以自身绝对期限为准；完成时再次检查期限，不能依赖 timer worker 恰好及时运行。

## 状态、线程与预算

Local/Socket 共用准备、启动、取消、期限、完成及上下文退出状态机。未知服务不等待；已知旧 Endpoint 返回 33，已知断连返回 37。请求提交后断连保守返回 38 `OutcomeUnknown`，表示业务可能已执行；无自动重试/重查/旧绑定替换。撤销通知使后续调用立即失败，已接受的调用仍可完成。broker 停止使新发现失败（本地会话为 15 ShuttingDown、远端会话为 6 RegistryUnavailable），现有直连仍可双向调用。

每链路普通发送队列最多 64 帧且总计 32 MiB；Error/Cancel/EndpointGone/Goodbye/RegionAck/DropExport 独立保留 64 帧。队列满返回 13；必须发送的响应或控制消息无法入队时终结链路，使请求有界收敛。取消尚未发送的请求直接移除，避免 Cancel 越过 Request。最多 64 条链路、8 个并发入站握手；进程及 Context/Session 的请求、连接和注册限额见 bootstrap 配置。退休通知仍占注册配额，消费后才可再次注册，避免停滞语言调度器无限积累通知。请求事件依附有界请求表，终结时删除未派发调用事件；完成/退休通知有独立的结构性容量。

接收端在分配前校验每类控制帧的严格长度；清理控制信封使用独立配置上界，不占业务 backing 预算，数据满额仍可读取 Cancel/Ack/DropExport/Error。每链路保留控制队列约束单帧尺寸，Debug 独立 8 帧且单帧最多 12KB；Debug 收集在独立 worker，reader 继续处理清理。

reader/writer 独立；Dart 通知直接 post 到目标 isolate，native handler 在 4 个 RPC worker 中执行，派发队列最多 64 项。native 仍自行决定 UI/actor 调度，并允许并发和重入。派发满终结相关链路；业务必须为可能长期等待的调用设置期限。回调不持 Core/网络锁。Debug 提供链路数量、所属实例和队列容量，不含方法、载荷、路由或密钥。

Inline 接收先验证完整 FlexMap，再发布不可变 Owner。子 Map 作为结果时只序列化可达子树，不能把父对象的无关字段传给对端。取消、迟到完成、上下文退出和断连均结束 Core 的请求持有；业务已取得的视图继续有效。

## 流会话

StreamOpen 检查对端注册类型、路由和请求预算后回复 Ready，但不调用 handler。首次订阅完成安装后发送 Start；取消先到则不启动。每流最多一个待语言接受的 Data；Accepted 不承担 Owner 释放，也不等待用户处理或检查监听者数量。Data/Start 均校验状态，重复启动、未确认时再次 Data、无待确认时 Accepted 视为协议错误。终态仍使用 Error/Cancel 或 StreamEnd；迟到帧丢弃，不重试。

期限包含 Prepared 阶段。终止使未交付数据失效，唤醒语言侧发送者；不等待不合作 handler。完成待领取、停止通知待派发仍计入配额，防止语言入口停滞时无限积累。Debug 的请求资源列出 stream、状态、消息数和 awaiting_handoff，并连接 Context/Owner/Link；停止通知有独立归属记录，不跟踪订阅者。共享区域归还继续使用 DropExport，不以 Accepted 或会话关闭代替。

## 共享存储与退役

Android/Linux 使用 memfd + MAP_SHARED，固定容量并设置 GROW/SHRINK/FUTURE_WRITE/SEAL：只有生产者预先创建的私有写映射可写，接收方不能 write、截断或新建写映射。macOS 在宿主私有目录创建 0600 临时 backing file，打开独立只读 fd 后立即 unlink；生产者保留写映射，接收方验证只读权限。两端属于同应用合作进程，生产者必须遵守只读发布契约；不把可写生产者视为恶意隔离边界。

写入完成并清零尾部后执行 release fence，再发送 Offer 和描述符；接收方使用共享映射的内核一致性与 acquire fence 获取内容。两个方向不阻塞等待 Ack：接收方先验证并排队 Ack，再处理描述符，避免双向大载荷死锁。发送方在写描述符前登记提交；发送失败也只能退役。Ack、提交、最后一次 DropExport 三者齐全才能进入空闲池。

最后一个本地 Owner 结束时归还导出，子视图共享该 Owner；RPC 完成、取消、迟到结果不替代归还。池仅复用已归还的整块区域，代次递增；不会使用跨进程全局引用计数。断连清除本端不再需要的映射/句柄并永久退役旧区域，不覆盖、不截断。对端存续映射及本端保留的视图继续可读，新连接使用新存储。

默认 64 KiB 起自动选择 Shared；堆数据需要复制到共享区，转发收到的数据也重新导出，不承诺零拷贝。共享内存池空闲上限 16 MiB，每链路共享映射/池合计 32 MiB，Core backing 存储总预算 128 MiB。Builder backing、保守计入的条目/帧/key 元数据、typed list 临时描述符、数据 Owner、发送/接收载荷和共享映射都计入本地预算账本；构建元数据预留随 Encoder 结束，不转入数据 Owner。重复子视图不重复计容量。预算不是整个 App RSS 上限。GC 延迟、归还通知丢失只保留占用，超限拒绝新工作，不破坏旧数据。共享创建/映射失败有界失败；控制消息无法发送则终结链路并退役。

宿主内部配置 `resources.storage` 可覆盖 `budget_bytes/session_bytes/idle_bytes/inline_bytes/shared`；字段缺省使用以上值。Debug 的 `storage` 列出 Building/Active/Sending/Receiving/Idle/Retired 容量及所属链路，链路快照列出 region/generation/export 与提交、Ack、归还状态，无正文或凭证。

## 验收入口

`runtime/tests/remote_rpc.rs` 覆盖独立进程与同时建连；`rpc::remote::tests` 覆盖分段、畸形帧、版本、队列和慢读；`rpc::remote::shared::tests` 覆盖真实 fd、映射失败、权限/范围/代次、重复和丢失归还、预算压力与长持有复用。`packages/dart/test/remote_contract.dart` 复用于 Dart JIT/AOT↔Swift helper、macOS 沙箱 App↔继承沙箱 helper、Android Release/R8 App↔私有 Service，覆盖双向、取消/期限、替换/进程重启、broker 停止、结果未知和保留子视图。运行方式沿用 `scripts/verify.py`、`build_acceptance.py`、`smoke_app.py` 与 `android_emulator.py`。

P8 故障/诊断：`runtime/tests/debug.rs`、`rpc::remote::p8_tests` 覆盖非保活分页/图、拒绝权限/缺失/超时、全数据预算下控制通路、队列配额和确定性 ABI/帧变异。`scripts/check_runtime_diagnostics.py --rounds 20` 运行 AddressSanitizer 全套与重复并发/跨进程故障；数据层另开 LeakSanitizer。常驻 worker 的 libtest/TLS 在进程退出前仍存活，整套不将其作为泄漏判据；资源结束由句柄/容量账本断言验证。可选 `--sanitizer thread` 需 nightly rust-src 并重编标准库；框架串行以避免 Darwin 测试间的 TLS/errno 栈复用报告，单项测试仍包含真实并发，无 sanitizer 抑制规则。所有中间输出自动删除，无证据文档。

错误详情沿用数据校验与内存预算，并按 `call.error_message_bytes/error_stack_bytes` 检查字段大小。带正文 Error 使用普通预算与发送队列，仅错误码 Error 仍走独立控制队列；详情发送入队失败降为仅错误码。终态取值即使返回错误，非零 out 也转移一个错误详情 Map 的所有权，绑定必须消费；迟到详情不发布。
