# 三语言数据 API

P4 提供不可变数据层。RPC 从 P5 开始；产品只使用自有 FlexBuffers 兼容子集。

```dart
import 'package:flex_bootstrap/flex.dart';
final flex = Flex();
final value = flex.buildMap((m) {
  m.putString('name', 'Alice');
  m.putList('tags', (l) => l.addString('online'));
  m.putMap('profile', (m) => m.putInt64('score', 100));
});
final score = value.getMap('profile').getInt64('score');
final name = value.getString('name').toString();
final key = FlexKey('name'); // 重复查询可复用
final sameName = value.getString(key).toString();
```

```swift
let flex = try Flex()
let value = try flex.buildMap { m in
    try m.putString("name", "Alice")
    try m.putMap("profile") { try $0.putInt64("score", 100) }
}
let score = try value.getMap("profile").getInt64("score")
let name = try value.getString(FlexKey("name")).toString()
```

```kotlin
val flex = Flex()
val value = flex.buildMap { m ->
    m.putString("name", "Alice")
    m.putMap("profile") { it.putInt64("score", 100) }
}
val score = value.getMap("profile").getInt64("score")
val name = value.getString(FlexKey("name")).toString()
```

`buildMap/buildList` 均提供 `initialCapacity = 256`，单位为字节，覆盖整个根及嵌套内容。Dart 写作 `buildMap(fill, initialCapacity: n)`，Swift 为 `buildMap(initialCapacity: n) { ... }`，Kotlin 为 `buildMap(initialCapacity = n) { ... }`。首次直接预留，不足时仍自动扩容；非正值报 20，超过数据或存储配额报 13，失败不执行回调。三语言公开默认值固定为 256，由单次 `initialCapacity` 覆盖。容量预留不承诺构建后的保留或回收方式。

Swift 链接动态 framework/SPM，Kotlin 使用 AAR；Dart 显式装载宿主所带的同一动态 Core。每个 Dart isolate 创建自己的适配器。

| 操作 | 三语言共用名称与规则 |
| --- | --- |
| 构建 | `buildMap / buildList`，同步回调；Map 用 `putX`，List 用 `addX` |
| 数据类型 | Null、Bool、Int64、Float64、String、Bytes、Map、List、Int64List、Float64List |
| 访问 | `getBool / getInt64 / getFloat64 / getString / getBytes / getMap / getList / getInt64List / getFloat64List`；Map 接受 String 或 FlexKey，List 接受从 0 开始的索引 |
| 判定 | `typeOf / isNull / containsKey`；`getInt64Or` 仅对缺失使用默认值 |
| 定位/遍历 | Map 的 `indexOf(key)`、`keyAt(i)`、`typeAt(i)`、`isNullAt(i)` 与 `getXAt(i)`；`length / isEmpty / keys`；List 按索引读取 |
| 字符串/字节 | 返回 FlexString/FlexBytes 视图；`toString / toBytes` 显式生成语言对象；视图 `length` 为字节数 |
| 数值列表 | `get(i)`，`toList()` 生成语言数值集合；Kotlin 使用 LongArray/DoubleArray |
| 导入/导出 | `readMap / readList / toBytes`；嵌套 Map/List 也可导出为独立根 |

Map key 按 UTF-8 字节精确匹配，不做 Unicode 归一化；空 key 有效，NUL/非法 surrogate 拒绝。Swift String 自身会修复孤立 surrogate，库只能校验语言实际传入的内容。String **值**允许 NUL。重复 key 报错；getter 不做隐式类型转换。

频繁读取同一字段可先 `final i = map.indexOf('score')`，检查 `i >= 0` 后反复 `map.getInt64At(i)`；Kotlin/Swift 使用同名接口（Swift 加 `try`）。完整遍历使用 `keyAt(i)`、`typeAt(i)` 与对应 `getXAt(i)`，不再将 key 转为语言 String 后二分查询；只有显式转换为普通语言 Map 时才生成所需的 String key。`indexOf` 仅缺失返回 -1，非法文本/预算错误继续抛出；`getXAt` 保留严格类型检查，负数或 `i >= length` 报 24。索引只属于当前不可变 Map，不能跨消息或用于另一个 Map；不需要 schema 或全局字段编号。Rust 对应 `index_of -> Result<Option<usize>>` 与 `get_x_at`。未命中的 `indexOf / containsKey / getInt64Or` 直接返回，避免构造再捕获缺失异常。

错误为 `FlexFailure.code`：13 预算，20 非法数据，21 不支持，22 类型不匹配，23 缺失，24 越界，25 非法文本，26 重复 key，27 builder 已过期，28 builder 调用顺序/同步约束，29 构建回调失败。回调原始异常优先返回；构建中即使捕获编辑错误，整个构建仍失败。嵌套回调内不能修改父 builder，builder 不能逃逸使用；Dart 的 async builder 同步报 28。

