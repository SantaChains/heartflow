# heartflow <img src="image/README/hiraeth-logo.svg" align="right" alt="Hiraeth" width="24%"/>

Rust 实现的终端 AI agent，二进制命令 hf。在 REPL 中通过流式输出与模型协作，可执行 shell、读写文件、检索代码、挂载 MCP 工具，并以任务循环自迭代完成多步工作。

仓库：github.com/SantaChains/heartflow

文档入口：[文档源](https://github.com/SantaChains/heartflow/tree/main/docs/src) · [文档站](https://santachains.github.io/heartflow/) · [llms.txt](https://raw.githubusercontent.com/SantaChains/heartflow/main/llms.txt) · [llms-full.txt](https://raw.githubusercontent.com/SantaChains/heartflow/main/llms-full.txt) · [DeepWiki](https://deepwiki.com/SantaChains/heartflow) · [Context7](https://context7.com/SantaChains/heartflow) · [Zread](https://zread.ai/SantaChains/heartflow)。站点由 .github/workflows/docs.yml 构建发布，仓库 Pages 配为 GitHub Actions 源，/api 挂 rustdoc。细节见 docs/src/ai-integration.md。

本文件是导航层。命令的语义、参数细节和设计判据见下方文档地图指向的对应页面。

![show it!](image/README/show.png)
[![FOSSA Status](https://app.fossa.com/api/projects/git%2Bgithub.com%2FSantaChains%2Fheartflow.svg?type=shield)](https://app.fossa.com/projects/git%2Bgithub.com%2FSantaChains%2Fheartflow?ref=badge_shield)

## 从这里开始

五条安装通道。Windows amd64 便携包、Linux x86_64 便携包与 crates.io 包随每次发布产出。

    scoop bucket add heartflow https://github.com/SantaChains/heartflow
    scoop install heartflow

    mise use -g github:SantaChains/heartflow
    cargo install heartflow
    cargo install --git https://github.com/SantaChains/heartflow --locked heartflow

scoop 在 Windows 上带自动更新。便携包资产名采用 Rust target triple（如 heartflow-<版本>-x86_64-pc-windows-msvc.zip），旧名 win-amd64 双写保留一至两个版本供既有链接使用。

mise 使用方法：

    mise use -g github:SantaChains/heartflow          # 装最新版并写入全局配置
    mise use -g github:SantaChains/heartflow@1.7.0    # 锁定具体版本
    mise exec -- hf                                    # 单次执行，不落全局
    mise x github:SantaChains/heartflow -- hf --version
    mise upgrade github:SantaChains/heartflow          # 升级到最新 Release
    mise uninstall github:SantaChains/heartflow        # 移除

mise 走 GitHub Release 后端，按 OS/arch 从 target-triple 资产名自动选包并按校验和验证，Windows 与 Linux x86_64 均零配置可用；项目级锁定用 mise use（不带 -g）写入 .mise.toml 随仓库走。

cargo install 从 crates.io 源码安装；便携 zip 从 Releases 下载对应平台压缩包（hf 在压缩包根目录），解压后把目录加入 PATH。其他平台从源码构建。

从源码构建需要 Rust 1.95+。克隆后在仓库根目录运行 cargo build --release，产物为 target/release/hf.exe，Linux/macOS 为 target/release/hf。

首次运行设置密钥后无参数启动即进入 REPL。

    export ANTHROPIC_AUTH_TOKEN=sk-...
    hf

    export DEEPSEEK_API_KEY=sk-...
    hf --provider deepseek

进不去 REPL 或输出乱码通常来自终端环境：密钥需在当前 shell 设置，Windows 的 GBK 代码页需切到 65001。排查步骤见 docs/src/quickstart.md。

## 能做什么

- 真流式：SSE 增量经 mpsc 通道推送，思考与正文实时渲染。markdown 渲染，代码块按主题角色做轻量行级着色，完整语法高亮依赖已移除。
- 三方言：Anthropic /v1/messages、OpenAI Chat Completions、OpenAI Responses。内置 DeepSeek，自定义 provider 通过 [provider.NAME] 的 protocol 选方言。详见配置页。
- 原生工具：bash、read_file、write_file、edit_file、glob_search、grep_search、search_files、search_documents、apply_patch、todo_write、ask_user、session_search、session_read、verify_graphics、web_fetch、web_search、generate_image、memory_append、memory_replace、memory_delete。逐项行为见 tools.md。
- 工具调度：只读工具并行批跑，写类与交互式工具严格串行，避免写与并发读竞态，也避免多个 ask_user 抢终端。
- MCP：JSON-RPC 2.0 双传输，本地 stdio 与远程 Streamable-HTTP/SSE。只读工具在受限权限模式下放行。详见 MCP 页。
- 任务循环：todo_write 登记计划，未完成任务自动续推并受最大次数约束。每回合步数预算（默认 64 次），剩余 ≤8 步起模型侧收到收尾预警，用尽后自动追加一次无工具收尾请求并醒目提示，`[turn] max_iterations` 可调。
- 联网与站点策略：web_search 多引擎融合，答非所问的引擎点名让位；web_fetch 逐跳校验重定向、按 charset 解码、长页 offset 分页、验证页/空壳/登录墙在 `unreadable` 点名不缓存；知乎等读不了的站点在策略表内，搜索剔除计入 `excluded`、抓取拒绝并给换来源指引，`HEARTFLOW_WEB_BLOCKED_SITES` 可追加。详见 tools.md。
- 规划与任务环：/plan approve 后逐任务在新鲜上下文执行，确定性 verify，失败按重试、换策略、询问升级，收尾落盘复盘。详见 repl.md。
- 上下文工程：超过半窗时 summarize-then-compact，摘要按近期加权，/pin 标记的消息逐字存活，/compact 手动强制压缩。
- 会话与检索：每会话一份权威 JSON 快照，原子写入；每回合镜像进 SQLite 历史库，FTS5 trigram 中英文通吃。详见 sessions.md。
- 自迭代记忆：用户层与项目层 MEMORY.md，截断后注入系统提示词。/remember 手动追加，硬坑自动记录，非向量嵌入。详见 agent-assets.md。
- 管道：stdin 被管道时读入为上下文，--quiet 只输出答案，--json 输出结构化结果。详见 piping.md。
- 配置热重载：每回合边界按 mtime 探测 config、theme、keymap、settings、provider 五面，逐面生效。
- 权限：read-only、workspace-write、full、plan、spec、loop 六值，/mode 热切换。plan 与 spec 各有写门禁，loop 为 full 加自主续跑。
- 健壮性：双超时、子进程 kill_on_drop、UTF-8 全链路、工具输出截断、JSON-Schema 入参校验、危险请求不重试。
- 终端体验：ratatui 内联视口、参数候选补全、OSC 133 shell 集成、零素材终端伴侣。实现见 architecture.md。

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

exit code 为 0 成功、1 运行时或 provider 错误、2 用法错误。--provider 与 --model 是全局 flag，须置于子命令之前。完整语义见 cli.md。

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

/quit 是 /exit 的别名。!CMD 不经模型直接跑 shell 命令。全部命令的参数与行为见 repl.md。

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

config.toml 的全部字段、theme.toml、keymap.toml、settings.toml、provider.toml 目录结构、代理规则见 configuration.md。环境变量完整清单见 env-vars.md。密钥变量名见 env-vars.md，本文件不重复列出。

## Agent 资产

仓库指令文件以 AGENTS.md 为主注入系统提示词，含 AGENTS.local.md 并逐级向上到仓库根。仅当同目录没有 AGENTS.md 时才回退旧名 CLAUDE.md，排他回退避免双注入。hf init 与 REPL /init 生成中性骨架。

规则与技能分用户层与项目层，项目同名覆盖用户层。

    ~/.agent/rules/*.md        全量注入，按名排序，上限 32 个，单个截断 32KB
    ~/.agent/skills/*/SKILL.md 仅注入 name 与 description 元数据，上限 64 个，正文按需读取
    .agent/...                 项目层同构

详见 agent-assets.md。面向改动代码的硬约束与接口面见仓库根 AGENTS.md。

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

panic 预算棘轮用 python3 scripts/check_panic_budget.py，基线在本机不入库，debt 只许变小。改流式或工具往返必须先录 cassette 再做端到端冒烟。

release.yml 挂在 push main 上，推 main 会触发自动发版。未经用户当次明确指令禁止 push，commit 一律本地。发布流程见 AGENTS.md，验收清单见 release-qa.md。

## 未实现方向

以下方向已规划但尚未实现，仅作记录。完整判据见 docs/src/roadmap.md。

- Browser use 与 computer use：驱动浏览器与 Windows 桌面操作。
- 长期记忆：基于向量检索的跨会话记忆，当前只有 FTS5。
- DeepSeek 服务端原生联网搜索：Responses 方言已可用，服务端内置搜索未接。
- hf logs 子命令：日志目前只走 stderr，落盘需新增子系统。
- 全局开关 --no-confirm 与 --color：会改变安全与渲染语义，按需评估。

## 致谢与许可

部分工具脚本与设计取舍参考 jcode，MIT License，Copyright (c) 2025 Jeremy Huang。scripts/check_panic_budget.py 衍生自其同名脚本。MIT 许可全文见仓库根 NOTICE，衍生细节与双许可说明见 docs/src/acknowledgements.md。

本项目自身以 Apache License 2.0 开源，见 LICENSE。
