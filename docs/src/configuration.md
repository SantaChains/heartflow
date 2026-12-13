# 配置

优先级从高到低：CLI 参数（`--provider`/`--model`）> `-c`/`--config` 显式文件 > 项目 `.heartflow/config.toml` > 用户 `~/.heartflow/config.toml` > 内置 provider 表 > 环境变量。同名字段逐项覆盖，坏字段跳过并告警，单条配置不阻断启动。`-c`/`--config` 是一次性的最高文件层（不落盘、只影响 `config.toml` 面，不影响 theme/keymap/settings/provider 其余四面），适合临时切换 provider/密钥而不改动用户或项目配置。

REPL 运行期间编辑并保存 `config.toml` / `theme.toml` / `keymap.toml` / `settings.toml` / `provider.toml` 任一，下一回合边界会自动热重载（`config` 重建 provider 并保留当前会话与权限模式，`theme`/`keymap`/`settings` 就地生效，`provider` 重载模型目录供 `/model` 与补全、绝不动活动传输；逐面上报，改 theme 不触发 config 重载）。环境异常可用 `hf doctor` 诊断，`hf doctor --fix` 应用安全修复。

```toml
version = 1

[provider.deepseek]
protocol = "openai"          # anthropic | openai(兼容别名 openai-compatible/openai_compat) | openai-responses(别名 responses)
base_url = "https://api.deepseek.com/v1"
api_key_env = "DEEPSEEK_API_KEY"   # 只写环境变量名；也可用 api_key 直接内联明文（导出时永不写出）
auth_token_env = "DEEPSEEK_AUTH_TOKEN"  # 可选：Bearer token 来源变量
model = "deepseek-flash"
max_tokens = 8192              # 缺省 8192（输出天花板，按量计费不影响实际成本）
reasoning_effort = "high"      # 思考等级：openai 协议直传，anthropic 协议映射为 extended thinking 预算
context_window = 65536         # 模型上下文窗口 tokens，驱动回合内 >50% 预压缩（等价于 HEARTFLOW_AUTO_COMPACT_TOKENS，后者优先）

[provider.my-proxy]
protocol = "anthropic"
base_url = "https://my-proxy.example.com"
api_key_env = "MY_PROXY_TOKEN"

[mcp.servers.filesystem]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "/tmp"]
env = { "NODE_OPTIONS" = "--max-old-space-size=512" }  # 子进程环境变量

[mcp.servers.remote-search]            # 远程/网络型 MCP：给 url 即走 Streamable-HTTP/SSE（无需 command）
url = "https://mcp.example.com/stream" # 与 command 二选一；两者都缺则跳过并告警
headers = { "X-Tenant" = "acme" }      # 额外请求头；值支持 ${ENV_VAR} 展开
bearer_token_env = "SEARCH_MCP_TOKEN"  # 从此环境变量读 Bearer token（为空则不发）
read_only = true                       # 声明该 server 工具均只读：read-only/plan/spec 三档模式下均放行
```

`[provider]` 的字段全部可选，未识别字段仅记 debug 日志，坏字段跳过而不阻断启动；`version` 高于当前 schema（1）时按现有 schema 解析并告警。

## 内置 provider

- `deepseek`：OpenAI 协议，`api_key_env = "DEEPSEEK_API_KEY"`，默认模型 `deepseek-flash`。
- `zai`：OpenAI 协议，`api_key_env = "ZAI_API_KEY"`，智谱国际端点（`https://api.z.ai/api/paas/v4`），默认模型 `glm-5.3`。
- `zhipu`：OpenAI 协议，`api_key_env = "ZHIPU_API_KEY"`，默认模型 `glm-5.3`。
- `kimi`：OpenAI 协议，`api_key_env = "MOONSHOT_API_KEY"`，默认模型 `kimi-k3.1-pro`。
- `qwen`：OpenAI 协议，`api_key_env = "DASHSCOPE_API_KEY"`，默认模型 `qwen3.8-max`。
- `openai`：OpenAI 协议，`api_key_env = "OPENAI_API_KEY"`，默认模型 `gpt-5.5`。
- `anthropic`：Anthropic 协议，`api_key_env = "ANTHROPIC_API_KEY"`，基址可被 `ANTHROPIC_BASE_URL` 覆盖。
- 任意内置 provider 的基址可用 `{NAME}_BASE_URL` 环境变量重定向（如 `ZHIPU_BASE_URL`、`DEEPSEEK_BASE_URL`），便于镜像/自建端点免改配置切换；优先级位于显式 config `base_url` 之下、内置默认之上，仅对内置名生效，空值忽略。
- 任意 `[provider.NAME]` 表项即自定义 provider；都未命中且无内置名时回退到环境变量选路，此时默认模型为 `mimo-v2.5-pro`。