视图独立保活，可保留任意层级子对象，无需 Document 或 dispose。实现不承诺底层回收时机、内存是否复制或归还 OS；Swift/Kotlin 的只读视图支持并发读取，builder 限当前构建线程，Dart 对象限所属 isolate。`toBytes` 返回独立副本，修改它不会影响视图。

内部每个根只有一个语言 Owner/原生 token，子视图共享它。Dart 使用 NativeFinalizer 与外部容量记账，并让视图/元数据实现 Finalizable 保证读取范围保活；Swift 使用 ARC 与显式借用范围；Kotlin 使用 PhantomReference 清理队列和 API26 可用的可达性屏障。getter 不创建原生子 handle。

查询使用只读字节与缓存元数据，默认由数据生产方保证 wire 正确：Dart/Kotlin 的 ASCII 直接比较、UTF-16 流式生成 UTF-8，Swift 优先借用连续 UTF-8，不能借用时逐字节回退。FlexKey 在创建时校验并准备字节。标量和数值列表在语言侧读取，避免每项 FFI/JNI；完整兼容语料约束所有 reader。

构建回归共用 `tests/fixtures/data/builders.json`：覆盖 UTF-8 key 三种顺序、归一化差异、JVM hash 冲突、长前缀、255/256 与 65535/65536 长度及偏移、数值边界、重复字段名的嵌套记录、setter 时输入快照（含 8 字节数值及 Dart 带 offset 的 typed view）、即时重复 key 错误、异常传播与构建隔离。另含 64 组固定种子的混合 Map/List；三语言宿主均执行；`python3 scripts/verify.py data` 使用已有 macOS 动态库运行 Dart JIT/AOT、Swift，并由固定版本上游 reader 逐项检查输出；临时二进制及 wire 文件自动删除。上游双向互通另保留 300 组固定种子随机样本，不要求合法编码逐字节相同。

三语言构建已改为语言侧 writer：本地维护描述符、重复 key 集合、UTF-8 排序、紧凑宽度及 key 池，直接写 Rust 持有的可扩容存储。字段写入不再逐项跨 FFI/JNI，存储操作集中为开始、容量/元数据预算扩张和发布/撤销；实例检查及发布后的只读元数据获取仍有固定调用。setter 即时检查与输入快照不变。三语言共用统一内部存储 ABI；构建发布、字节导入、跨进程 Inline/共享内存接收默认均跳过完整 wire 扫描。

参考上游 builder 的描述符栈、相对偏移、容器结束时排序、宽度选择和 key 字节复用；数值列表先确定宽度再直接写入目标存储。三语言保留 setter/getter 的类型、文本和重复 key 检查，以及实例、token、提交长度、根类型和资源预算检查。完整递归验证代码保留，统一由初始化配置 `resources.data.validate_data` 控制（默认 false）；true 对所有来源开启完整扫描。跨进程两端各自配置，关闭时嵌套损坏可能在读取时才暴露，不能依靠导入提前拒绝。

`data_validation` 与远端接收单测覆盖默认/显式开关、相同损坏数据在发布/导入/Inline/共享内存路径上的接受或拒绝及资源回收；严格语料测试显式开启扫描。`writer_abi` 覆盖分配/扩容预算失败、发布表耗尽、预算回滚、错误线程/失效 token、非法根数据、发布不可变性、线程退出清理和 Debug 归属；可写视图只在绑定内部使用，扩容及结束时丢弃，不能由业务保留。Rust 原有 builder 的元数据记账改为分段预留，并去掉重复 key 的二次校验/查询。

## 可复跑基线

运行 `python3 scripts/benchmark_data.py all`：独立 Dart Release AOT 计时，临时 Flutter Profile AOT 观测分配。脚本校验区间内无 GC，并以直接 UTF-8 编码为正向对照；不保留 profile/编译中间文件。

2026-12-09，Apple M2 Pro / macOS 27.2.1，Dart 3.14.2 Release AOT；258 key 的 Map，预热 2 万次，7 组各 20 万次，表中为组均值的中位数（ns/次），包含结果消费开销：

| 读取路径 | ns/次 |
| --- | ---: |
| 空循环 / 已物化 Dart Map | 1.2 / 7.9 |
| ASCII String / 预创建 FlexKey / 已定位索引 | 142.3 / 96.3 / 6.2 |
| Unicode String / 预创建 FlexKey / 已定位索引 | 293.2 / 124.8 / 6.1 |
| 每次 indexOf 后读取 / 已取得 Int64List 的元素 | 146.8 / 5.4 |
| String 视图 / 视图再转 String | 39.6 / 161.5 |

