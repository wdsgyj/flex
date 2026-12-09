# P3 数据核心契约

Core 自行实现 FlexBuffers 兼容子集，**产品不集成或复制整套 FlexBuffers 库**。格式未作私有修改。三语言数据 API 已在 P4 实现，见[数据 API](data-api.md)。

评估基准为 Google FlatBuffers v25.12.19 / Apache-2.0。上游 Rust reader 主要按访问路径检查，不满足完整外部输入验证要求；builder 默认共享 key 池和临时描述符，重复 key 会 panic，NUL key 检查不适合作为 release 输入边界。因此采用自有 reader/builder，并以官方 Python 同版本实现独立交叉读写。Python wheel 锁定 SHA-256，仅在测试临时目录下载、执行和清理；产品依赖保持不变。

## 格式与访问

| 语义 | 受支持的 wire 类型 |
| --- | --- |
| Null / Bool | NULL / BOOL，严格检查值 |
| Int64 | INT / INDIRECT_INT，1/2/4/8 字节 |
| Float64 | FLOAT / INDIRECT_FLOAT，4/8 字节，读取提升为 f64 |
| String / Bytes | STRING / BLOB |
| Map / List | MAP / 非 typed VECTOR |
| Int64List / Float64List | 对应 typed vector，兼容长度 2/3/4 的 fixed vector |

不支持 unsigned、独立 KEY、String/Key/Bool typed vector；合法但超出子集的数据返回 `UnsupportedType`，不自动窄化。构建端保持显式 List 类型，不按内容自动改为 typed vector。只接受 Map/List 根。

Map key 是合法 UTF-8，按字节排序和精确匹配，不做 Unicode 归一化；允许空 key，拒绝 U+0000、重复 key。String 值允许内嵌 NUL。缺失 key 与 Null 分开，getter 不做数值/类型转换；默认值只处理缺失。

Map 查询直接二分比较 backing 中的 UTF-8 字节，不创建语言字符串或完整语言 Map。String/Bytes 和数值列表提供只读视图；数值按小端读取，不假定宿主内存对齐。三语言查询 key 的准备成本与 AOT 实测见[数据 API](data-api.md)，不作通用零分配承诺。

## 验证、构建和存储

默认单消息 16 MiB、容器深度 64、单容器 100 万项、验证/单次查询工作量 64 MiB；资源策略可通过初始化 `resources` 调整，详见[配置模板](../config/runtime.example.jsonc)。验证使用显式栈，深度不再受旧 128 上限限制。导入检查宽度、范围、偏移/乘法溢出、容器表、字符串终止/UTF-8、key 顺序/重复和工作预算。引用对象必须完整位于引用槽之前，空容器允许同地址，阻止循环及引用父容器。重复别名每次计费，限制遍历放大。验证完成后按需读子节点，不物化整棵对象树。

Builder 只在同步构建回调及其所属线程/嵌套作用域中有效。构建完成或子回调退出后操作返回 `BuilderEnded`；子回调执行时修改父 builder 返回 `BuilderScope`。任何修改失败均使整次构建失败，即使业务吞掉错误也不能发布半成品。重复 key 返回错误，不覆盖或 panic。

构建缓冲可增长，引用用偏移表示；成功发布后不可变。内部 Owner 持有可替换的 Storage，当前为堆存储，子视图共同保活。可转入 owned Vec，外部 C 输入在验证后拷贝至受控存储。映射/池化在 P7 实现；无公共 Document、dispose 或 OS 内存释放时机承诺。

## 绑定内部 ABI 与诊断

[C 头文件](../runtime/include/flex_runtime.h) 是固定宽度数据 ABI 的权威定义：严格 getter、子视图、回调 builder、导入和内部 retain/release/finalizer。句柄为不可复用整数 token，最多 4096 个；builder token 仅所属线程有效，最多 128 个嵌套/重入回调；三语言使用语言侧 writer；Rust/C 可直接使用 native callback builder，两者共享数据验证和配额。回调期间不持全局锁；外语异常必须由绑定截获。

[writer ABI](../runtime/include/flex_runtime.h) 为三语言本地编码提供受预算管理的线程内存储租约；扩容可能迁移，提交/撤销后 token 失效，提交失败也终结租约。所有声明集中在同一头文件，与当前实现一起修改。Debug 另列出临时 writer、所属线程及其容量/元数据存储关系。

`FlexDataInfo` 返回 backing 的位置/宽度元数据，借用指针期间绑定必须保活对应 owner。它不是把子视图重新编码为根消息；容量/owner 信息仅供内部访问与诊断，不表示回收承诺。bootstrap Debug 快照增加数据 handle→owner、存储容量及持有数，列表有界且不保活存储、不读取载荷。

数据错误码 20–29 和 ABI/instance 检查见头文件；失败输出清零。外部指针必须有效、对齐、不重叠且在调用中保持不变，空指针/长度检查无法验证任意外语内存。

## 验收入口

`scripts/verify.py core` 执行固定上游样例、300 组随机双向互通、6 万次输入变异及范围/预算/保活/逃逸/并发 ABI 测试。`verify.py apple` 追加 stripped macOS 动态库互通；`smoke_data.py macos|ios|android` 用 C 探针直接链接当前交付库，覆盖目标设备数据 ABI。产物、符号和临时文件清理沿用统一构建规则。
