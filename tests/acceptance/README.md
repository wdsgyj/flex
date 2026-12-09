# 平台验收应用

仅用于验证 Dart、Kotlin、Swift 共用同一个 Rust 动态 Core，以及多 Flutter Engine 上下文的独立生命周期。不是 Flutter plugin，不作为 SDK 交付。

直接依赖 `../../packages/dart`；Android 宿主链接构建生成的 AAR，Apple 宿主编译 Swift 包装并嵌入 XCFramework。仅支持 arm64。

在仓库根目录运行：

```sh
python3 scripts/verify.py apple
python3 scripts/build_acceptance.py apple
python3 scripts/smoke_app.py macos
python3 scripts/smoke_app.py ios
python3 scripts/verify.py android
python3 scripts/build_acceptance.py android
python3 scripts/smoke_app.py android --device <adb-serial>
```

构建脚本清理中间产物，最终应用保留在 `build/apps/`。
