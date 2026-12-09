# 注册中心初始化、存活与退出设计

本文补充[总体设计](detailed-design.md#6-注册中心与服务发现)的 runtime 生命周期；调用协议见 [RPC](rpc-wire.md)。

## 1. 进程所有权与公开入口

三语言共用一份 Rust 动态 Core。`FlexRuntime` 不属于某个 Engine、isolate 或语言对象；`Flex.close()` 只结束该接入，`runtime.shutdown()` 才关闭进程通信。动态库保持装载到进程退出。JNI_OnLoad 只注册符号，不初始化通信。

- 首次 `register/lookup/openContext` 隐式创建默认 **local** runtime，不启动 socket，也不发现其他进程。
- 可在首次通信前调用 `initialize(resources, debug…, crossProcess?)`；重复主动初始化报 ConfigurationConflict，即使参数相同。
- `enableCrossProcess(server/client)` 把已有 local runtime 原地升级；配额、Context、Endpoint、Connection、在途本地调用和数据保持有效。
- App 显式选择 server/client；server 可导出 `ClientConfiguration`，App 经可信私有通路转交。client 不选主、不接管，也不自动恢复连接。
- iOS 仅 local；Android 默认 abstract，macOS pathname 要求 App 提供私有短目录。客户端使用导出地址，不自行猜测。

## 2. 升级状态与互斥

```mermaid
stateDiagram-v2
    [*] --> Uninitialized
    Uninitialized --> Local: 主动或默认惰性初始化
    Local --> Upgrading: 显式指定 server/client
    Upgrading --> Server: server 提交成功
    Upgrading --> Client: client 提交成功
    Upgrading --> Local: 失败回滚
    Local --> Closing: shutdown
    Upgrading --> Closing: shutdown 请求取消并等待回滚
    Server --> Closing: shutdown
    Client --> Closing: shutdown
    Closing --> Closed: 关闭资源和接入
    Closed --> Local: 仅显式 initialize
```

Rust 进程锁决定唯一升级事务，语言层不分别加锁。同一**有效配置**的并发升级等待同一结果，包括失败；成功后再调用无额外作用。目录 canonical 化、默认字段补全后比较配置。角色、凭证、域或地址不同立即报 ConfigurationConflict。无降级、server/client 切换或升级时修改配额；配额更换须完整关闭后显式初始化。

事务保留本地 Catalog，增加一个进程级注册长连接。已有 Endpoint 保留原身份，通过有界 STAGE/COMMIT 整批发布，远端重复名称、配额或鉴权失败不部分发布。成功后新的注册同步发布；Context 关闭撤销其条目。远端长连接 EOF 撤销该进程全部发布，不改变其他进程。

升级持管理锁串行化注册、撤销、发现、Context 创建和关闭；已建立的本地 RPC/数据访问不持该锁，继续工作。失败后关闭临时 listener/连接，保留 local；同批等待者取得相同错误，后续调用可以重试。注册中心启动/退出超时仍由持久 manager 保管租约，未完成回滚时不启动第二份 server。Debug 列出升级、跨进程注册连接和注册中心状态，无凭证。

shutdown 先在状态锁内设置 Closing，阻止新事务；等待正在升级的事务结束，再关闭注册中心、Context、RPC listener/连接。若升级已提交，则按已升级 runtime 正常关闭。回调不在状态/管理锁内执行。完整关闭后被动调用报 ShuttingDown，不意外复活；显式重新初始化生成新注册代次，旧 Context/Connection 不复用。已取得的数据视图继续有效。

## 3. 初始化事务与失败

local 初始化校验并提交资源策略、随机凭证和本地 Catalog。无效配置不更改当前策略。主动同时选择 crossProcess 时，先提交 local，再执行相同升级事务；传输失败仍保留已初始化的 local，调用方可重试升级或显式 shutdown。

server 启动校验私有地址、取得独占租约、创建 listener，专用 Rust/Tokio worker 确认就绪后才进行发布；client 直接握手目标 server。创建 socket 文件不等于就绪。初始化/升级不是硬实时操作：期限限制握手、就绪确认和退出等待，不保证 OS 文件系统与线程创建的绝对耗时。

启动失败请求回滚；未完成回滚的 Catalog 保留在持久 manager 中，通过 rollback_pending 诊断，不能提前释放地址。不会依赖 PID 文件、退出 hook 或客户端 ping 失败判断对端死亡。

## 4. 固定名称、短地址与独占性

固定的是域内逻辑名 `flex.registry`，不是全系统唯一 pathname。平台解析器为同一域提供同一地址，client 不自行猜测目录或拼接服务名。

### 4.1 Pathname 后端

当前实现要求宿主提供**已存在、绝对、canonical、当前 UID 所有且无 group/other 权限**的短目录。目录由可信启动层管理；不能放在其他用户可改写的共享目录中，也不在 runtime 运行期间搬迁或替换它。

目录内使用固定 `r.sock` 和 `r.lock`。地址按当前目标 `sockaddr_un.sun_path` 容量检查字节数，并为 pathname 终止符预留空间，禁止截断。路径过长明确返回 `AddressTooLong`。当前原型不自动选短目录、不支持相对路径回退、不改变进程 cwd；平台适配器负责选择可用短目录或后续实现句柄交付后端。

创建步骤：

1. 使用 `O_NOFOLLOW | O_CLOEXEC` 打开/创建 `r.lock`，创建权限 0600。
2. 检查它是本 UID 的普通文件、链接数为 1，且无 group/other 权限。
3. 尝试非阻塞独占 `flock`；被占用立即返回 `AddressInUse`。
4. **锁文件持久保留，运行中及退出时均不 unlink。** 删除锁文件会让不同进程锁住不同 inode，破坏独占性。
5. 若 `r.sock` 不存在，直接创建；若存在，只考虑本 UID 的 socket。普通文件、symlink 或其他所有者的对象均拒绝处理。
6. 对既有 socket 作非阻塞 connect 探测。只有明确 `ECONNREFUSED` 才视为可回收残留；连接成功或其他不确定状态都保留路径并返回 `AddressInUse`。不以 ping 失败或鉴权失败证明对方已死亡。
7. 再次检查 dev/inode 未改变，才 unlink 残留并 bind。
8. bind 后记录本次 socket 的 dev/inode；退出时仅删除仍匹配的 socket，绝不删除后来的替代物。

这一策略依赖可信私有目录和参与者遵守锁协议，不是对同 UID 恶意进程任意修改目录的防护。非协议 listener 的探测与删除不存在可移植的原子事务，因此不支持其他软件并发争用同一个 pathname。

持锁者最后清理自己拥有的路径，再显式解锁并关闭锁 fd。清理 pathname 是基于 inode 的尽力操作；删除失败不假定目录已空，下次初始化仍执行残留检查。显式解锁也避免并发 fork 到 exec 的短暂 fd 继承延长旧锁生命周期。socket 仍被内核判定存活时，无论原因是什么，都不强行接管。

### 4.2 Abstract 后端

Linux/Android 使用命名 abstract Unix socket，bind 的原子成功决定唯一持有者，无锁文件和残留文件清理。最后一个相关 socket 引用关闭后由内核回收名称。名称仍按平台长度检查，并需域隔离、peer credentials 和凭证验证。

Rust transport 接收已解析 abstract 名称；bootstrap 已统一实现 `flex.registry.` 加 UID/realm SHA-256 前 16 字节摘要的固定短名称生成器。名称不是身份凭证。

## 5. 长连接和服务所有权

每个 client 与注册中心维持长期注册连接。内核 peer credentials 校验必须在接受请求前完成；当前原型两端均要求相同 UID，并用 32 字节域凭证及 realm 验证握手。凭证由可信平台 bootstrap 交付，不能依赖客户端自报 PID，也不能仅用可猜测的域摘要作为凭证。

凭证生成和导入接口仅供内部 bootstrap 使用，Debug 输出固定脱敏；凭证不出现在业务 `register / lookup` 参数或错误文本中。签名、Android 包身份、凭证交付及允许的进程角色检查仍需平台接入补齐。

握手成功后才处理 Register/Lookup/Unregister/Ping。每个 socket 对应一个内部 Session，每条注册记录绑定唯一 Session：

- 重复名称注册报 `DuplicateService`，不覆盖。
- 撤销必须同时匹配名称、Endpoint 身份和所属 Session。
- socket EOF、I/O 错误、异常帧、握手超时或任务取消都会销毁 Session，撤销其全部条目；其他 Session 不受影响。
- 同进程绑定使用 LocalSession 持有相同的 Catalog 所有权语义，无需创建 socket。
- 三语言 context 已映射独立 LocalSession 或远端连接；Engine detach、isolate 退出和 native context 结束只撤销所属条目，清理采用显式上下文结束及语言内部兜底，见 bootstrap 契约。

进程被强杀时，其 fd 由 OS 关闭，服务端在事件循环获得执行机会并观察到 EOF/错误后清理。这里不承诺硬实时检测：进程挂起、线程饿死或对端仍持有继承 fd 时，socket 关闭可能延迟。连接断开表示注册会话结束，不能据此断言进程已死亡。

client 不在断连后自动重放注册或自动重试业务调用。宿主可显式恢复发现并重新注册，获得新的 Endpoint 身份；旧 Connection 不静默绑定同名新服务。

## 6. 正常关闭

只有平台宿主能关闭注册中心；普通客户端和语言业务层不承担这一职责。关闭过程：

1. 在 Catalog 锁内将 `Ready` 改为 `Draining`，这是拒绝新操作的确定边界；已经在线性化点之前完成的操作允许成功。
2. 发出停止通知，I/O 循环停止 accept 并关闭 listener。
3. 取消注册会话任务并等待其析构，关闭 socket、撤销所属条目。当前发现协议没有业务 handler，故不等待业务调用完成。
4. 退出 I/O runtime，确认所有接收任务与 listener 均已结束。
5. 仅删除本次拥有的 pathname socket，然后释放地址锁；abstract 名称由 fd 生命周期管理。
6. 清空剩余本地注册会话和条目，标记 `Stopped`，发送线程完成确认。
7. 宿主 join worker 后返回成功。重复关闭成功且无额外作用。

实现中 worker 的退出 guard 在 listener/runtime/地址租约销毁之后才标记 `Stopped` 并发送确认；即使 worker 提前退出或发生可展开的 panic，也遵守相同清理次序。Core 的 ABI panic 转为 Internal 并标记 faulted，后续命令拒绝继续；worker 回滚状态通过 lifecycle 诊断保留。

如果超过关闭等待预算，返回 `DeadlineExceeded`，实例仍为 `Draining`，worker 继续持有租约。不能为了让 API 看起来已关闭就 detach 后提前删地址、解锁或发布新实例。线程实际退出后才可完成清理、重试关闭或显式重新初始化。

不采用从 worker 强行终止线程的办法。manager 的 Drop 是兜底停止请求；全局静态 manager 在进程退出时不依赖 Rust Drop 一定运行。动态库也不得在尚有 worker/回调执行时卸载，平台集成须将 Core 保持到进程退出。

## 7. 异常退出与恢复

| 事件 | 行为 |
| --- | --- |
| client 进程被杀 | 观察到连接关闭后撤销其 Session 条目，broker 继续服务 |
| host 进程被杀 | OS 回收 fd 和 flock；pathname 可能残留，下一次显式 host 启动按保守规则清理 |
| host 仍存活但事件循环挂住 | 不证明其死亡、不自动夺权；请求按期限失败 |
| App 挂起/进入后台 | 不将其等同退出，不依赖最后回调；移动端优先由长生命周期宿主持有 broker |
| 路径被替换 | 原 host 退出时只清理记录的 inode；不会删除替代 socket |
| 无权限/地址过长/域凭证错误 | 返回明确错误，不换用其他未约定地址 |
| broker 重启 | 新 epoch、空注册表；client 显式恢复注册，旧身份不复用 |

安全恢复不依赖 PID 文件、PID 是否存在、退出 hook、signal handler、`atexit` 或上一次启动留下的“已关闭”标志。

注册中心只承载发现，RPC 直连和数据存储属于其他组件。单独关闭 broker 不应主动结束已建立的 RPC；若整个 host 进程退出，其自身 handler 和直连自然受到进程死亡影响。已有数据视图的有效性由独立 owner 管理，不以 broker Session 销毁为失效条件。此处不增加底层内存释放时机的公开承诺。

## 8. 预算、协议与 Debug

| 配置 | 原型默认值 | 行为 |
| --- | --- | --- |
| 启动就绪等待 | 5 秒 | 超时请求回滚 |
| 握手 / 不完整帧 / 响应写入等待 | 5 秒 | 断开违规或停滞会话 |
| 正常关闭等待 | 5 秒 | 超时保持 Draining |
| 最大 Session 数 | 128 | 含尚未鉴权的连接，防止握手占满无界任务 |
| 全局 Endpoint 数 | 4096 | 超限明确失败 |
| 每 Session Endpoint 数 | 256 | 本地按 Context；远端按进程注册长连接，升级整批也受此限 |
| 发现协议帧上限 | 1024 字节 | 分配正文前校验长度 |

已鉴权空闲长连接可以长期存在；从一个新帧的第一个字节开始，剩余 header 和正文共用完整帧期限，不能通过慢速滴入无限续期。客户端每次交换共用单一截止时间，半帧失败后关闭连接，禁止在已错位的字节流上重试。

当前 bootstrap 协议使用 `u16` 大端长度 + 操作正文，握手版本为 1；提供发现与私有路由发布/查询，不包含方法列表。它与 P6 数据平面分帧、版本及 Inline 能力握手独立，具体格式和限额见 [RPC](rpc-wire.md)；不承载业务数据或共享区域交付。

当前 `snapshot()` 提供状态、epoch、Session 总数、Endpoint 与所属 Session 的一致性快照；快照只复制诊断信息，不延长 Session 寿命，不暴露凭证。内部快照不等同于公开 Debug；公开 Debug 需显式授权。

诊断包含启动/升级错误、耗时、关闭/回滚、Context 归属和有界事件；公开 Debug 支持资源分页、持有图和远程权限控制。诊断信息不加入业务调用参数。

## 9. 验证入口

`python3 -B scripts/verify.py core|apple|android`；平台 App 使用 `build_acceptance.py` 和 `smoke_app.py`。生命周期用例保留在 `runtime/tests/upgrade.rs`、`socket_lifecycle.rs` 与三语言运行时测试中，覆盖惰性并发、配置冲突、真实双向进程 RPC、批量回滚、配额、失败重试、关闭竞态及 listener 地址复用。仅 arm64；iOS 模拟器运行、设备构建，Android 真机、macOS App 运行。