已物化 Dart Map 不含解码与整份 Map 的构建成本。以上是数据访问基线，不能代替下面的 RPC 对比。目前保留语言侧标量/数值读取，不增加逐项 native 调用。

分配使用 Flutter 3.35.7 / Dart 3.9.2 **Profile AOT**，每路径 1,000 次；读取 VM 类实例增量并检查新旧堆 GC 次数均未变化，避免把 GC 后存活数当作累计分配量：

| 路径 | 编码字节数组 | FlexString + 元数据 | 最终 TwoByteString |
| --- | ---: | ---: | ---: |
| String/FlexKey、已定位索引及每次定位后的 Int64 查询 | 0 | 0 | 0 |
| String 视图 | 0 | 1,000 + 1,000 | 0 |
| 视图转语言 String | 0 | 1,000 + 1,000 | 1,000 |
| UTF-8 编码正向对照 | 2,000 | 0 | 0 |

String 转换另观察到 1,000 个内部 UTF-8 decoder；使用区间解码已消除临时 Uint8ArrayView。观测包含少量服务协议字符串开销，以空循环对照识别；此表只列所测对象类别。FlexKey 的一次性准备、已定位索引的定位及构建/导入不在对应读取循环内。完整遍历已改为按索引读值，避免每字段重复二分查找；该索引优化不改变构建时的 key 排序；下述历史数据均开启发布时的完整复扫，新的开关对照见文末。两种 SDK、Profile 与 Release 优化不同，不能把此结果解释为所有运行环境的零分配保证。

## 最新构建与 RPC 性能

2026-12-09 重跑当前实现：macOS M2 Pro / macOS 27.2.1（Release AOT、Swift Osize）；iPhone 18 Pro / iOS 27.0 arm64 模拟器（Debug/JIT、Swift Osize）；Android 22127RK46C / SM8550 / Android 16 API 36 真机（Release AOT、Kotlin R8）。Flutter 3.35.7 / Dart 3.9.2，Rust Release LTO/strip。Android 本轮恢复同步 native handler 并复用线程生命周期内的 JNI attachment；Apple 数值为当日此前的直接调用基线（各报告 baseline 段）。只比较各平台内部结果，不能横比 JIT 与 AOT。

每平台三次独立启动，轮换测试顺序；每 case 预热 30 次，按 wire 大小采集 600/150/60 次。下表均为三轮 P50 的中位数，单位 µs；每轮 P95/P99 与吞吐量保留在 JSON。覆盖 23 种载荷 × Map/List × 两种容量，每轮 92 行；三平台共 828 行容量结果，字节一致性、内容及容量配对校验全部通过。

### 默认容量与预分配：Dart 侧同步构建

默认 `initialCapacity=256`；预分配取 `max(256, 实测 wire 字节数)`，省去字节缓冲区扩容。计时包含首次分配、构建和发布校验，输入准备、测长及内容校验在计时外；业务需自行估计容量，额外测长成本不含在表中。语言集合与元数据仍可能分配；扩容判定由 wire 长度推导，未统计 allocator 调用次数。小对象两组都预留 256 字节，差异反映测量波动。

**Map 根**（左列默认，右列预分配）：

| 载荷 | macOS 默认 | macOS 预分配 | iOS 默认 | iOS 预分配 | Android 默认 | Android 预分配 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 两字段小请求 | 14.3 | 15.5 | 6.9 | 7.4 | 29.4 | 28.5 |
| 512 字段 Map | 228.8 | 221.2 | 259.5 | 259.6 | 306.8 | 293.4 |
| 4096 字段 Map | 1930.8 | 1901.8 | 2398.5 | 2351.6 | 2627.8 | 2516.4 |
| 256 条记录 | 354.6 | 351.0 | 411.5 | 397.9 | 508.6 | 492.9 |
| Int64List / 2048 项 | 65.3 | 60.7 | 31.8 | 28.8 | 77.8 | 78.5 |
| bytes / 1 MiB | 169.3 | 54.2 | 447.4 | 137.7 | 332.6 | 127.6 |
| ASCII / 64 KiB | 307.1 | 301.0 | 293.8 | 285.8 | 354.5 | 334.4 |
| Unicode / 64 KiB | 251.5 | 248.3 | 297.0 | 283.9 | 295.7 | 295.0 |

**List 根**（对应载荷的顶层 values，Map 字段名不写入根 List；不能将两种根的差值都归于容量）：