## 传输代理（`[proxy]`）

所有出站 HTTP（provider 传输、`web_fetch`/`web_search`、`generate_image`、Streamable-HTTP MCP）共用同一套代理解析。优先级从高到低：

1. `config.toml` 的 `[proxy]` 表（用户层 → 项目层 → `-c` 文件，逐字段胜出）；
2. `HEARTFLOW_PROXY` / `HEARTFLOW_PROXY_MODE` / `HEARTFLOW_NO_PROXY`；
3. `HTTPS_PROXY` → `ALL_PROXY` → `HTTP_PROXY`（大小写两种拼写均可）+ `NO_PROXY`；
4. Windows 系统代理（Clash/V2Ray「系统代理」开关写入的 WinINET 设置，含 `ProxyOverride` bypass 列表）；
5. 直连。

```toml
[proxy]
mode = "auto"                       # direct | auto | global
address = "http://127.0.0.1:7890"   # 也接受 socks5:// / socks5h://；缺 scheme 时按 http 处理
rules = [                          # Clash 风格规则，首条命中生效；仅 auto 模式使用
  "DOMAIN-SUFFIX,google.com,PROXY",
  "DOMAIN-SUFFIX,deepseek.com,DIRECT",
  "IP-CIDR,10.0.0.0/8,DIRECT",
  "MATCH,DIRECT",                  # MATCH 是兜底（无 VALUE）
]
no_proxy = ["internal.corp"]        # bypass：主机、.后缀、IP、CIDR、*
```

- `mode = "direct"` 是逃生开关：完全不走代理，**压过环境变量与系统代理**（代理变量过期时的解法）。
- `mode = "global"`：全部走代理（minus bypass）。`mode = "auto"`：按 `rules` 匹配，**未命中且存在 rules 时走直连**；只给 `address` 不给 `rules` 时 `auto` 等价于 `global`。
- 规则类型：`DOMAIN`（主机精确）、`DOMAIN-SUFFIX`（域及子域）、`DOMAIN-KEYWORD`（主机包含）、`IP-CIDR`（仅匹配字面 IP 主机，路由前不解析 DNS）、`REGEX`（匹配完整 URL）、`MATCH`（兜底）。动作 `PROXY`/`DIRECT`。
- **回环与局域网主机永不走代理**（`localhost`、`127.0.0.0/8`、RFC1918、链路本地、IPv6 ULA）——本地 relay 或模型服务在系统代理开启时也必须可用。
- 启动时对选中的代理做一次 TCP 探测（1 s 预算）：**连不上则整条决议降级为直连**并告警，不会每个请求都付一次 connect 超时。`hf doctor` 显示当前生效的代理、来源、模式与探测结果，以及被跳过的坏规则/坏字段告警。
- `[proxy]` 字段全部可选，坏字段/坏规则跳过并告警，不阻断启动；`hf config export config` 导出时代理地址的凭据部分（`user:pass@`）会被打码。

## provider/模型目录（provider.toml）

`~/.heartflow/provider.toml` 是 provider 与模型的**目录**（已知宇宙的注册表），**不是活动配置**：它从不决定某回合打哪个端点——那始终由 `config.toml`（或 `--provider`/环境变量）解析选定。目录只服务三件事：REPL `/model` 的状态行与参数补全、`/model` 切换后的模型留档，以及给 `hf --provider NAME` 一份可发现的候选。

内置目录种子随版本更新。2026-10 刷新至 GLM-5.3、Kimi-K3.1、Qwen3.8、deepseek-flash 这一代。

三层合并（后者按模型 id 覆盖前者）：

1. **种子**：编译进二进制的国内常用 OpenAI 兼容供应商（DeepSeek、Moonshot/Kimi、智谱 GLM、智谱国际 Z.ai、阿里 Qwen、MiniMax、百川、千帆、硅基流动、火山方舟 Doubao、零一 Yi、阶跃 StepFun 及 OpenAI），随版本更新，**永不落盘**。
2. **用户层**：你在 `~/.heartflow/provider.toml` 手写的覆盖/新增（参数不确定的模型可留空 `context_window`，宁缺毋臆造）。
3. **自记层**：`hf models` 自举发现的模型（`source = "discovered"`）与 `/model NAME` 切换过的模型（`source = "user"`）由 heartflow 原子回写（temp+rename）到此文件。

