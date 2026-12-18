# Flex 跨语言通信设计

面向 Dart、Kotlin/JVM 和 Swift 的结构化数据与 RPC 运行库。版本 1.0.0。

首次通信默认惰性启动 local；可主动配置资源，或将已有 runtime 原地升级为显式 server/client。三语言使用 `flex.runtime` 管理进程生命周期，见[RPC API](docs/rpc-api.md)。

共享 Core 使用 Rust 实现，在 iOS、Android 和 macOS 上均以动态库交付，通过 C ABI/JNI 接入语言绑定。

```text
runtime/              Rust 核心、C ABI、平台导出配置及核心测试
packages/
  dart/               纯 Dart package
  kotlin/             Kotlin Android 库（AAR）
  swift/              Swift Package
tests/
  acceptance/         Flutter 宿主验收应用（不属于交付包）
  dm/                 DM AOT 对端与测试宿主
  fixtures/           数据、RPC 契约和 Android 加载测试夹具
config/               逐项注释的 runtime 初始化资源配置
scripts/              构建、校验和验收命令
docs/                 设计、契约和实现计划
third_party/          锁定依赖与许可证清单
build/                自动生成的最终库、符号和验收应用
```

- [Runtime 资源配置（含逐项注释和默认值）](config/runtime.example.jsonc)
- [详细设计](docs/detailed-design.md)
- [完整实现计划与当前状态](docs/implementation-plan.md)
- [注册中心生命周期设计与实现范围](docs/registry-lifecycle.md)
- [决策记录与可配置默认值](docs/detailed-design.md#15-决策记录与可配置默认值)

**P0～P9 已完成，本地 SDK 已交付。** 发布包、接入方式和交付要求见[发布说明](docs/release.md)。 三语言数据 API、本地 RPC 及 Android/macOS 自动 Inline/Shared RPC 已通过阶段验收。共享载荷通过真实句柄和只读映射交付，导出持有独立于 RPC，断连不破坏已有视图；公共 API 不暴露后端和回收操作。Core 自行实现 FlexBuffers 兼容子集，不集成完整上游库；规格见 [RPC](docs/rpc-wire.md)。三语言通过 `flex.debug` 统一分页、检查和持有追踪，默认关闭；见 [Debug](docs/detailed-design.md#12-debug-与可观测性)。

三平台仅支持 arm64：iOS 真机及模拟器、macOS Apple Silicon、Android arm64-v8a。已在 Android API 36 arm64 模拟器（三次冷启动）、macOS Release 沙箱 App/helper 和 iOS arm64 模拟器回归中通过；iOS 设备 Release/AOT RPC 与容量基准已在 iPhone 6s（iOS 15.8.5）完成三轮测试。

- [Bootstrap / C ABI 契约](docs/bootstrap-abi.md)
- [数据 API 与性能基线](docs/data-api.md)
- [P3 数据核心与支持集](docs/data-core.md)
- [平台和依赖基线](docs/platform-baseline.md)

```sh
python3 scripts/verify.py core
python3 scripts/verify.py apple
python3 scripts/build_acceptance.py apple
python3 scripts/smoke_app.py macos
python3 scripts/smoke_app.py ios
python3 scripts/smoke_data.py ios
python3 scripts/verify.py android
python3 scripts/build_acceptance.py android
python3 scripts/smoke_app.py android --device <adb-serial>
python3 scripts/smoke_data.py android --device <adb-serial>
# 使用临时 arm64 模拟器，结束后自动清理
python3 scripts/android_emulator.py
python3 scripts/benchmark_data.py all
python3 scripts/benchmark_rpc.py --runs 3 --profile
python3 scripts/benchmark_mobile.py ios --runs 3
# 越狱 iPhone Release/AOT：build 后用 TrollStore 安装输出的 Runner.ipa/Wake.ipa
python3 scripts/benchmark_ios_device.py build
python3 scripts/benchmark_ios_device.py run --host mobile@<ip> --runs 3
python3 scripts/benchmark_mobile.py android --runs 3
python3 scripts/benchmark_mobile.py android --isolates --runs 3
# 同进程 DM VM ↔ Flutter VM；显式使用已有 DM SDK
python3 scripts/verify_dm.py --dm-sdk /path/to/dart-sdk
python3 scripts/verify_dm_android.py --dm-sdk /path/to/dart-sdk --device <adb-serial>
python3 scripts/check_android_jni.py --device <adb-serial>
python3 scripts/release.py
python3 scripts/release.py --verify build/release/flex-1.0.0.tar.gz
```

`packages/dart` 是纯 Dart package，没有 Flutter plugin 或 MethodChannel。示例 App 自行链接原生库并管理 Engine 上下文。

DM↔Flutter 已在 macOS arm64 Release 沙箱 App 和 Android arm64 真机中通过：DM Dart 3.14.2 与 Flutter Dart 3.9.2 为同进程独立 VM，共用一份 Rust Core。覆盖双向/回调、256 KiB 数据、并发、取消/期限和 DM 正常关闭后 Flutter/保留数据存续。测试驱动仅使用指定 SDK 的 internal session ABI 8，DM 符号隐藏且动态库保留到进程退出；Android 另验证 root 线程预先附着 JNI、连续同步 Kotlin 调用和异常恢复；不代表 iOS DM 或强制卸载验收。脚本仅保留最新 App 与匹配符号，不修改 DM 工程。

原生产物由脚本生成；Apple 构建需要 arm64 Mac/Xcode/CocoaPods，Android 需要 SDK/NDK 与 Gradle。CI 使用相同脚本；Android 运行测试可使用 arm64 模拟器；临时 AVD 脚本要求已安装 API 36 google_apis_playstore arm64-v8a 镜像。

代码格式使用以下工具（Kotlin 为独立第三方工具）：

| 语言 | 格式化工具 |
| --- | --- |
| Dart | SDK [`dart format`](https://dart.dev/tools/dart-format) |
| Rust | 官方 [rustfmt / `cargo fmt`](https://github.com/rust-lang/rustfmt)，版本由 `rust-toolchain.toml` 锁定 |
| Swift | 官方 [`swift format`](https://github.com/swiftlang/swift-format) |
| Kotlin / Kotlin DSL | Meta/Facebook 的独立 [ktfmt](https://github.com/facebook/ktfmt) 0.64，`--kotlinlang-style`（非 JetBrains 官方工具） |

```sh
python3 -B scripts/format.py          # 格式化全部源码
python3 -B scripts/format.py --check  # 只检查，未格式化则失败
```

`--language kotlin` 可限定语言（dart、kotlin、swift、rust，可重复传入）。需安装对应 SDK，Kotlin 仅需 Java 17+；首次自动下载固定版本 JAR 到 `build/tools/ktfmt.jar`，每次验证 SHA-256，仅保留一份缓存，临时文件自动清理。离线可用 `KTFMT_JAR` 指定相同版本和校验值的 JAR；镜像地址可用 `KTFMT_DOWNLOAD_URL` 指定，校验值不变。验收、构建和打包入口按语言强制检查，缺少工具会失败。

VS Code 已配置 Dart/Rust/Swift 保存时格式化（需对应官方扩展）；Kotlin 使用统一脚本，可按需接入 ktfmt 编辑器插件。后续修改必须即时格式化并在完成前检查，见 [AGENTS.md](AGENTS.md)。

函数、构造函数、计算属性和类型声明之间保留一个空行，连续字段保持紧凑。统一脚本为 Dart/Swift/Rust 补全 SDK 格式化器不会主动添加的空行，注释和注解跟随声明；只在语法树确定的声明边界插入换行。首次运行会下载固定版本的 Tree-sitter 解析依赖，缓存于 `build/tools/declaration-parser`，不进入 SDK 发布包。

Release 按体积优化并 strip；Apple 保留匹配 UUID 的 dSYM，Android 保留匹配 Build ID 的未剥离 Core，验收应用另保留 Dart AOT 符号与 Android R8 mapping。符号随对应产物存放（XCFramework 内、`build/native/`、`build/symbols/android/` 或 `build/apps/<平台>/symbols/`）。每个交付项仅保留最新成功构建的一套产物与符号，失败构建不替换旧套件，中间文件自动清理。

普通调用统一 `registerCall`；单向流式使用 `registerStream / openStream`，消息广播且不回放，`close()` 显式结束会话。三语言用法、线程及取消契约见 [RPC API](docs/rpc-api.md)。

性能以[实测](docs/data-api.md#端到端采样)为准：复用、局部读取和嵌套记录构建有收益；小请求固定开销、数值数组、字符串及完整物化仍需按场景判断。iOS 模拟器及 Android 真机复测显示每次构建的收益随载荷和运行环境而变；未干预高频压力曾触发资源配额，受控延迟数据不能代替持续压力验收。发布归档位于 `build/release/`，只保留最新版本；不自动上传外部服务。
