# Flex 完整实现计划与状态

状态基线：2026-12-09。范围以[详细设计](detailed-design.md)和[注册中心生命周期设计](registry-lifecycle.md)为准。

**当前位置：P0～P9 已完成，R6 本地 SDK 交付通过。** 1.0.0 发布包、当前接口契约与可复现基准已落地；平台覆盖及限制见[发布说明](release.md)。 已支持三语言统一 Debug、资源持有追踪、有界预算及自动 Inline/Shared RPC。用法见[数据 API](data-api.md)、[RPC API](rpc-api.md)与[Debug](detailed-design.md#12-debug-与可观测性)。

新增范围（2026-12-09）：真实 DM↔Flutter 已在 macOS arm64 Release 沙箱 App 中通过。DM Dart 3.14.2 / Flutter Dart 3.9.2 为同进程独立 VM，共用 Core；覆盖双向/回调、256 KiB 数据、32 并发、取消/期限、DM 正常关闭 VM 后 Flutter 及数据存续、请求/连接清零。入口 scripts/verify_dm.py；仅使用现有 DM SDK，不修改 DM 工程。相同端口号另有 native 契约测试。移动端、VM 重建/强制退出/动态库卸载及通用宿主退出屏障尚未验收。约束见[独立 Dart VM](detailed-design.md#83-独立-dart-vm-与-dm-接入)。

新增范围：runtime 惰性 local、单次主动初始化、server/client 原地升级已完成。Rust 全量、三语言 JIT/AOT/API、Android arm64 真机、iOS arm64 模拟器与设备构建、macOS App、DM↔Flutter、ASan/TSan 已通过；并发共享结果、冲突、整批回滚、配额、关闭竞态及故障唤醒用例保留在测试中。契约见[生命周期](registry-lifecycle.md)。

新增范围：Kotlin 使用标准协程 suspend API、结构化 handler scope 与调用取消；Dart App 默认加载 Android 固定库名及 Apple process 符号，保留 CLI 显式路径。Android 真机基准同步输出进程内 / MethodChannel / 跨进程及容量对照；契约见 [RPC API](rpc-api.md)，数值见[性能](data-api.md#最新构建与-rpc-性能)。

本文记录完整设计 的实施依赖、交付物和验收条件。阶段以验收证据推进；不按代码行数或任务数量计算完成百分比。没有完成平台集成的能力不能因 Rust 测试通过而标为交付。

新增单向流式 RPC（2026-12-17，已完成）：三语言 `registerStream / openStream / close`、异步 output、广播且无 replay；Rust 单条交付握手，复用本地/Inline/Shared、期限、错误和 Debug 配额。Rust 全量、Dart JIT/AOT、Swift、Android arm64 真机、iOS arm64 模拟器、macOS Release App 及 Android/macOS 的 DM↔Flutter 独立 VM 验收通过；覆盖惰性启动、并发发送、配额、取消、期限、异常、进程退出和消息存续。详细契约及测试入口见 [RPC API](rpc-api.md#单向流式-rpc) 与 [wire](rpc-wire.md#流会话)。

## 1. 状态规则与 当前边界

| 标记 | 含义 |
| --- | --- |
| 已完成 | 本项实现及其约定范围内的验证已完成；不代表所属阶段完成 |
| 部分完成 | 有代码或验证，但仍缺交付物或验收证据 |
| 未开始 | 没有对应实现；设计草案不算实现 |
| 阶段通过 | 该阶段全部强制验收项通过，并记录平台、构建模式和结果 |

当前设计包含三语言数据 API、同进程双向 RPC、Android/macOS 跨进程 RPC、共享存储、生命周期、调试与动态库交付。iOS 始终仅支持同进程。

实施必须保持的约束：

- Rust Core 每进程一份动态库实例；Kotlin/JVM、Swift、Dart 共享 Core 代码和所在进程的实例。
- 业务入口使用 `registerCall / registerStream / lookup / FlexConnection`，不要求 `connect` 或填写内部上下文 ID。
- RPC 参数与结果为 `FlexMap`，不提供公共 Dynamic Value；Map 仅 String key，重复 key 报错。
- 三语言主要数据 API、类型和错误语义一致，异步语法遵循各语言习惯。
- 不公开 Document、数据内存释放/归还池操作，不承诺零拷贝或回收时机。
- Dart→native 支持 `FutureOr`；native→Dart 始终异步；注册不隐式绑定事件循环。
- 已知不可用立即失败；无自动业务重试、自动选主、旧 Connection 透明重绑定。
- 普通发现不提供方法清单，Debug 不默认泄露载荷、凭证或方法清单。

当前设计不包含输入流/双向流式 RPC、iOS 跨进程、跨第三进程直接转交收到的共享区域、分布式对象系统或自定义 schema/数值 key 格式。

## 2. 阶段总览

| 阶段 | 交付目标 | 依赖 | 当前状态 |
| --- | --- | --- | --- |
| P0 | 范围、架构和验收基线 | 无 | 阶段通过：契约样例、支持矩阵、工具链与依赖许可基线 |
| P1 | 注册中心平台接入与生命周期闭环 | P0；最终验收需 P2 最小桥接 | 阶段通过：三平台 App、上下文与独立进程生命周期验收 |
| P2 | C ABI、动态库装载与三语言接入骨架 | P0；与 P1 接入交替推进 | 阶段通过：arm64 动态交付、ABI/JNI、三语言包装与 CI |
| P3 | FlexBuffers 数据核心及内部 Owner | P2 最小 ABI；格式评估可先做 | 阶段通过：自有兼容子集、输入验证、Owner、数据 ABI 与互通 |
| P4 | 三语言数据 API 与 Map 查询优化 | P3、P2 | 阶段通过：三语言 API/Owner、共享语料、AOT 分配与性能基线 |
| P5 | 同进程双向 RPC 与线程/请求状态机 | P1、P2、P4 | 阶段通过：三语言本地双向 RPC、请求状态机与退出验收 |
| P6 | Android/macOS 跨进程 Inline RPC | P5；P1 远端发现接入 | 阶段通过：认证直连、Inline RPC、背压及平台故障/恢复验收 |
| P7 | 共享存储、导出持有与异常退役 | P3 Owner、P6 | 阶段通过：真实句柄/映射、独立导出持有、可退役池与容量预算 |
| P8 | 完整 Debug、资源预算与故障收敛 | 从 P1 开始逐阶段接入；最终验收需 P7 | 已完成 |
| P9 | 性能验证、验收矩阵与 本地发布 | P1–P8 | 阶段通过：Release AOT 基准、接口一致性、1.0.0 本地 SDK |

执行主线：`P1/P2 → P3 → P4 → P5 → P6 → P7 → P9`。P0 决策收敛和 P8 观测/故障验证贯穿主线，不能等到最后再补。

## 3. 分阶段任务与验收

### P0 — 实施基线和交付规则

交付目标：把已确认方向转成可以跨语言、跨后端复用的契约与测试样例。

- [x] **P0.1** 总体架构、公开 API 方向、线程/内存语义、错误和默认预算草案。
- [x] **P0.2** 注册中心初始化、独占启动、会话、关闭及异常恢复设计。
- [x] **P0.3** 建立共享数据样例和 RPC 契约用例目录；之后三语言和两个传输后端复用。
- [x] **P0.4** 固化最低 OS/Android API、Flutter/Dart、Kotlin/JVM、Swift 和 CPU 架构支持矩阵；标明测试设备与部署限制。
- [x] **P0.5** 固化 Rust 工具链、依赖来源/版本策略、上游 FlexBuffers crate/commit 和许可清单；已固定 Rust 1.100.1、Cargo.lock 与 FlexBuffers v25.12.19 格式参考；P3 自行实现兼容子集，产品不集成完整上游库。

验收：每项公共语义有明确预期；C ABI、发现/RPC 协议和语言 API 只维护当前设计并同步升级；数据支持集继续验证上游互操作。具体编码分别在 P2/P3/P6 定稿。

### P1 — 注册中心平台接入与生命周期闭环

已实现且经过 macOS Rust 测试的核心：

- [x] **P1.0a** 进程内 Catalog、会话归属、重复注册拒绝、严格撤销与配额。
- [x] **P1.0b** manager 串行初始化/关闭、重复主动初始化报错、同有效配置升级幂等、配置冲突、新 epoch、旧会话隔离。
- [x] **P1.0c** pathname 独占锁、活动 listener 保护、残留 socket 恢复、inode 清理保护。
- [x] **P1.0d** worker 就绪确认、握手验证、有界帧、超时、EOF 撤销、Draining 退出顺序。
- [x] **P1.0e** host/client 子进程强杀恢复、关闭超时仍保持地址所有权的故障测试。

已完成的平台接入：

- [x] **P1.1** 平台 bootstrap 契约：host/client 角色、域配置、固定逻辑名解析、短地址、可信凭证交付及冲突报告。禁止每个语言绑定各自生成一套配置。
- [x] **P1.2** 将实际 Engine/isolate/native 上下文映射到独立注册所有者；上下文退出只撤销自己的服务。
- [x] **P1.3** 平台身份和访问策略：Android 进程角色/包身份及 SELinux 可用性；macOS 沙箱与目录访问；iOS 强制进程内后端。
- [x] **P1.4** 可诊断的初始化失败与未完成回滚：保存失败阶段、最近错误、耗时、Draining 与资源所有者；覆盖 worker 提前退出和启动超时回滚。
- [x] **P1.5** 绑定调用方使用异步 bootstrap/发现；现有阻塞 RegistryClient 仅留内部 worker/测试用途。
- [x] **P1.6** Android abstract 与 pathname 实机测试、macOS 打包 App 的实际目录测试、iOS App 内多绑定初始化/退出测试。
- [x] **P1.7** 平台宿主显式关闭和显式恢复流程；恢复不重放业务调用、不替换旧 Connection；不依赖退出回调必达。

验收：实际 App 中多语言/多 Engine 初始化共享同一 Core；host/client 并发启动不产生双 host；一方异常退出、启动失败、部分握手、关闭超时、旧实例迟到清理均符合生命周期契约。iOS/Android 的 cargo check 只作为编译证据。

### P2 — C ABI 和动态库接入骨架

已经实现统一 C ABI、异步 bootstrap 包装、动态库交付与平台 App 验收。`rlib` 仅用于 Rust 内部测试，不作为业务绑定交付路径；三平台只交付 arm64，iOS 包含设备和模拟器两个 slice。契约见 [bootstrap 与 ABI](bootstrap-abi.md)。

- [x] **P2.1** 统一 C 头文件：固定宽度结构、opaque handle、错误返回、ABI/实例检查、bootstrap 和上下文入口。区分绑定内部 retain/release 与业务 API，不暴露 Rust 布局。
- [x] **P2.2** ABI 安全边界：参数/handle 校验、一次完成 token、回调持有、异常/panic 转换；不让外语异常跨 ABI 展开，不持全局锁进入 handler。
- [x] **P2.3** Apple 动态 framework/XCFramework 构建、真机/模拟器 slice、macOS dylib/framework、导出清单、rpath、签名嵌入与 dSYM。
- [x] **P2.4** Android `libflex_runtime.so`、AAR 与宿主接入骨架、`JNI_OnLoad`/`RegisterNatives`、JavaVM 管理、ELF 导出与 R8 consumer rules。
- [x] **P2.5** Dart FFI、Swift 桥接和 Kotlin JNI 最小包装；验证不同装载顺序及多 Engine 不重复加载 Core。
- [x] **P2.6** 建立 CI：Rust fmt/clippy/test、目标编译、release 导出校验与平台 smoke test；后续功能进入同一流水线。

验收：release+LTO/strip 后 Dart/Swift 调用同一 C ABI；Android R8 后 JNI 注册成功，FFI 符号仍存在。iOS 模拟器运行 release Rust Core，设备 Release App 已链接；当前无连接的 iPhone，不把设备运行或分发签名计为本次证据。ABI 不匹配、JNI 注册失败或检测到多 Core 实例时明确初始化失败。JNI_OnLoad 不阻塞启动 broker。

### P3 — FlexBuffers 数据核心与内部 Owner

- [x] **P3.1** 评估 Rust 上游实现并记录版本/许可、reader/builder 开销、验证能力；默认保持 FlexBuffers 格式兼容。任何格式修改须另记兼容决策后才实施。
- [x] **P3.2** 实现只读 Map/List/String/Bytes/数值列表 reader，和构建回调内有效的 builder；标量严格类型访问。
- [x] **P3.3** 统一缺失/null、数值边界、UTF-8/key 排序、空 key、NUL 拒绝、重复 key 报错等规则；明确 typed list 支持集。
- [x] **P3.4** 验证外部输入：边界/偏移/宽度溢出、嵌套、循环或异常引用、重复 key、大小/遍历预算；有效消息验证后按需访问。
- [x] **P3.5** 内部 Storage/Owner 接口：构建期可增长、发布后不可修改，子视图保活，后端可替换堆或映射；不要求先实现池化。
- [x] **P3.6** ABI 数据访问与所有者入口、错误码；公共接口不出现通用动态载荷对象。

验收：固定互通样例与至少一个独立上游实现交叉读写；畸形输入/模糊测试无越界或失控分配；根对象消失后子视图仍有效；builder 逃逸或构建完成后修改明确失败。类型支持子集之外的合法上游数据明确报不支持，不静默窄化。

### P4 — 三语言数据 API 与 key 查询优化

- [x] **P4.1** Dart/Swift/Kotlin 统一 `buildMap / putX / addX / getX`、Map/List 嵌套、严格 getter 与一致错误；只保留必要的语言语法差异。
- [x] **P4.2** 语言内部 Owner：Dart NativeFinalizer/外部内存记账、Swift ARC、Kotlin 清理机制；子视图共享 owner，不在每次 getter 上执行原生 token retain/release。
- [x] **P4.3** Dart Map ASCII 直接比较、Unicode 流式 UTF-8 比较、可复用 FlexKey、缓存索引元数据、成功路径不构建诊断字符串。
- [x] **P4.4** Swift 连续 UTF-8 借用及非连续字符串回退；Kotlin UTF-16 ASCII 快路径与 Unicode 流式比较；不构建整份语言 Map 或 key 字符串集合。
- [x] **P4.5** 按索引访问/遍历和 typed list 路径；根据实测选择 FFI/JNI 批量入口或语言侧安全读取，保持单一格式契约和 Owner。
- [x] **P4.6** 三语言共享查询语料：ASCII、前缀、未命中、空 key、组合字符、emoji、非法 surrogate；所有语言使用同一字节匹配规则。

验收：三语言通过同一数据与错误契约测试；Dart release/AOT 测量普通 String 与预创建 FlexKey 路径，分别报告编码临时数组、包装对象及最终字符串转换分配。优化目标是减少分配和复制，不能仅凭算法推导宣称零分配。此阶段开始保存数据访问性能基线。

### P5 — 同进程双向 RPC

- [x] **P5.1** Endpoint handler、Registration、FlexConnection 绑定和注册发布事务；handler 准备好再公开，失败撤销，不残留半注册入口。
- [x] **P5.2** 请求状态机：提交前可见、一次完成、同步成功/错误/异步 Pending、抢先完成、重复完成和迟到完成处理。
- [x] **P5.3** Dart→native 同线程入口与 `FutureOr<FlexMap>`；native→Dart 始终投递目标 isolate；Dart 完成回 native 的底层回调快速返回。
- [x] **P5.4** Kotlin immediate/async handler 适配与 suspend 调用；Swift immediate/async handler 适配与 async throws；JNI 线程附着、Swift actor 隔离和异常转换。
- [x] **P5.5** 无全局 handler 锁的并发与重入；耗时/主线程调度由 native 业务选择，不阻塞等待当前 isolate。
- [x] **P5.6** 协作取消、期限、结构化错误、UnknownMethod、明确失败原因；注册撤销/上下文结束/连接不可用的不同处理。
- [x] **P5.7** 参数结果 Owner 保活、语言上下文退出、多个 Engine/isolate 并存、hot restart 和回调失效清理。

验收：Android Dart↔Kotlin、Apple Dart↔Swift 双向完整调用；全部结果为 FlexMap。同步、异步、抢先完成、取消/完成竞争及 isolate 退出不重复完成或留下悬空回调。lookup 后立即撤销可正确失败；撤销不破坏已取得的数据，不自动绑定同名新服务。

通过 P5 才标记“同进程 alpha”，此前的 ABI smoke test 或纯 Rust 调用不算端到端 RPC 可用。

### P6 — 远端发现与跨进程 Inline RPC

- [x] **P6.1** 定稿 RPC 分帧/版本/能力/期限/错误规格，明确与现有发现原型协议的关系和迁移方式；不误用现有 `u16` 发现帧作为完整 RPC 格式。
- [x] **P6.2** 远端 Endpoint 路由信息、身份绑定、发现撤销/变更；实现平台私有地址或 broker 交付句柄中的一种可验证路径，不把对端自报 PID 当本地判断依据。
- [x] **P6.3** 进程对直连复用、双向握手和同时建连消重；lookup 内部准备链路，业务 API 不出现 connect 或传输选项。
- [x] **P6.4** Request/Response/Error/Cancel/EndpointGone/Goodbye，部分读写、有界队列、全双工请求关联；最初载荷全部 Inline。
- [x] **P6.5** 与本地相同的请求状态机、已知失败快速返回、超时和迟到结果清理；执行后断连可表达结果未知，不自动重试。
- [x] **P6.6** Android 多进程 App 与 macOS 辅助进程示例；验证权限/沙箱、broker 单独退出、handler 进程死亡及显式恢复。

验收：同一套 RPC 契约在 Local/Socket 上通过；broker 停止后既有直连仍可工作，新的发现明确失败；旧 Connection 不偷换目标；慢消费者、队列满、部分写入/关闭、不同协议版本均有界失败。iOS 产物不启用跨进程能力。

### P7 — 共享存储与异常退役

- [x] **P7.1** Android/macOS backing object、映射及 fd/平台句柄交付；验证接收失败和 backing 存续，不传递发送方 fd 数字充当接收方句柄。
- [x] **P7.2** RegionOffer/Ack、区域/范围/代次校验、读写权限与发布顺序；接收方验证完成前不发布用户视图。
- [x] **P7.3** exportId 持有台账、发送提交点、DropExport、批量归还、重复/迟到通知幂等；RPC 完成与数据寿命分离。
- [x] **P7.4** 断连退役：对端仍可能读取时禁止覆盖、截断或复用旧区域；本地和远端已有视图继续有效。
- [x] **P7.5** Inline/Shared 自动选择、堆数据转共享的必要复制与不支持能力时的明确后端策略；业务 API 保持一致。
- [x] **P7.6** 在非池化正确性通过后增加可退役池代次、复用和空闲容量限制；不引入跨进程全局原子引用计数。
- [x] **P7.7** 活跃/构建中/发送中/空闲/退役容量记账、GC 延迟压力与超预算拒绝。

验收：强杀、正常断连但继续读取、子视图长期保留、映射失败、通知丢失和重复归还均不破坏已发布数据；资源增长受预算控制；大载荷不会因优化绕过输入验证。禁止用破坏旧数据的方式回收预算。

### P8 — 全程观测、资源预算与故障收敛

本阶段从 P1 起实施，每次新增一种资源就同时增加快照、所有权和终结路径。

- [x] **P8.0** Rust 注册表快照：phase、epoch、Session 数、Endpoint 及所属关系，凭证脱敏；部分会话/注册容量限制。
- [x] **P8.1** 统一资源目录：context、registration、connection、request、storage、region、export；关联启动失败与未完成关闭资源。
- [x] **P8.2** 所有权/持有图、有界事件环、期限/错误计数、队列与存储容量、退役原因；默认不采集业务正文。
- [x] **P8.3** 三语言只读 Debug 接口及权限；分进程收集、部分结果/缺失来源、快照不保活资源。
- [x] **P8.4** 完整配额与背压，取消/持有归还等控制消息保留容量，避免数据队列阻塞清理。
- [x] **P8.5** 系统性故障注入、长时间压力、重入/竞态、ABI/帧/数据模糊测试；可用目标上的 sanitizer 与内存诊断。
- [x] **P8.6** 文档和示例显示启动失败、服务不可用、结果未知及资源压力的定位路径，避免公开内部内存管理操作。

验收：任一未完成请求、未撤销注册或仍被持有的区域能追到所属者；Debug 自身有界且不保活资源；所有失败/取消路径结束相应持有或给出可见的退役原因。资源归还池不解释为已归还 OS。

### P9 — 性能、一致性和发布

- [x] **P9.1** 基准工程：MethodChannel 普通集合、Binary Channel+FlexBuffers、本地 FFI+FlexBuffers、Socket Inline/Shared；仅比较平台上可比的链路。
- [x] **P9.2** 可用硬件 release/AOT 采样（Apple Silicon Mac；Android arm64 真机及模拟器验收，iOS 设备仅构建）：小请求、大 Map 局部读/遍历、反复 key 查询、typed list、大数据、双向并发；报告 p50/p95/p99、吞吐、分配/GC、进程上下文切换和内存峰值；native allocator 不能代替 ARC 操作计数，不可用指标明确标注。
- [x] **P9.3** 计入构建、必要复制/映射、key 准备、最终语言 String 转换和冷启动；区分预创建 FlexKey 与即时查询。依据数据调整可配置默认值。
- [x] **P9.4** 发布矩阵：Apple 动态 XCFramework/macOS 产物、Android AAR/各支持 ABI、纯 Dart 包（无 Flutter plugin）；验证 release LTO/strip/R8、最低 OS/API 和 Android 页大小兼容性。
- [x] **P9.5** 当前 ABI/协议一致性测试、固定样例和导出清单检查；记录不支持的平台能力。
- [x] **P9.6** 最小使用文档、数据/线程/取消契约、宿主配置、Debug 操作、故障排查、许可/符号归档与可复现发布脚本。

验收：发布产物通过同一功能与故障套件，安全性/生命周期正确性不为性能让步。性能结论附硬件、构建、样本与分布；是否快于 MethodChannel 由实测决定，不将“数量级优势”预设为验收结论。

## 4. 里程碑与验收简记

| 节点 | 必须通过 | 状态 |
| --- | --- | --- |
| R1 平台 bootstrap | P0～P2 | 已完成 |
| R2 数据层预览 | P3、P4 | 已完成 |
| R3 同进程 alpha | P5 | 已完成 |
| R4 跨进程 alpha | P6 | 已完成 |
| R5 功能 beta | P7、P8 | 已完成 |
| R6 本地 SDK 发布 | P9 | 已完成 |

P0～P9 验收已覆盖 Rust fmt/Clippy/test、独立 wire 互通、三语言契约、注册中心/请求/共享存储故障及 Debug 归属。macOS Release、iOS arm64 模拟器和 Android API 36 arm64 App 通过；Android 22127RK46C / SM8550 真机补充 C ABI 探针及三次冷启动完整回归。iOS 设备 Release 仅链接，未运行 iPhone 或执行商店签名；CI 已定义和校验，未推送执行。

测试保留在 `runtime/tests`、`packages/*/test*` 与 `tests/acceptance`，入口见[发布说明](release.md)。ASan 全套与并发/跨进程故障回归通过；此前另完成数据层 LSan 和重编 std 的 TSan。产物采用体积优化、strip/R8，并保留匹配的 dSYM、Android Core/Dart AOT 符号和 R8 mapping；只保留最新成功套件，临时输出自动删除，不另存证据文档。

构建优化：三语言本地 writer 与统一存储 ABI 已实现。共享构建语料包含边界、增长、排序、输入快照及 64 组随机混合对象；Dart JIT/AOT、Swift 与 Kotlin 已通过，独立上游检查 93 组构建及 300 组双向随机样本。macOS/iOS 模拟器及 Android 真机均完成三轮性能复测；最新本地 SDK 含统一头文件、当前契约与匹配绑定，详见[数据 API](data-api.md#端到端采样)。

性能基准覆盖 23 种载荷、局部读取/完整物化、构建/codec、Channel/FFI/Socket；默认 Shared 阈值为 64 KiB。未干预连续压力曾触发资源配额，受控短批延迟不等同于持续吞吐验收，资源默认值及公开内存语义保持不变。

Runtime 资源配置已统一为初始化 `resources`（逐项注释见 `config/runtime.example.jsonc`）；三语言消费同一 Core 配置，只接受统一输入并支持提高默认上限。保留低配额/恢复、初始化回滚、线程与队列、深层/大对象/长方法及跨 isolate 验收。

三语言 `buildMap/buildList(initialCapacity = 256)` 已支持单次初始容量预留；统一容量入口直接首次分配。配套边界/配额与扩容正确性测试，性能基准新增 92 行容量对照。

Android JNI 已改为线程生命周期复用 attachment；同步 native handler 保留调用线程直接执行。Android 真机 DM/Flutter 双 VM 与同步 Kotlin handler、ART 异常/重入/线程退出测试通过；macOS 双 VM及三平台常规 App 回归通过。事件循环适配由宿主 executor 决定，不强制引入线程切换；见 [RPC API](rpc-api.md)。