只有用户层与自记层会被写出；种子始终留在二进制内，故升级可刷新种子而无需迁移文件。坏字段跳过并告警，文件缺失或损坏降级回种子，绝不阻断启动。改后于下一回合边界热重载。`hf config export provider` 导出合并后的完整目录作为可编辑模板。

```toml
[providers.deepseek]
protocol = "openai"                 # 参考信息；活动协议仍由 config.toml 决定
base_url = "https://api.deepseek.com/v1"
api_key_env = "DEEPSEEK_API_KEY"    # 只写变量名，供发现与提示

[[providers.deepseek.models]]
id = "deepseek-v4-flash"
context_window = 1000000            # 可选；不确定就删掉这行，不要臆造
price_in = 0.28                     # 可选；USD 每 1M tokens（输入），成对配置才显示成本
price_out = 1.10                    # 可选；USD 每 1M tokens（输出）
price_cache_read = 0.028            # 可选；缓存读/命中价，缺省回落 price_in 计全价
price_cache_write = 0.28            # 可选；缓存写/创建价，缺省回落 price_in 计全价
note = "reasoning"                  # 可选自由标签
source = "user"                     # seed | user | discovered（seed 不会出现在此文件）
last_seen = 1730000000              # 可选；最近记录/发现的 Unix 秒
```

模型配置了成对的 `price_in`/`price_out` 时，回合末 usage 行追加成本估算：`ctx ▮▮▯▯ 38% 52K/138K · in/out/cache · $0.013 req / $0.21 session`。上下文占用取最后一次请求的实际计费输入（含缓存三项）对窗口的比例；`req` 是最近一次 API 请求的成本（工具循环一回合发多个请求，所以标签不是 turn），`session` 是累计口径；成本默认按全价口径估算（缓存折扣因厂商而异，不做臆测）：未配缓存价时三项输入全按 `price_in` 计。catalog 里可选配 `price_cache_read`（缓存读/命中价）与 `price_cache_write`（缓存写/创建价）后按三项拆分计价——未缓存输入按 `price_in`、缓存读按 `price_cache_read`、缓存写按 `price_cache_write`；只配一边时另一边回落 `price_in`。缺 `context_window` 无进度条只显绝对值，缺价格则整段省略。

回合因输出上限被截断时（`[provider] max_tokens`），usage 行的 out 段变为 `out 4013/8192`，差多少一眼可见；未命中上限的回合保持 `out N`。TUI 状态栏同规则。

输出预算的优先级（§24 P3）：provider.toml 目录里该模型的 `max_output_tokens`（模型真实上限）> `[provider] max_tokens`（账户默认）> 内置 8192。目录字段命中后 usage 行的上限同口径。tool_use 参数在预算处被截断时（JSON 半截），工具结果会附加「输出预算截断」提示，引导模型拆分调用而非盲重发。

## 终端配色（theme.toml）

配色以单一主题源为基准（内置色板取自黑泽明电影的实物取色，一角色一色相、暖冷协调，流式渲染与输入框共用同一色族），可按语义角色覆盖。文件位于 `~/.heartflow/theme.toml`（用户）与 `.heartflow/theme.toml`（项目，逐项胜出）。每个值取 `#RRGGBB`，坏值跳过并告警、绝不阻断启动；缺省沿用内置色板。改后于下一回合边界热重载生效（进程级缓存，中途换入无需重启）。`hf config export theme` 导出当前生效的完整色板作为可编辑模板。

```toml
[theme]
heading = "#e4613c"      # Markdown 标题（朱漆）
accent = "#5588ee"       # 提示符 / 活动 spinner / 补全高亮（群青）
muted = "#e8b44a"        # 次要文本（增量、空闲提示，金箔）
success = "#8fbf6a"      # 完成（苔）
error = "#e14b63"        # 失败（绯）
# 其余可选：emphasis / strong / inline_code / link / quote
user_bg = "#1c263e"  # 会话链用户消息块的底色（§46，浅色终端自动换浅雾）
```

## 键位（keymap.toml）