| 载荷 | macOS 默认 | macOS 预分配 | iOS 默认 | iOS 预分配 | Android 默认 | Android 预分配 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 两字段小请求 | 12.6 | 12.6 | 6.2 | 6.5 | 28.2 | 29.0 |
| 4096 字段 Map | 277.2 | 275.2 | 269.1 | 263.1 | 415.6 | 402.7 |
| 256 条记录 | 356.4 | 346.4 | 408.5 | 404.0 | 509.2 | 492.9 |
| Int64List / 2048 项 | 68.5 | 59.5 | 30.4 | 30.8 | 74.0 | 60.2 |
| bytes / 1 MiB | 131.5 | 44.1 | 440.8 | 109.6 | 338.0 | 111.6 |
| Unicode / 64 KiB | 250.3 | 248.8 | 297.8 | 282.0 | 299.2 | 341.3 |

1 MiB bytes 的 Map 构建耗时下降：macOS 68.0%，iOS 模拟器 69.2%，Android 真机 61.7%。大块字节缓冲区最受益；字段多的 Map 仍有 key 排序、描述符和校验成本，字符串仍需文本处理，预分配不保证所有 case 更快。

Android 小对象的两组容量都为 256B，仍有轮次波动；不能把所有差值归因于容量。完整逐轮分布保留在 JSON。

### 同平台完整调用对照

以下每格为 **MethodChannel / FFI 每次重建 / FFI 复用**（µs）。每次构建使用默认容量；这张表没有测量预分配后的完整 RPC。均为进程内 native echo 后读取 n，FFI 复用在计时外构建；完整回包校验在计时外，完整物化另有 JSON 行。容量表是独立同步构建，不能与这里的分位数相减。历史 63.7 µs 指构建加 RPC，不能当作纯构建时间。

| 载荷 | macOS | iOS 模拟器 | Android 真机 |
| --- | ---: | ---: | ---: |
| 两字段小请求 | 29.0 / 23.4 / 15.9 | 29.0 / 15.7 / 9.5 | 50.0 / 54.1 / 36.8 |
| 512 字段 Map | 451.6 / 246.6 / 10.8 | 499.2 / 272.3 / 10.9 | 323.9 / 372.6 / 66.8 |
| 4096 字段 Map | 3987.8 / 1947.5 / 10.7 | 4299.8 / 2294.5 / 9.8 | 2281.5 / 2698.6 / 69.5 |
| 256 条记录 | 961.6 / 370.2 / 11.8 | 1047.1 / 436.6 / 11.4 | 826.7 / 576.9 / 66.6 |
| Int64List / 2048 项 | 35.6 / 74.6 / 16.6 | 32.6 / 44.6 / 10.3 | 336.4 / 142.2 / 50.8 |
| bytes / 1 MiB | 581.8 / 314.6 / 97.5 | 360.4 / 538.3 / 123.3 | 2268.6 / 1253.1 / 392.4 |
| ASCII / 64 KiB | 147.5 / 362.0 / 11.4 | 152.5 / 357.0 / 12.7 | 412.8 / 470.4 / 65.5 |
| Unicode / 64 KiB | 473.4 / 306.2 / 12.0 | 534.3 / 330.0 / 12.0 | 608.2 / 342.3 / 98.3 |

### Android 真机三条链路并列

同一 App 的本地 Kotlin echo、独立 `:rpc_remote` 进程 echo 与 MethodChannel；每轮校验 caller/native PID 相同、remote PID 不同。下表读取 n，单位 µs，三轮 P50 的中位数。每次重建使用默认 256B；复用把输入构建移到计时外，跨进程仍需传输。MethodChannel 仅支持本地 native，因此不能用其数据推断 Binder 跨进程性能。

| 载荷 | MethodChannel | 进程内重建 | 跨进程重建 | 进程内复用 | 跨进程复用 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 两字段小请求 | 50.0 | 54.1 | 1858.2 | 36.8 | 1755.7 |
| 512 字段 Map | 323.9 | 372.6 | 3576.4 | 66.8 | 2057.7 |
| 4096 字段 Map | 2281.5 | 2698.6 | 5746.9 | 69.5 | 4394.2 |
| 256 条记录 | 826.7 | 576.9 | 4977.9 | 66.6 | 2999.3 |
| Int64List / 2048 项 | 336.4 | 142.2 | 2001.1 | 50.8 | 1617.2 |
| bytes / 1 MiB | 2268.6 | 1253.1 | 5127.6 | 392.4 | 6012.1 |
| ASCII / 64 KiB | 412.8 | 470.4 | 4218.7 | 65.5 | 2133.6 |
| Unicode / 64 KiB | 608.2 | 342.3 | 4752.1 | 98.3 | 2102.1 |

