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
| 遍历 | `length / isEmpty`，Map 的 `keyAt(i)` 和惰性 `keys`；List 按索引读取 |
| 字符串/字节 | 返回 FlexString/FlexBytes 视图；`toString / toBytes` 显式生成语言对象；视图 `length` 为字节数 |
| 数值列表 | `get(i)`，`toList()` 生成语言数值集合；Kotlin 使用 LongArray/DoubleArray |
| 导入/导出 | `readMap / readList / toBytes`；嵌套 Map/List 也可导出为独立根 |

Map key 按 UTF-8 字节精确匹配，不做 Unicode 归一化；空 key 有效，NUL/非法 surrogate 拒绝。Swift String 自身会修复孤立 surrogate，库只能校验语言实际传入的内容。String **值**允许 NUL。重复 key 报错；getter 不做隐式类型转换。

错误为 `FlexFailure.code`：13 预算，20 非法数据，21 不支持，22 类型不匹配，23 缺失，24 越界，25 非法文本，26 重复 key，27 builder 已过期，28 builder 调用顺序/同步约束，29 构建回调失败。回调原始异常优先返回；构建中即使捕获编辑错误，整个构建仍失败。嵌套回调内不能修改父 builder，builder 不能逃逸使用；Dart 的 async builder 同步报 28。

视图独立保活，可保留任意层级子对象，无需 Document 或 dispose。实现不承诺底层回收时机、内存是否复制或归还 OS；Swift/Kotlin 的只读视图支持并发读取，builder 限当前构建线程，Dart 对象限所属 isolate。`toBytes` 返回独立副本，修改它不会影响视图。

内部每个根只有一个语言 Owner/原生 token，子视图共享它。Dart 使用 NativeFinalizer 与外部容量记账，并让视图/元数据实现 Finalizable 保证读取范围保活；Swift 使用 ARC 与显式借用范围；Kotlin 使用 PhantomReference 清理队列和 API26 可用的可达性屏障。getter 不创建原生子 handle。

查询使用已校验只读字节与缓存元数据：Dart/Kotlin 的 ASCII 直接比较、UTF-16 流式生成 UTF-8，Swift 优先借用连续 UTF-8，不能借用时逐字节回退。FlexKey 在创建时校验并准备字节。标量和数值列表在语言侧读取，避免每项 FFI/JNI；完整兼容语料约束所有 reader。

构建回归共用 `tests/fixtures/data/builders.json`：覆盖 UTF-8 key 三种顺序、归一化差异、JVM hash 冲突、长前缀、255/256 与 65535/65536 长度及偏移、数值边界、重复字段名的嵌套记录、setter 时输入快照（含 8 字节数值及 Dart 带 offset 的 typed view）、即时重复 key 错误、异常传播与构建隔离。另含 64 组固定种子的混合 Map/List；三语言宿主均执行；`python3 scripts/verify.py data` 使用已有 macOS 动态库运行 Dart JIT/AOT、Swift，并由固定版本上游 reader 逐项检查输出；临时二进制及 wire 文件自动删除。上游双向互通另保留 300 组固定种子随机样本，不要求合法编码逐字节相同。

三语言构建已改为语言侧 writer：本地维护描述符、重复 key 集合、UTF-8 排序、紧凑宽度及 key 池，直接写 Rust 持有的可扩容存储。字段写入不再逐项跨 FFI/JNI，存储操作集中为开始、容量/元数据预算扩张和发布/撤销；实例检查及发布后的只读元数据获取仍有固定调用。setter 即时检查与输入快照不变。三语言共用统一内部存储 ABI；发布仍校验外语编码，导入继续完整校验。

参考上游 builder 的描述符栈、相对偏移、容器结束时排序、宽度选择和 key 字节复用；数值列表先确定宽度再直接写入目标存储。三语言保留本项目额外的严格文本检查、即时重复 key 错误和失败构建隔离，发布时由 Rust 验证完整 wire。

`writer_abi` 覆盖分配/扩容预算失败、发布表耗尽、预算回滚、错误线程/失效 token、非法数据、发布不可变性、线程退出清理和 Debug 归属；可写视图只在绑定内部使用，扩容及结束时丢弃，不能由业务保留。Rust 原有 builder 的元数据记账改为分段预留，并去掉重复 key 的二次校验/查询。

## 可复跑基线

运行 `python3 scripts/benchmark_data.py all`：独立 Dart Release AOT 计时，临时 Flutter Profile AOT 观测分配。脚本校验区间内无 GC，并以直接 UTF-8 编码为正向对照；不保留 profile/编译中间文件。

2026-12-08，Apple M2 Pro / macOS 27.2.1，Dart 3.14.2 Release AOT；258 key 的 Map，预热 2 万次，7 组各 20 万次，表中为组均值的中位数（ns/次），包含结果消费开销：

| 读取路径 | ns/次 |
| --- | ---: |
| 空循环 / 已物化 Dart Map | 1.2 / 8.0 |
| ASCII String / 预创建 FlexKey | 141.8 / 93.6 |
| Unicode String / 预创建 FlexKey | 279.9 / 119.6 |
| 已取得 Int64List 的元素 | 5.5 |
| String 视图 / 视图再转 String | 37.9 / 155.7 |

已物化 Dart Map 不含解码与整份 Map 的构建成本。以上是数据访问基线，不能代替下面的 RPC 对比。目前保留语言侧标量/数值读取，不增加逐项 native 调用。

分配使用 Flutter 3.35.7 / Dart 3.9.2 **Profile AOT**，每路径 1,000 次；读取 VM 类实例增量并检查新旧堆 GC 次数均未变化，避免把 GC 后存活数当作累计分配量：

| 路径 | 编码字节数组 | FlexString + 元数据 | 最终 TwoByteString |
| --- | ---: | ---: | ---: |
| String（ASCII/Unicode）及预创建 FlexKey 的 Int64 查询 | 0 | 0 | 0 |
| String 视图 | 0 | 1,000 + 1,000 | 0 |
| 视图转语言 String | 0 | 1,000 + 1,000 | 1,000 |
| UTF-8 编码正向对照 | 2,000 | 0 | 0 |

String 转换另观察到 1,000 个内部 UTF-8 decoder；使用区间解码已消除临时 Uint8ArrayView。观测包含少量服务协议字符串开销，以空循环对照识别；此表只列所测对象类别。FlexKey 的一次性准备和构建/导入不在查询循环内。两种 SDK、Profile 与 Release 优化不同，不能把此结果解释为所有运行环境的零分配保证。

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

复跑：`python3 -B scripts/benchmark_rpc.py --runs 3`；`python3 -B scripts/benchmark_mobile.py ios --runs 3`；`python3 -B scripts/benchmark_mobile.py android --runs 3 --device SERIAL`。每轮 macOS/Android 各 418 行 RPC、iOS 323 行，三平台共 3,477 行 RPC。只保留最新 JSON，构建临时 App、符号与缓存自动清理。

完整结果：[macOS](../build/benchmarks/rpc.json)、[iOS](../build/benchmarks/ios/rpc.json)、[Android](../build/benchmarks/android/rpc.json)。预分配行位于各轮 `capacity_results`，筛选 `capacity_mode=preallocated`；`initial_capacity_bytes` 为预留值，`wire_bytes` 为编码大小。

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
