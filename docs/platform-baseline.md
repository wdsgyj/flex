# 平台与依赖基线

| 项目 | 基线 |
| --- | --- |
| Rust | 1.100.1，Rust 2024，Cargo.lock / --locked |
| Flutter / Dart | Flutter >=3.35，Dart >=3.9；交付纯 Dart package，Flutter 只用于验收 App |
| Kotlin / JVM | Kotlin 2.1.0，kotlinx.coroutines 1.10.2，JVM 17，Gradle 8.14.3，AGP 8.9.1 |
| Swift | Swift 6 工具链；SPM Swift 6，示例 App Swift 5 模式 |
| iOS | >=15，arm64 真机与模拟器，仅进程内 |
| macOS | >=12，仅 arm64；宿主提供获准访问的私有短目录 |
| Android | API >=26，仅 arm64-v8a，NDK 27.3.13750724，16 KiB ELF 对齐 |
| Linux | 仅 Rust/CI 测试，不交付语言包 |

当前验收：macOS 27.2.1/Xcode 27.2、iOS 27 arm64 模拟器、Android API 36 arm64 模拟器及 22127RK46C / SM8550 真机（Android 16）。最低部署目标及 Android API 26 强导入符号经静态校验；不等同于在所有旧 OS 上运行过。iOS 设备 Release 已链接，没有执行 iPhone 真机运行或分发签名。

DM 组合另有 macOS arm64 Release 沙箱 App 端到端验收：DM SDK 2026-12-08_01-36-45-058（Dart 3.14.2）与 Flutter 3.35.7（Dart 3.9.2）独立 VM/同进程/同一 Core；使用 DM internal session ABI 8 的测试驱动及 macOS >=14 链接目标。scripts/verify_dm.py --dm-sdk <SDK目录> 可重跑；Android 真机另由 scripts/verify_dm_android.py 验收，root session 启动前附着 JNI，并覆盖同步 Kotlin handler；未覆盖 iOS DM 或动态库卸载。

FlexBuffers 格式参考 Google FlatBuffers v25.12.19 / Apache-2.0；Core 自行实现兼容子集，不集成完整上游库。官方 Python 同版本实现仅在测试临时目录中使用，版本与 SHA-256 锁定在机器清单。Rust 依赖版本、校验和与 SPDX 许可见 [机器清单](../third_party/dependencies.json)，由 scripts/dependency_manifest.py 校验；Dart ffi 2.1.4 为 BSD-3-Clause，Kotlin stdlib 与 kotlinx.coroutines 为 Apache-2.0，Flutter/Dart SDK 为 BSD-3-Clause。使用 crates.io / pub.dev 与锁文件，不依赖开发机镜像设置。

Bootstrap/发现/C ABI 约束见 [bootstrap-abi.md](bootstrap-abi.md)。数据 fixtures 已在 P3 执行核心语义与独立 wire 互通测试，三语言数据 API 已在 P4 验收；RPC fixtures 已用于 P5 本地与 P6/P7 Inline/Shared 与 P8 诊断/故障验收。P3/P4 Android 均使用 API 36 arm64 模拟器验证；P4 不要求真机。