全屏 shell 的按键绑定以语义动作（而非物理键）为中心，可在磁盘上重映射。文件位于 `~/.heartflow/keymap.toml`（用户）与 `.heartflow/keymap.toml`（项目，逐动作胜出）。每个动作映射到一个键串（`"ctrl+c"`）或键串数组；空数组 `[]` 解绑该动作（按键回落到输入编辑器）。修饰键 `ctrl`/`alt`/`super` 参与匹配，`shift` 被忽略（大写字母是否带 shift 因终端而异，故字符大小写不敏感）；未知动作或非法键串跳过并告警，绝不阻断启动。改后于下一回合边界热重载生效。`hf config export keymap` 导出当前生效绑定作为模板。

```toml
[keymap]
submit = "enter"                # 提交输入（回合运行中则排队）
interrupt = "ctrl+c"            # 取消运行中的回合（双击）/ 空闲时退出
escape = "esc"                  # 关闭浮层 / 空闲时退出
toggle_fold = "tab"             # 折叠/展开最近一条过程项（思考或工具输出）
scroll_up = "pageup"            # 向上滚动转录
scroll_down = "pagedown"        # 向下滚动转录
guide = "ctrl+g"                # 打开引导浮层，预览零 token 的下一步任务草稿并发送（回合运行中则排队）
next_section = "ctrl+pagedown"  # 切换到下一个会话分区（标签页）；回合运行中不可切换
prev_section = "ctrl+pageup"    # 切换到上一个会话分区（标签页）
new_section = "ctrl+t"          # 新建一个独立会话分区（自带运行时、会话文件与队列）
help = "f1"                     # 打开/关闭按键参考浮层（列出每个动作的当前绑定键与说明，只读，回合运行中亦可查阅）
steer_submit = "ctrl+s"         # 把当前输入注入运行中的回合（steer，路线图 §11.2 P-D）
queue_panel = "ctrl+q"          # 打开/关闭队列面板
```

`steer_submit` 与 `queue_panel` 是 §1 队列/引导面的键位；两者都可设 `[]` 解绑。

## 状态行开关（config.toml `[status]`）

回合末 usage 行的四段显示可独立开关，热重载生效：

```toml
[status]
context_bar = true     # ctx 段：10 格 ▮▯ 进度条 + 百分比 + 绝对用量
cache_hit = true       # in/out/cache 命中明细
cost = true            # 成对 price_in/price_out 时的 req/session 成本估算
session_total = true   # session 累计用量
icons = false          # 段标签换 glyph：↓/↑ 代替 in/out，↻ 代替 cache，Σ 代替 session，进度条去 ctx 字样
```

四项的占用口径不同：进度条取最后一次请求的计费输入（事后真相），auto-compact 半窗阈值取 estimated-tokens（事前估计）；两数分叉是设计，不是 bug。

## 回合摘要（config.toml `[summary]`）

回合末的确定性摘要开关，热重载于下回合生效：

```toml
[summary]
mode = "brief"   # off | brief | detailed，默认 brief
```

- `off`：不生成、不打印、不落盘。
- `brief`（默认）：runtime 从本回合事件生成一段结构化摘要——目标、改动文件、跑过的命令与结果、未完成项、下一步——先打印给人看，再写入会话快照。≤1KB，不写 `AGENTS.md`/`MEMORY.md`。恢复会话时最近 ≤5 条注入一次「Recent work (already done, do not redo)」；同一进程内的后续回合与 `/effort` 重建不重复注入。
- `detailed`：当前等同 `brief`（模型润色尚未落地，`/summary detailed` 会明确提示）。

`/summary off|brief|detailed` 在 REPL 切换并持久化到用户层 config.toml。注意这与 `HEARTFLOW_COMPACT_SUMMARY`（压缩摘要来源，deterministic/model）是两个正交的开关。

## 步数预算（config.toml `[turn]`）

一个回合最多花多少次模型请求（一次请求记一步，工具循环一回合可发多次请求）。热重载于下回合生效；`HEARTFLOW_MAX_ITERATIONS` 环境变量优先于此值（同一优先级位与语义，见环境变量表）：

```toml
[turn]
max_iterations = 64   # 内置默认 64；0 与负数视为未设，回落内置默认
```

