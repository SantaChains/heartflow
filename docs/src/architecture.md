# 架构

Workspace 结构（`crates/*`，依赖单向 `cli → {provider, runtime, api, tools, mcp, store, commands}`，`provider → {api, runtime}`；`runtime` 不感知传输细节）：

```text
crates/
├── api       传输层：Anthropic / OpenAI Chat / OpenAI Responses 客户端、SSE 解析、重试
├── runtime   会话循环：流消费、工具调度、compact、系统提示词、权限、doc_search
├── tools     原生工具实现与注册
├── mcp       MCP 客户端（stdio 与 Streamable-HTTP/SSE JSON-RPC 2.0）
├── commands  请求/响应数据结构
├── store     系统级 SQLite 历史库：FTS5 全文检索、用量聚合、事务写入、best-effort 镜像
├── provider  provider 配置解析与协议桥接（阻塞 api 客户端 → 异步 TurnStream）
├── proxy     统一出站代理解析与路由：config/环境变量/系统代理优先级、Clash 风格规则匹配
└── cli       hf 入口：REPL、配置、渲染、输入编辑
```

发布顺序即依赖拓扑的线性化：`heartflow-runtime → heartflow-api → heartflow-provider → heartflow-mcp → heartflow-tools → heartflow-store → heartflow-commands → heartflow`（`scripts/release.sh` 为唯一事实源）。

## 上下文注入纪律

磁盘转录 ≠ 喂给模型的注入视图。每次构造请求时，`conversation.rs::build_replay_messages` 会把超出最近 `replay_verbatim_tail`（默认 12）条的旧 `tool_result` 正文折成占位，落盘 session 仍存全文；`tool_use`/`tool_result` 配对与顺序不可破，`/pin` 的消息不改写。Memory 段按 user/project 两层公平夹紧，防避坑条目被饿死。

## 健壮性

connect/read 双超时、子进程 `kill_on_drop`、全链路 UTF-8（BOM 剥除、非 UTF-8 字节经 `chardetng` 嗅探 + `encoding_rs` 解码 GBK 等遗留码页、CJK 宽度对齐）、工具输出 32K 截断、缓存目录剪枝；工具入参执行前用 `jsonschema` crate 做完整 JSON-Schema 校验。

Windows 侧对 PowerShell 输出做编码前缀处理，避免 UTF-8 字节被错误解码成乱码。

转发 provider 之前先对 MCP schema 做规整：object 类型补 `properties`，array 类型补 `items`，单元素的 type 联合折叠为单个类型。规整后的 schema 再送往 provider，避免严格校验端拒收合法但不完整的工具描述。

## 终端伴侣（mascot）

REPL 内置一个小机器形象，纯几何、零素材、零第三方动画库，实现在 `crates/cli/src/mascot.rs`。它呼应 agent 状态。

- 启动横幅用 braille 点阵。每格 2×4 子像素，与 ratatui `Canvas`/`Marker::Braille` 同源编码。它绘出会呼吸、浮动的圆脸，并随节律眨眼。
- 横幅右侧用同一 half-block 管线绘制项目标识 Hiraeth。3×5 像素字体 @2× 光栅化，I 用窄形单列茎。整幅纯点阵数据，零字体依赖，77 列内不折行。
- 空闲输入框右端有一枚单行眼睛伴侣。终端过窄时自动隐藏，从不挤占输入。
- 工具运行状态行用扫描表情替代通用 spinner。
- 渲染借鉴 TermAVG 的像素缓冲到终端格点编码分层。
- 动画由临界阻尼弹簧积分器驱动，与所参考的 JS 实现同一类数学。仅在时钟或状态变化时重算，配合 ratatui diff 使静帧开销近零。
- 造型全为自绘几何与点阵，不含外部素材或商标，配色沿用主题。
- 半块真彩合成作为 ratatui 全屏重构 P4 的升级路径预留。
- `idle`/`thinking`/`busy`/`done`/`error` 五态状态机与多行彩色投影是就绪的公共 API。随 ratatui 状态栏 P4-c.3 接入后全量点亮。
