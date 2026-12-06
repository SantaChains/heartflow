<!-- llms-desc: 全部环境变量清单：provider 密钥与基址、权限模式、上下文压缩、job 并发、超时、代理、搜索与诊断开关。 -->

# 环境变量

| 变量 | 作用 |
|------|------|
| ANTHROPIC_AUTH_TOKEN / ANTHROPIC_API_KEY / ANTHROPIC_BASE_URL | 环境型 provider 的密钥与基址 |
| DEEPSEEK_API_KEY | 内置 deepseek provider 密钥（默认模型 `deepseek-flash`） |
| ZAI_API_KEY / ZHIPU_API_KEY / MOONSHOT_API_KEY / DASHSCOPE_API_KEY / OPENAI_API_KEY | 内置 zai（智谱国际）/ zhipu / kimi / qwen / openai provider 的密钥 |
| DEEPSEEK_BASE_URL / ZAI_BASE_URL / ZHIPU_BASE_URL / MOONSHOT_BASE_URL / DASHSCOPE_BASE_URL / OPENAI_BASE_URL / ANTHROPIC_BASE_URL | 重定向内置 provider 的基址（镜像/自建端点免改配置切换）；优先级位于显式 config `base_url` 之下、内置默认之上 |
| HEARTFLOW_LOG | 日志级别门，默认 warn，输出至 stderr |
| HEARTFLOW_PERMISSION_MODE | 六值：read-only / workspace-write（交互式默认）/ full（非交互默认）/ plan / spec / loop；auto = full。REPL 内 /mode 可切全部六值；plan 另由 /plan 进入、spec 由 /spec 进入、loop 由 /mode loop 或 autopilot 进入。spec 只可写 `.heartflow/specs/` 下的 Markdown，loop 按 full 策略执行 |
| HEARTFLOW_SHELL | 覆盖 bash 工具的 shell 程序 |
| HEARTFLOW_MAX_ITERATIONS | 每回合步数预算（一次模型请求记一步），优先级高于 `config.toml` 的 `[turn] max_iterations`。未设或 0 视为未设，回落配置值，再回落内置默认 64；剩余 ≤8 步起每请求向模型注入收尾预警，上限触发后追加一次不带工具的收尾请求，界面以醒目停止状态收尾 |
| HEARTFLOW_WEB_BLOCKED_SITES | `web_search`/`web_fetch` 的站点屏蔽表追加项，逗号分隔主机名（如 `reddit.com,medium.com`），叠在种子表（知乎/微信公众号/小红书/微博/LinkedIn/抖音/头条）之上只增不减；非法条目（IP 字面量、单段、坏字符）在搜索 `note` 点名不阻断 |
| HEARTFLOW_AUTO_COMPACT_TOKENS | 模型上下文窗口 tokens；设后即启用回合内 `>50%` 预压缩，未设则回退到 `config.toml` 的 `[provider] context_window`，两者皆无则关闭。用 `hf --provider NAME models` 查窗口 |
| HEARTFLOW_COMPACT_TRIGGER | 窗口模式下的软触发口径：`half-window`（默认，估算 ≥ 窗口/2）/ `ds4`（估算 ≥ 85%×窗口，或剩余 ≤ min(8192, 窗口/4)）。仅在窗口模式生效；绝对阈值模式不受影响 |
| HEARTFLOW_COMPACT_TAIL_BUDGET | 压缩保留尾的 token 上限（默认 0 = 关闭，纯条数切割）。超预算时切割点前移、把更多旧消息并入摘要，且绝不孤立 tool_result；单条消息独超预算时保留并如实上报 |
| HEARTFLOW_COMPACT_HARD_TRIGGER | 设 `1`/`true`/`on` 启用硬触发（D4.2）：provider 以「超上下文窗口」拒绝请求时立即压缩并**重试该请求一次**（第二次拒绝如实失败；仅窗口模式生效）。默认关闭 |
| HEARTFLOW_COMPACT_SUMMARY | 压缩续延摘要来源（D4.5）：`model`/`llm` = 压缩前用一次 provider 调用按 durable-task-state 契约摘要被丢弃区域（失败自动降级确定性摘要，压缩本身绝不失败）；默认确定性截断摘要 |
| HEARTFLOW_REPLAY_VERBATIM_TAIL | 恢复注入时逐字保留的最近 tool_result 条数（默认 12；`>0` 生效，否则回落默认） |
| HEARTFLOW_CASSETTE | 传输层录制/回放：`record:<path>` 把每个回合的（请求, AgentEvent 流）追加写盘；`replay:<path>` 离线逐字节比对请求并回放事件（不联网、不需密钥）。已录真实夹具与离线回放集成套件见 `crates/provider/tests/fixtures/`——流式路径改动的铁律前置（roadmap §11.5） |
| HEARTFLOW_POST_EDIT_DIAGNOSTICS | 设 `0` 关闭写后诊断（写类工具改动 `.rs`/`Cargo.toml` 后自动跑 `cargo check --message-format=short` 并把结果回注进同一工具结果；默认开启） |
| HEARTFLOW_DIAGNOSTICS_TIMEOUT_SECS | 单次写后 `cargo check` 的超时秒数（默认 60；`>0` 生效）。超时按降级账本计数，不阻断工具调用 |
| HEARTFLOW_JOB_SLOTS | 子代理 job 的并发槽位数（默认 3；`>0` 生效）。超出的 job 排队等槽 |
| HEARTFLOW_JOB_MAX_PENDING | queued+running 的 job 积压上限（默认 20；`>0` 生效）。满则 `/jobs spawn` 拒绝 |
| HEARTFLOW_JOB_TIMEOUT_SECS | 单个 running job 的墙钟超时秒数（默认 1800；`0` 关闭）。到期协作式停止（在飞 LLM 调用先完成），终态附注「wall-clock timeout … NOT finished」；计时从 Queued→Running 翻转开始，排队等待不计入 |
| HEARTFLOW_BASH_IDLE_TIMEOUT_MS | 前台命令的「无输出挂起」看门狗毫秒数（默认关闭；`>0` 生效）。命令在两条流上连续这么久没有任何输出即按挂死终止，结果标 `interrupted` + `idle_timeout`，静默前的部分输出保留；后台任务不受此看门狗约束 |
| HEARTFLOW_IMAGE_API_KEY / HEARTFLOW_IMAGE_BASE_URL / HEARTFLOW_IMAGE_MODEL / HEARTFLOW_IMAGE_SIZE | 配置后启用 `generate_image` 工具并参数化端点、模型与尺寸 |
| HEARTFLOW_COOKIE_JAR | 指向一个文件即开启 `web_fetch` 的会话 cookie 复用 |
| HEARTFLOW_SEARCH_ENGINES | `web_search` 查询的引擎，逗号分隔：`ddg`（别名 `duckduckgo`）、`bing`、`searxng:<实例地址>`。未设或留空为 `ddg,bing`；不可用的条目在结果 `note` 里点名，全部不可用时回落默认 |
| HEARTFLOW_PROXY | 传输代理 URL（如 `http://127.0.0.1:7890`、`socks5://127.0.0.1:1080`）。优先级高于 `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY` 与 Windows 系统代理，低于 `config.toml` 的 `[proxy] address` |
| HEARTFLOW_PROXY_MODE | `direct`（完全不走代理，忽略环境与系统代理）/ `auto`（默认）/ `global`。见配置文档的 `[proxy]` 节 |
| HEARTFLOW_NO_PROXY | 逗号分隔的 bypass 列表（主机、`.后缀`、IP、CIDR、`*`），与 `[proxy] no_proxy` 合并生效 |
| HEARTFLOW_CONFIG_HOME | 覆盖用户配置根（默认 `~/.heartflow`）的 config.toml 查找位置 |
| HEARTFLOW_RESTART_DEPTH | 内部重启深度守卫（`/restart` 链式重启用，勿手工设置） |