与保存的统一异步分支相比，同设备小请求进程内重建 281.9 → 54.1 µs、复用 223.4 → 36.8 µs；MethodChannel 50.1 → 50.0 µs。跨进程复用 1999.8 → 1755.7 µs，仍有明显传输/调度开销。本轮同时恢复直接调用并复用 JNI attachment，不能将差值单独归于 JNI。测试远端 Service 改由宿主绑定生命周期，数据仍走 Socket/Shared，避免锁屏时被系统停止；前一轮异步报告保留在 Android JSON 的 baseline 段。

完整物化另见 JSON 的 `consumption=materialize-all`，不能将局部读取的收益解释为完整反序列化提速。例如 4096 字段 Map 的 MethodChannel / 进程内重建 / 跨进程重建分别为 2274.2 / 5304.3 / 9353.4 µs。

限制：这是受控短批延迟测试，case 前在计时外请求/推动两端 GC，并检查 handle <1,024、owner 容量 <64 MiB，case 内不强制 GC；移动端使用 512 MiB 测试预算。未干预的连续压力曾触发句柄/内存配额，不能据本轮推断持续吞吐或生产默认配额的压力验收。

复跑：`python3 -B scripts/benchmark_rpc.py --runs 3`；`python3 -B scripts/benchmark_mobile.py ios --runs 3`；`python3 -B scripts/benchmark_mobile.py android --runs 3 --device SERIAL`。每轮 macOS/Android 各 418 行 RPC、iOS 323 行，三平台共 3,477 行 RPC。保留最新 JSON；Android 另保留对应 stripped APK 与 native/Dart/R8 符号，构建中间产物自动清理。

完整结果：[macOS](../build/benchmarks/rpc.json)、[iOS](../build/benchmarks/ios/rpc.json)、[Android](../build/benchmarks/android/rpc.json)。预分配行位于各轮 `capacity_results`，筛选 `capacity_mode=preallocated`；`initial_capacity_bytes` 为预留值，`wire_bytes` 为编码大小。

### Android 后台 isolate 与 TaskQueue 对照

2026-12-10，同一 22127RK46C / SM8550、Android 16、Flutter 3.35.7 Release AOT，独立启动三次；每次 23 载荷 × 两种 isolate × 五种方式 × 两种读取，共 460 行，总计 450,000 次计时调用。后台使用 `RootIsolateToken` / `BackgroundIsolateBinaryMessenger`，在调用 isolate 内计时，仅最终报告跨 SendPort。先后顺序轮换；暖机、发现、完整校验、GC fence 与线程探针不计时。两个 MethodChannel 共用 Kotlin echo 逻辑与 StandardMethodCodec，分别使用默认主线程和 `makeBackgroundTaskQueue()` 的默认串行后台队列。

下表为三轮 P50 的中位数（µs），返回后读取 n。Flex 默认每次新建 256B，预分配每次新建 `max(256, wire_bytes)`，两者包含初始分配；复用在计时外构建。

| 调用 isolate / 载荷 | MethodChannel 主线程 | MethodChannel TaskQueue | Flex 默认 | Flex 预分配 | Flex 复用 |
| --- | ---: | ---: | ---: | ---: | ---: |
| root / 两字段小请求 | 53.3 | 136.8 | 56.6 | 56.2 | 49.9 |
| 后台 / 两字段小请求 | 290.5 | 204.4 | 61.7 | 59.3 | 43.3 |
| root / 4096 字段 Map | 2293.0 | 6715.3 | 2756.9 | 2657.4 | 52.8 |
| 后台 / 4096 字段 Map | 5394.3 | 6649.1 | 2678.4 | 2624.8 | 57.8 |
| root / bytes 1 MiB | 2251.7 | 3251.2 | 1127.6 | 502.9 | 379.4 |
| 后台 / bytes 1 MiB | 4070.8 | 3641.4 | 1117.4 | 618.5 | 357.4 |

120 组线程探针确认：默认 MethodChannel handler 在主线程，TaskQueue handler 在独立后台线程池，Flex 同步 handler 在调用线程；队列串行不保证固定 OS 线程。JNI 暖机后按 OS 线程复用 attachment，差值不能单独归因于 attach 或线程切换。本轮后台小请求 Flex 默认 / TaskQueue P99 为 191.5 / 308.7 µs；小请求两种构建容量均为 256B，差值属轮次波动。

完整转为普通 Dart Map/List（`materialize-all`）已使用索引遍历，包含 key 和值的语言对象转换，单位 µs：

