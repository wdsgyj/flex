# 本地发布

版本为 1.0.0；交付纯 Dart package、Android AAR 和含动态 XCFramework 的 Swift Package，进程内只加载一份 Core。发布脚本生成本地 SDK，不上传 pub.dev、Maven 或其他外部服务。

以下构建命令在源码仓库根目录执行：

```sh
python3 scripts/verify.py core
python3 scripts/verify.py apple
python3 scripts/verify.py android
python3 scripts/check_android_jni.py --device <ADB序列号>
python3 scripts/build_acceptance.py apple
python3 scripts/build_acceptance.py android
python3 scripts/smoke_app.py macos
python3 scripts/smoke_app.py ios
python3 scripts/android_emulator.py --runs 3
python3 scripts/benchmark_rpc.py --runs 3 --profile
python3 scripts/release.py
python3 scripts/release.py --verify build/release/flex-1.0.0.tar.gz
```

只构建一个平台时可用 `release.py --platform apple|android`。相同输入文件生成相同归档字节；不同 Xcode/NDK/Rust 或签名配置可能改变二进制，不承诺跨工具链位相同。所有构建使用锁文件，失败不替换最新交付套件，临时输出自动删除。

归档含逐文件 SHA-256 清单、当前 ABI 契约、依赖版本/许可原文和配套符号。Apple dSYM 的 UUID、Android Build ID 与 text 节在打包前检查；独立 Swift 二进制 Package 消费者与 Dart AOT 消费者另行编译、运行及分析。签名默认为本地 ad-hoc，iOS 设备宿主无分发签名；商店提交和外部发布不属于本地 SDK 交付。

- Dart：将归档 `dart/` 作为 path 依赖；App 使用 `Flex()` / `FlexRuntime()`，无需填写动态库名称：Android 内部固定打开 `libflex_runtime.so`，Apple 在宿主启动加载 framework 后使用 `DynamicLibrary.process()`。独立 Dart CLI 可用 `Flex(libraryPath: path)` / `FlexRuntime(libraryPath: path)` 明确指定库；首次通信默认惰性初始化 local。
- Swift：将归档 `swift/` 作为本地 Swift Package，选择 FlexBootstrap product；使用其中动态 XCFramework 并由 App 嵌入/签名。不要再链接开发树的 `-lflex_runtime` shim 或另一份 Core。
- Android：`implementation(files("flex-runtime.aar"))`，同一个 AAR 提供 Kotlin 包装、JNI 注册、FFI 符号及 consumer R8 rules；最低 API 26，只支持 arm64-v8a。宿主使用 JVM 17/Kotlin 2.1，并添加 `implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.10.2")`；直接引用 AAR 的 Java 宿主另加 `implementation("org.jetbrains.kotlin:kotlin-stdlib:2.1.0")`。文件 AAR 依赖不会携带传递依赖，勿将协程运行库打入 AAR 造成重复类。

三语言共享唯一 Core；默认惰性初始化 local，主动配置及 local→server/client 升级见 [bootstrap](bootstrap-abi.md)；每个 Engine/isolate 打开独立 Context，退出时关闭自身上下文。域凭证由可信宿主交付，注册中心不自动选主。iOS 使用 local；Android/macOS 可选同应用私有目录或 Android abstract socket。地址超长明确失败，不截断、不修改进程工作目录。使用 `register/lookup` 获取 Connection；发现异步，调用时仍检查可用性。

仅维护当前设计，不保证旧接口、二进制或开发快照兼容，不保留历史入口、别名和配置转换。Rust Core、C 头文件与三语言绑定作为一套交付并同步升级。ABI 一致性检查位于 `scripts/check_abi.py`，当前结构契约位于 `tests/fixtures/abi.json`；协议坏帧样例位于 `tests/fixtures/protocol/`。这些测试用于发现当前组件不一致，不冻结旧设计。握手继续拒绝不匹配的协议标识、未知能力和 flags。

数据是 FlexBuffers 明确子集，见 [支持集](data-core.md)；语言 API 无 Dynamic Value、方法枚举或公共内存回收操作。线程、取消/结果未知和显式恢复见 [RPC API](rpc-api.md)。Debug 排查见[详细设计 §12](detailed-design.md#12-debug-与可观测性)。保留匹配符号，使用 `atos` / `llvm-addr2line` 和 Dart AOT/R8 符号定位崩溃。

支持范围和实际运行覆盖见[平台基线](platform-baseline.md)。最低系统版本通过部署目标、API 可用性编译和导入符号检查，不将其等同于在所有旧 OS 上运行过；无连接的 iPhone，未验证设备运行与商店签名。
