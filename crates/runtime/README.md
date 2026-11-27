# heartflow-runtime

heartflow 的会话循环核心：流消费、工具调度、上下文压缩、系统提示词组装，以及权限类型与策略执行（模式字符串解析在 `crates/cli/src/permissions.rs`）。协议无关，不感知传输细节。

heartflow 家族的库组件，终端工具与使用文档见 [heartflow](https://crates.io/crates/heartflow)。