| 调用 isolate / 载荷 | MethodChannel 主线程 | MethodChannel TaskQueue | Flex 默认 | Flex 预分配 | Flex 复用 |
| --- | ---: | ---: | ---: | ---: | ---: |
| root / 4096 字段 Map | 2295.9 | 7073.4 | 3139.9 | 3263.3 | 622.0 |
| 后台 / 4096 字段 Map | 5475.8 | 6496.5 | 3159.7 | 3271.9 | 637.8 |
| 后台 / bytes 1 MiB | 4273.9 | 3601.9 | 1114.2 | 881.1 | 792.0 |

大 Map 每次重建仍有排序、描述符和发布校验成本：root 默认构建加完整调用仍慢于默认 MethodChannel，预分配在该载荷无稳定收益。无人工 UI 忙碌负载；沿用受控短批/计时外 GC fence，不代表持续吞吐或首次 JNI attachment 成本。若 handler 必须操作 UI，Flex 也需调度；不同轮次 MethodChannel 绝对值波动，不能把跨轮差值全部归于索引优化。

同轮另测 1/16/64/512/4096 字段、ASCII/Unicode、两种 isolate、六条读取路径，共 360 行；每条预热一次，9 组批均值取中位数，再取三次启动的中位数。构建、FlexKey 准备和复用索引的定位在计时外；单字段查询位于排序的约 2/3 处，避免首次二分即命中。以下为后台 4096 字段、同缓冲区对照：

| 操作 | String key | 预创建 FlexKey | 已定位索引 |
| --- | ---: | ---: | ---: |
| ASCII 单字段，ns/次 | 220.3 | 158.2 | 8.0 |
| Unicode 单字段，ns/次 | 390.1 | 201.8 | 8.2 |
| ASCII 完整数值扫描，µs/份 | 1010.6 | — | 30.8 |
| Unicode 完整数值扫描，µs/份 | 1696.8 | — | 31.6 |

扫描只累加 Int64，String 查询列表在计时外准备，不包含 key 转换或构造 Dart Map；完整物化应看上表。每次重新 `indexOf` 再读取仍需查找，ASCII 约 220.5 ns，不会获得复用索引的收益。索引路径省去重复查找，未引入全局 key 缓存。

复跑：`python3 -B scripts/benchmark_mobile.py android --isolates --runs 3 --device SERIAL`。[完整结果及 P95/P99](../build/benchmarks/android-isolates/rpc.json)；`key_lookup` 为纯读取对照（ns）。同目录仅保留最新 stripped APK 和匹配 native/Dart/R8 符号，构建中间产物自动清理。

### 本地小块缓存实验

同一 Android 真机，System / 共享桶 / 线程桶加共享后备各三次独立启动，轮换顺序。覆盖 256/512/1024/2048/4096B、单/四线程，270 行。仅测试程序替换字节分配器，生产 SDK 未改动；源 wire 已编码，原生 writer 路径包含清零、校验、发布、读回检查与回收，不含 Dart 编码或 GC。每个样本平均 32 次操作，下表是各轮批均值 P50 的中位数（µs），不能当作逐请求分位数。

| 单线程路径 | System | 共享桶 | 线程桶 |
| --- | ---: | ---: | ---: |
| 256B 分配并清零 | 0.316 | 0.195 | 0.256 |
| 256B writer 发布 | 7.827 | 8.016 | 7.980 |
| 256B writer + RPC | 19.946 | 19.530 | 19.504 |
| 512B writer + RPC | 19.232 | 20.851 | 20.259 |

候选缓存命中率接近 100%，纯分配变快，但 writer 发布无稳定收益；256B writer + RPC 的批均值 P99 为 36.25 / 75.02 / 71.54 µs。四线程结果波动明显，不能将轮次差异都归因于缓存。当前不引入生产本地小块池；现有共享区域池继续使用。该实验未测 Dart 端到端缓存收益或 App RSS 峰值，不能推断所有池设计的效果。

复跑：`python3 -B scripts/benchmark_small_blocks.py --device SERIAL --runs 3`；[完整数据](../build/benchmarks/android-small-block-cache/result.json)。跨线程归还、旧视图存续、借出清零及扩容失败用例保留在测试程序。


## 所有来源完整校验开关对照

2026-12-10，Android 真机 22127RK46C / SM8550 / Android 16，同一 Flutter 3.35.7 Release AOT APK，以关闭/开启、开启/关闭、关闭/开启顺序独立启动六次。命令 `python3 -B scripts/benchmark_mobile.py android --validation --runs 3 --device b1beab12`；每次 92 组 Map/List 容量 case、56 组本地/MethodChannel/跨进程 RPC，累计 180,000 次构建与 80,640 次调用。两端实际 `validate_data`、PID、内容及容量配对 wire 均检查；暖机、GC fence、输入准备及测长在计时外，首次分配计时。充电唤醒设置测试后恢复。最新 JSON、APK 与配套符号在 `build/benchmarks/android-validation/`，中间产物清理。

