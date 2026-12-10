# heartflow <img src="image/README/hiraeth-logo.svg" align="right" alt="Hiraeth" width="24%"/>

Rust 实现的终端 AI agent，二进制命令 hf。在 REPL 中通过流式输出与模型协作，可执行 shell、读写文件、检索代码、挂载 MCP 工具，并以任务循环自迭代完成多步工作。

文档：[文档源](https://github.com/SantaChains/heartflow/tree/main/docs/src) · [文档站](https://santachains.github.io/heartflow/) · [llms.txt](https://raw.githubusercontent.com/SantaChains/heartflow/main/llms.txt) · [llms-full.txt](https://raw.githubusercontent.com/SantaChains/heartflow/main/llms-full.txt) · [DeepWiki](https://deepwiki.com/SantaChains/heartflow) · [Context7](https://context7.com/SantaChains/heartflow) · [Zread](https://zread.ai/SantaChains/heartflow)

本文件是导航层，语义与细节见文档地图指向的页面。

![show it!](image/README/show.png)

## 从这里开始

安装通道四条，便携包与 crates.io 包随每次发布产出，资产名采用 Rust target triple（如 heartflow-<版本>-x86_64-pc-windows-msvc.zip）。

    scoop bucket add heartflow https://github.com/SantaChains/heartflow
    scoop install heartflow

    mise use -g github:SantaChains/heartflow           # 装最新版并写入全局配置
    mise use -g github:SantaChains/heartflow@1.9.0     # 锁定具体版本
    mise upgrade github:SantaChains/heartflow          # 升级到最新 Release

    cargo install heartflow
    cargo install --git https://github.com/SantaChains/heartflow --locked heartflow

scoop 在 Windows 上带自动更新。mise 走 GitHub Release 后端，按 OS/arch 自动选包并按校验和验证，Windows 与 Linux x86_64 零配置可用；单次试用 `mise x github:SantaChains/heartflow -- hf --version`，项目级锁定用 `mise use`（不带 -g）写入 .mise.toml。

从源码构建需要 Rust 1.95+，克隆后在仓库根目录运行 cargo build --release，产物为 target/release/hf（Windows 为 hf.exe）。

首次运行设置密钥后无参数启动即进入 REPL。

    export ANTHROPIC_AUTH_TOKEN=sk-...
    hf

    export DEEPSEEK_API_KEY=sk-...
    hf --provider deepseek

进不去 REPL 或输出乱码通常来自终端环境：密钥需在当前 shell 设置，Windows 的 GBK 代码页需切到 65001，排查步骤见 docs/src/quickstart.md。

## 能做什么

- 真流式：SSE 增量推送，思考与正文实时渲染，markdown 渲染与轻量代码着色。
- 三方言：Anthropic Messages、OpenAI Chat Completions、OpenAI Responses；内置 DeepSeek，自定义 provider 按 protocol 选方言。
- 原生工具：bash、文件读写编辑、glob/grep/语义检索、apply_patch、todo、ask_user、会话回溯、图像生成、记忆增删改、web 搜索抓取；只读工具并行批跑，写类与交互式工具严格串行。
- MCP：JSON-RPC 2.0 双传输，本地 stdio 与远程 Streamable-HTTP/SSE，只读工具在受限权限模式下放行。
- 任务循环：todo_write 登记计划，未完成自动续推；每回合步数预算（默认 64 次），收尾预警与自动无工具收尾请求，`[turn] max_iterations` 可调。
- 联网与站点策略：web_search 多引擎融合，web_fetch 逐跳校验重定向、按 charset 解码、长页分页；读不了的站点按策略表剔除搜索、拒绝抓取并给换来源指引。
- 规划与任务环：/plan approve 后逐任务在新鲜上下文执行，确定性 verify，失败按重试、换策略、询问升级。
- 上下文工程：超半窗时 summarize-then-compact，摘要按近期加权，/pin 消息逐字存活，/compact 手动压缩。
- 会话与检索：每会话一份权威 JSON 快照原子写入，每回合镜像进 SQLite 历史库，FTS5 trigram 中英文通吃。
- 自迭代记忆：用户层与项目层 MEMORY.md，/remember 手动追加，硬坑自动记录，非向量嵌入。
- 管道：stdin 被管道时读入为上下文，--quiet 只输出答案，--json 输出结构化结果。
- 配置热重载：每回合边界按 mtime 探测 config、theme、keymap、settings、provider 五面，逐面生效。
- 权限：read-only、workspace-write、full、plan、spec、loop 六值，/mode 热切换。
- 终端体验：ratatui 内联视口、参数候选补全、OSC 133 shell 集成、双超时与子进程 kill_on_drop 的健壮性保障。

## 命令速查

CLI 用法。

    hf [--provider NAME] [--model MODEL]            进入 REPL，等价 hf chat
    hf -c|--config FILE ...                         最高优先级配置层，.json 结尾按 JSON 解析
    hf prompt TEXT                                  单次提问，流式输出
    hf -p TEXT                                      prompt 的短写法
    hf prompt -q|--quiet TEXT                       只打印答案
    hf prompt --json TEXT                           输出 {text, usage, session_id}
    echo TEXT | hf prompt "指令"                     stdin 作为上下文与指令拼接
    hf search QUERY [--limit N] [--json]             跨会话全文检索
    hf --resume[=SESSION.json] [--run /compact]      恢复会话并可选立即执行命令
    hf config export [SURFACE] [--output FILE]       导出配置，SURFACE=config|theme|keymap|settings|provider
    hf config import FILE                            导入配置，自动备份 .bak
    hf doctor [--fix] [--ai]                         诊断环境，--fix 应用安全修复
    hf init [--force]                                生成 AGENTS.md 骨架
    hf --provider NAME models [--balance]            列模型，发现的模型回写目录
    hf system-prompt [--cwd PATH] [--date YYYY-MM-DD] 打印系统提示词
    hf capabilities                                 打印能力矩阵（系统保证 vs Agent 判断）
    hf -v | -V | --version                           打印版本号

exit code 为 0 成功、1 运行时或 provider 错误、2 用法错误。--provider 与 --model 是全局 flag，须置于子命令之前。

REPL 命令。

    /help /status /model [NAME] /provider [NAME] [MODEL] /models
    /bootstrap <provider> [MODEL] [--reorganize] /mode [NAME]
    /web on|off|local /effort none|low|medium|high|max /summary off|brief|detailed
    /plan [GOAL|approve|end|status] /spec [GOAL|approve [PATH]|end|status|list]
    /schedule /mission /compact /pin /focus /save /clear
    /sessions [FILTER] /open N|TOPIC /remember T /search Q /mcp /expand [ID]
    /checkpoints /restore N [--purge]
    /queue [send [--lane]|lane|edit|remove|move|relane|merge|pop|clear]
    /guide [TASK|draft T|queue T] /jobs [spawn [--write]|stop|log]
    /init /restart /exit

/quit 是 /exit 的别名，!CMD 不经模型直接跑 shell 命令。

## 配置

优先级从高到低：CLI 参数，然后 -c/--config 显式文件，然后项目 .heartflow/config.toml，然后用户 ~/.heartflow/config.toml，然后内置 provider 表，最后环境变量。同名字段逐项覆盖，坏字段跳过并告警。

最小可用配置如下。

    version = 1

    [provider.deepseek]
    protocol = "openai"
    base_url = "https://api.deepseek.com/v1"
    api_key_env = "DEEPSEEK_API_KEY"
    model = "deepseek-flash"
    max_tokens = 4096
    context_window = 65536

全部字段、theme/keymap/settings/provider 四面与代理规则见 configuration.md，环境变量与密钥变量清单见 env-vars.md。

## Agent 资产

仓库指令文件以 AGENTS.md 为主注入系统提示词，含 AGENTS.local.md 并逐级向上到仓库根；仅当同目录没有 AGENTS.md 时才回退旧名 CLAUDE.md，排他回退避免双注入。hf init 与 REPL /init 生成中性骨架。

规则与技能分用户层与项目层，项目同名覆盖用户层。

    ~/.agent/rules/*.md        全量注入，按名排序，上限 32 个，单个截断 32KB
    ~/.agent/skills/*/SKILL.md 仅注入 name 与 description 元数据，上限 64 个，正文按需读取
    .agent/...                 项目层同构

## 文档地图

| 主题 | 页面 |
| --- | --- |
| 安装与构建 | docs/src/installation.md |
| 首次运行与终端排查 | docs/src/quickstart.md |
| CLI 语义与退出码 | docs/src/cli.md |
| REPL 全部命令 | docs/src/repl.md |
| 原生工具与外部 CLI 感知 | docs/src/tools.md |
| MCP 两种传输 | docs/src/mcp-servers.md |
| 配置五面与目录 | docs/src/configuration.md |
| 环境变量清单 | docs/src/env-vars.md |
| 会话快照与历史库 | docs/src/sessions.md |
| Agent 资产与自迭代记忆 | docs/src/agent-assets.md |
| 管道与脚本串联 | docs/src/piping.md |
| 架构、健壮性、终端伴侣 | docs/src/architecture.md |
| 已知问题与登记纪律 | docs/src/known-issues.md |
| 活动路线图与暂缓清单 | docs/src/roadmap.md、docs/src/roadmap-deferred.md |
| 发布验收 | docs/src/release-qa.md |
| 贡献约定 | docs/src/contributing.md |
| AI 工具与文档接入 | docs/src/ai-integration.md |
| 致谢与第三方代码 | docs/src/acknowledgements.md |

超出 mdBook 树的历史调研与设计稿在 docs/history/，入库但不进文档站与 llms-full.txt。

## 开发

提交前四条门全绿。pedantic 级 clippy 仅提示，clippy::all 正确性 lint 阻断。

    cargo fmt --all -- --check
    cargo test --workspace
    cargo build --release
    cargo clippy --workspace --all-targets -- -D warnings -A clippy::pedantic

推 main 会触发自动发版。贡献细节（panic 预算棘轮、cassette 纪律、发布流程）见 contributing.md 与 AGENTS.md。

## 未实现方向

以下方向已规划但尚未实现，完整判据见 docs/src/roadmap.md。

- Browser use 与 computer use：驱动浏览器与 Windows 桌面操作。
- DeepSeek 服务端原生联网搜索：Responses 方言已可用，服务端内置搜索未接。
- hf logs 子命令：日志目前只走 stderr，落盘需新增子系统。
- 全局开关 --no-confirm 与 --color：会改变安全与渲染语义，按需评估。

## 致谢与许可

部分工具脚本与设计取舍参考 jcode，MIT License，Copyright (c) 2025 Jeremy Huang。scripts/check_panic_budget.py 衍生自其同名脚本。MIT 许可全文见仓库根 NOTICE，衍生细节与双许可说明见 docs/src/acknowledgements.md。

本项目自身以 Apache License 2.0 开源，见 LICENSE。