预算的形状：剩余 ≤8 步起，每个请求的系统提示追加一块收尾预警（末步明确要求不再调工具）；预算用尽后回合按软着陆结束——已完成的工作全部保留——并自动追加一次**不带工具**的收尾请求，让模型产出「已完成/未完成/下一步」的交付说明（只有 Ctrl+C 会打断它；收尾请求失败不影响软着陆）。触发点在 REPL 是 error 色的 `■` 停止行、TUI 是全强度转录行加状态栏标记、`hf prompt --jsonl` 是 `done` 事件的 `stop: "step_budget"`；回合摘要的「下一步」也带 `[stopped by the step budget …]` 标记，恢复会话时能看出任务是被截停的。回合 token 预算（mission 预算）截停同形（`stop: "token_budget"`），但**不**追加收尾请求——那是花费上限。

## 工程日志（config.toml `[journal]`）

按 UTC 日写入 `.heartflow/journal/YYYY-MM-DD.md`（`# 日期` 标题 + `- HH:MM:SS` bullet）：回合摘要（目标/改动文件/下一步，预算截停自带标记）、会话 start/exit 事件。写给人看、可 git、可被 `hf search` 检索，也是记忆晋升（后续）的信号源；默认**不注入**回合上下文。整个特性 opt-in，默认关——关时零写入零注入：

```toml
[journal]
enabled = true              # 默认 false
dir = ".heartflow/journal"  # 可调，工作区相对路径
max_bytes_per_day = 65536   # 单 UTC 日字节上限，超限跳过当日后续条目
inject_today_head = false   # true 时把当日尾部（≤8 条/1.5KB）注入回合上下文
```

写入是 best-effort：journal 失败绝不影响回合；时间戳去重防止同一回合重复成条。日期为 UTC（与 `hf system-prompt --date` 同约定）；只覆盖 REPL/TUI 宿主，ACP/prompt 宿主待后续批次。

## 工作路径隔离（config.toml `[workspace]`）

站在仓库深层目录启动时，提示词默认带两样「与本任务无关」的东西：祖先链上的 AGENTS.md（直到 git 根）和整个仓库的脏文件快照。`[workspace]` 表把这两条收集路径参数化——**两字段全部可选，缺省即今天的行为（零变化）**，只有工作区显式配置才收紧：

```toml
[workspace]
git_status_scope = "repo"       # 默认 repo（全仓快照）；cwd_subtree 只看本目录子树（-- . pathspec）
instruction_scope = "git_root"  # 默认 git_root（祖先链到 git 根）；cwd 只读本目录约束
```

`cwd_subtree` 治 monorepo 专注：站在 `pkg/` 里只见本子树脏文件，仓库根无关角落的脏文件名不再进上下文。`cwd` 是最强专注档：只注入启动目录的 AGENTS.md，上层链（含 git 根）全部不进。漂移检测（回合边界的 AGENTS/rules/skills/memory/git 变化提醒）刻意**保持全仓口径**——漂移检测要看见全仓变化，不随本表收紧。字段非法值跳过并告警（warn），两层（用户/项目）逐字段覆盖，导出面（`hf config export config`）回写本表。

## 记忆晋升管线（config.toml `[memory.promotion]`）

会话里反复出现的信号——同一请求跨回合重现、某文件被一再重读、plan 任务三试失败被跳过——是「值得记进长期记忆」的典型形状。`[memory.promotion]` 把它们聚合为**提议**：回合边界作为可选提醒注入一次，提醒里给出候选与建议落层，仅此而已——**管线自身永不写 MEMORY.md**，`notice` 档请你用 `/remember` 落住它，`agent` 档让模型走 `memory_append`（写入照旧过 §33 的审批与审计）。同一候选本会话只提一次：

```toml
[memory.promotion]
enabled = false            # 默认 false：整条管线关时零提议，plan 收尾保留原静默写
mode = "notice"            # notice（默认，提醒人）/ agent（提醒模型走 memory_append）
min_repeats = 3            # 重复阈值：请求重现 ≥3 次或文件重读 ≥3 次才算候选（0 视为未设）
window_turns = 20          # 重复扫描只看最近 N 条回合摘要
per_turn_proposals = 1     # 每回合最多提几个候选（可选提醒组整体仍封顶 2 条）
```

三个信号源全部来自既有账本：回合摘要重复（FTS5 trigram 相似聚合，停用词已滤）、读账本热文件（同窗重读计数）、plan/spec 收尾的 SKIPPED 坑（晋升开启时收编原来的静默写入，改为过提议面）。落层建议是单一纯函数：提到仓库路径、源码树或构建命令的判 project，其余判 user——错了改一个函数，且写入永远经人批准。字段非法值跳过并告警，两层逐字段覆盖，热重载下回合生效。