统一开关作用于构建发布、字节导入、跨进程 Inline 与共享内存接收。下表为三轮 P50 的中位数，单位 µs，箭头为**开启 → 关闭**；预分配取 `max(256, wire长度)`，只避免字节缓冲区扩容。Map 纯同步构建：

| 载荷 | 默认 256B | 预分配 | 耗时降低：默认 / 预分配 |
| --- | ---: | ---: | ---: |
| small | 11.927 → 18.021 | 12.656 → 18.021 | -51.1% / -42.4% |
| 512 字段 | 452.865 → 421.042 | 435.573 → 401.875 | 7.0% / 7.7% |
| 4096 字段 | 3650.989 → 3488.073 | 3898.333 → 3415.261 | 4.5% / 12.4% |
| 256 条嵌套记录 | 673.958 → 565.937 | 681.145 → 518.490 | 16.0% / 23.9% |
| Unicode 64KiB | 481.355 → 429.322 | 463.958 → 410.677 | 10.8% / 11.5% |
| Bytes 1MiB | 502.656 → 464.948 | 113.646 → 100.625 | 7.5% / 11.5% |

4096 字段对应的 values List：默认 625.208 → 510.729（18.3%），预分配 534.792 → 475.260（11.1%）。小对象波动明显，未观察到稳定收益；Bytes 验证不扫描内容，不能把其差值全归于校验。

关闭完整扫描后的 RPC，调用完成并读取 n（含 getter，非完整物化），三轮 P50 中位数、µs：

| 载荷 | MethodChannel | 本地默认 | 本地预分配 | 跨进程默认 | 跨进程预分配 |
| --- | ---: | ---: | ---: | ---: | ---: |
| small | 99.635 | 110.885 | 108.854 | 2047.239 | 1925.625 |
| 512 字段 | 490.937 | 523.593 | 496.354 | 3513.489 | 3448.073 |
| 4096 字段 | 3377.760 | 3885.781 | 3834.219 | 6124.323 | 5104.323 |
| Bytes 1MiB | 2791.614 | 1644.011 | 790.416 | 5411.459 | 5476.510 |

4096 字段预分配 RPC：本地 4111.927 → 3834.219（6.8%），跨进程 8326.510 → 5104.323（38.7%），MethodChannel 对照 3408.645 → 3377.760（0.9%）。完整物化时，本地预分配 4997.813 → 4703.437（5.9%），跨进程预分配 6673.021 → 5953.177（10.8%）。

多字段纯构建与本地 RPC 有收益，仍保留编码、key 排序、描述符和语言对象分配成本；大 Map 每次重建仍慢于 MethodChannel。跨进程预分配读 n 的开启各轮为 8326.510/17447.864/5459.427，关闭为 4624.323/5104.323/7273.125；方向并非逐轮一致，不能将汇总的 38.7% 当作稳定保证。复用输入、完整物化、P95/P99 和各轮数值保留 JSON。绝对耗时随设备状态变化，不与上一轮不同 APK 的数据直接计算优化比例。


## iOS 真机 Release/AOT

2026-12-10，越狱 iPhone 6s / A9 / iOS 15.8.5，Flutter 3.35.7（Dart 3.9.2）Release/AOT、Swift Osize、Rust Release LTO，默认关闭所有来源的完整数据校验。三次独立启动、轮换测试顺序，每轮 323 组 RPC + 92 组 Map/List 容量测试全部通过；完整回包及容量配对 wire/checksum 检查在计时外。采用已有 GC/handle fence 和 512 MiB 测试预算。测试时临时关闭自动锁屏，结束后已恢复原来的 60 秒；不包含 iOS 跨进程通信。

以下为各轮 P50 的中位数（µs），RPC 包含调用完成后的 `n` getter；“每次构建”使用默认 256B：

| 载荷 | MethodChannel | 本地每次构建 | 本地复用 |
| --- | ---: | ---: | ---: |
| small | 108.250 | 90.375 | 37.334 |
| 512 字段 | 1291.542 | 667.959 | 38.500 |
| 4096 字段 | 16308.083 | 5554.459 | 39.375 |
| 256 条嵌套记录 | 2864.791 | 1063.667 | 38.708 |
| Unicode 64KiB | 1371.542 | 618.666 | 38.625 |
| Bytes 1MiB | 1890.292 | 1672.750 | 184.000 |

纯同步 Map 构建（含首次分配），预分配为 `max(256, 实测 wire 字节数)`；只避免字节缓冲区扩容，语言集合与描述符仍有分配：