## 生命周期钩子（config.toml `[[hooks]]`）

在几个生命周期事件上运行你自己的命令：事件以 JSON 从 stdin 喂给钩子进程，钩子可以记录审计日志、推送通知，或在工具执行前把关。每条规则一个 `[[hooks]]` 表，可写多条：

```toml
[[hooks]]
event = "tool_pre"          # 事件名（九枚，见下）
command = "python audit.py" # 平台 shell 执行，stdin 收 JSON
match = "bash"              # 可选：仅 bash 工具触发（tool 事件）
timeout_ms = 5000           # 可选：墙钟上限，超时杀进程

[[hooks]]
event = "budget_stop"
command = "pwsh -File notify.ps1"
```

事件九枚：`turn_start` / `turn_end` / `tool_pre` / `tool_post` / `permission_denied` / `budget_stop` / `compact` / `session_start` / `session_end`。本批埋点七个——`permission_denied` 与 `compact` 的发生点在 runtime 循环内部，暂无埋点（规则写了不会触发，留待后续小批）。工具与会话事件覆盖全部宿主（REPL/TUI/ACP/prompt 同走执行器门禁），会话起止只在 REPL 进程里。

**信任与安全语义**：信任等级按来源固定——配置文件里安装的规则是「操作者安装」，拿到的只有两个能力：观察（所有事件）与拦截（仅 `tool_pre`，钩子以 exit code 2 退出即拒绝该次工具调用，其 stderr 前 500 字符作为错误回给模型）。规则无法声明更高信任；会话内临时钩子与改写工具入参的「变更」能力本批不做。**fail-open 纪律**：钩子 spawn 失败、超时、非 2 的非零退出都只记一条警告，绝不阻断工作——钩子是顾问不是权威，权限策略的判定输入永不包含钩子（不变量测试钉住）。事件 payload 超 56KB 时丢弃 `tool_input` 字段防管道阻塞；命令走与 bash 工具相同的 `HEARTFLOW_SHELL` 解析。

两层（用户/项目）的规则**拼接**安装（不去重）；未知名/空命令的规则整条跳过并告警；`[hooks]` 空表（默认）时零 spawn 零开销。热重载随 config 面：重建 runtime（回合边界）后生效。

## ACP 客户端的会话选择器（model / effort / web）

通过 ACP 客户端（Zed / JetBrains 等）驱动时，`session/new` 与 `session/load` 响应声明三组 configOptions 选择器：模型（catalog 当前 provider 列表）、reasoning effort 五档、web 三态——客户端原生 UI 直接切换，等价于终端的 `/model` `/effort` `/web`。切换是**会话级**的：改在会话的 selection 上并重建会话 runtime，**永不写 provider.toml / config.toml**（持久化仍走终端命令）；`session/set_mode` 保留并存（权限模式）。


## Shell 行为（settings.toml）

若干此前为编译期常量的 shell 行为旋钮，可免重编调校。回合 dock（§35/§39）的三旋钮也在本表：`dock_enabled = true`（回合中底部常驻输入区/状态行；`false` 回到纯滚动渲染）、`dock_hints = true`（提示行）、`dock_status = true`（横线+状态行：spinner 相位/thinking 量/queue/steered/todo/运行中 job 及时长/mode/web/effort/model/ctx）。文件位于 `~/.heartflow/settings.toml`（用户）与 `.heartflow/settings.toml`（项目，逐项胜出）。每个字段可选，缺省复现内置行为；类型错或越界的值跳过并告警，绝不阻断启动。改后于下一回合边界热重载生效（`frame_budget_ms` 例外，仅启动时读取）。`hf config export settings` 导出当前生效值作为模板。

```toml
[settings]
scroll_step = 3          # 每次 PageUp/PageDown 滚动的行数
tool_inline_lines = 3    # 工具输出行数 ≤ 此值时默认展开，否则折叠为单行标记（0 = 全部折叠）
fold_thinking = true     # 流式思考是否默认折叠（过程而非产出，故默认折叠）
frame_budget_ms = 80     # 重绘节流窗口（毫秒）；启动时读取，会话中改动下次运行生效
```

## 上下文压缩

压缩时生成的摘要按近期加权保留细节。每块预算 80 到 240 字。越靠近存活窗口的轮次，保留的细节越多。