| 载荷 | 默认 256B | 预分配 |
| --- | ---: | ---: |
| small | 32.792 | 33.084 |
| 512 字段 | 625.083 | 576.833 |
| 4096 字段 | 5513.250 | 5539.375 |
| 256 条嵌套记录 | 1019.000 | 944.834 |
| Unicode 64KiB | 574.792 | 508.041 |
| Bytes 1MiB | 1440.458 | 589.750 |

预分配对大字节载荷有明显收益，对小对象和 4096 字段 Map 未见稳定收益。完整物化时，4096 字段的 MethodChannel / 本地构建 / 本地复用分别为 16573.167 / 7158.208 / 1254.084 µs；Bytes 1MiB 为 1900.125 / 2637.750 / 699.417 µs，说明每次构建并完整复制字节仍可能慢于 MethodChannel。以上是该越狱 A9 设备的受控延迟，不能与 Android 或模拟器绝对值计算优化比例。

复跑：`python3 -B scripts/benchmark_ios_device.py build`，用 TrollStore 安装输出的 `Runner.ipa` 和 `Wake.ipa`，再运行 `python3 -B scripts/benchmark_ios_device.py run --host mobile@<ip> --runs 3`；可用 `--control-path` 复用已认证的 SSH，代码不保存密码。[完整结果、各轮 P95/P99、List 容量及 getter 微基准](../build/benchmarks/ios-device/rpc.json)；同目录仅保留最新 stripped IPA 和匹配的 native/Dart 符号，私有系统接口仅用于独立的真机控制辅助程序。

## Android Pixel 7 Pro 真机

2026-12-10，Pixel 7 Pro / Tensor G2（GS201）/ Android 17 API 37，Flutter 3.35.7 / Dart 3.9.2 Release AOT、Rust Release LTO、Kotlin R8。当前实现独立启动三次、轮换顺序，全部通过：1,254 行 RPC、276 行 Map/List 容量测试。完整数据校验关闭；内容检查、GC fence、预热在计时外。下表为三次启动 P50 的中位数，单位 µs，含返回后读取 n；重建使用默认 256B，复用的输入在计时外构建。

| 载荷 | MethodChannel | 进程内重建 | 跨进程重建 | 进程内复用 | 跨进程复用 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 两字段小请求 | 140.4 | 179.9 | 2143.5 | 153.4 | 2006.5 |
| 512 字段 Map | 587.1 | 762.9 | 2760.1 | 137.2 | 1946.4 |
| 4096 字段 Map | 2818.1 | 3270.5 | 6502.2 | 177.2 | 2946.6 |
| 256 条记录 | 986.4 | 970.9 | 3909.7 | 137.0 | 2308.1 |
| Int64List / 16384 项 | 2701.1 | 508.0 | 3151.8 | 237.3 | 2325.0 |
| Unicode / 64 KiB | 1042.8 | 936.4 | 5933.0 | 234.6 | 3451.7 |
| bytes / 1 MiB | 3365.7 | 2950.8 | 18032.2 | 934.7 | 13266.8 |

纯同步 Map 构建，包含首次分配，预分配 `max(256, wire_bytes)`；这组不是预分配后的端到端 RPC：

| 载荷 | 默认扩容 | 预分配 |
| --- | ---: | ---: |
| 两字段小请求 | 80.3 | 77.8 |
| 512 字段 Map | 632.2 | 582.6 |
| 4096 字段 Map | 3098.2 | 3044.5 |
| 256 条记录 | 768.0 | 723.7 |
| Unicode / 64 KiB | 681.7 | 691.6 |
| bytes / 1 MiB | 1680.6 | 665.5 |

预分配将 1 MiB bytes 构建耗时降低 60.4%，多字段 Map 收益较小。小请求本轮没有优势；大 Map 复用、数值数组和 Unicode 部分读取有收益。完整物化时，4096 字段 Map 的 MethodChannel / 进程内重建 / 进程内复用为 2811.2 / 3922.7 / 824.8 µs；1 MiB bytes 为 3250.7 / 3821.7 / 3147.7 µs。跨进程仍有显著开销，不能用本地 MethodChannel 代表跨进程替代方案。各轮存在波动，受控短批结果不代表持续吞吐；不同设备、OS 或校验配置的绝对值不能用于计算代码优化收益。

复跑：`python3 -B scripts/benchmark_mobile.py android --runs 3 --device SERIAL`。[完整结果、P95/P99、List 容量及 getter 微基准](../build/benchmarks/android/rpc.json)；同目录保留最新 stripped APK 与匹配 native/Dart/R8 符号。已卸载测试 App、恢复唤醒设置并清理构建中间产物。
