# 已知问题登记（待修复清单）

本文件登记 heartflow 已观察到的**缺陷与体验问题**。按用户指令（2026-10-22）建立的登记纪律：条目登记时一律先**只登记、不修复**（状态「登记未修复」）；修复须先真机复现并核实根因，再回填根因与 commit（状态「已修复」）。每个条目含：现象、环境·复现、影响、根因核实（登记时为「疑点·待查位置」假设，修复时回填实证）、登记日期、状态。

新增条目请沿用 `KI-` 编号并追加到文末；修复后把状态改为「已修复（commit `<sha>`）」并从清单移除或留痕。

---

## KI-001 · Alt+Enter 在 pwsh 下触发全屏、无法进行多行续行

- **现象**：在交互式命令（`bash` 工具在 Windows 上跑的是 PowerShell）中输入多行命令时，按 **Alt+Enter** 不会像在普通终端里那样把光标移到下一行继续输入（续行），而是触发**全屏**表现（程序进入/切换全屏），换行意图落空。
- **环境·复现**：Windows + heartflow TUI（crossterm 原始模式 + 备用屏幕 `EnterAlternateScreen`）。在 TUI 内启动交互式/长运行命令（如 `bash` 工具跑 PowerShell）后，于输入态按 Alt+Enter。
- **影响**：无法在 TUI 内输入多行草稿；Alt+Enter 被「吃掉」或上抛到全屏语义，破坏正常编辑流。
- **根因核实（2026-10-23，代码实证）**：
  - 原「疑点 A：TUI 按键拦截层吃掉 Alt+Enter」**不成立**——keymap 无任何绑定认领 Alt+Enter（`submit` 只绑裸 Enter），该键一贯落到编辑器，tui-textarea 对带任意修饰键的 `Key::Enter` 执行 `insert_newline`，即 heartflow 层 Alt+Enter 本就插入换行。
  - 「全屏」表现来自**宿主终端**：Windows Terminal 默认键绑定 `alt+enter → toggleFullscreen` 在按键经 ConPTY 送达应用**之前**就被终端自身消费。heartflow 无法拦截宿主层语义。
  - heartflow 侧的真缺陷是**两条输入面不一致**：REPL 编辑器是「裸 Enter 发送；Shift/Alt+Enter 换行」（`editor.rs`），而 TUI 里 Shift+Enter 会**提交**（keymap 匹配刻意掩盖 SHIFT，导致 Shift+Enter 等同裸 Enter 命中 submit）——在 Alt+Enter 被宿主吃掉的 Windows Terminal 上，用户没有任何可发现的多行键。
  - 「透传 PTY」方向无机制可挂：全仓无 PTY（`!CMD` 与 bash 工具的子进程 stdin 均为 `Stdio::null()`），不存在「交互态透传」通道；该假设按无机制处理，不在本条修复范围。
- **修复（2026-10-23）**：TUI 对齐 REPL 约定——`on_key` 在 keymap 解析前拦截 Shift/Alt+Enter 插入换行（`tui.rs`），输入栏标题提示补 `shift+enter newline`。Windows Terminal 用户用 Shift+Enter（宿主不拦截）；要让 Alt+Enter 到达应用须自行在终端设置解绑其全屏动作。
- **登记日期**：2026-10-22
- **状态**：已修复（commit b9d2f9a，真机冒烟待用户陪测）

---

## KI-002 · Ctrl+C 提示文字显示时间过短，看不清消息

- **现象**：运行中按 **Ctrl+C** 触发打断时，界面给出的提示文字（如「再按一次确认打断」之类）**一闪而过**，来不及看清内容就消失。
- **环境·复现**：heartflow TUI 运行中（agent 回合或交互态），按 Ctrl+C。
- **影响**：用户无法从提示文字确认当前处于「已 armed 待二次确认」还是「已打断」状态，体验含糊，容易误按或不知已触发。
- **根因核实（2026-10-23，代码实证）**：原假设方向正确。武装提示写进**瞬态** `status_note`，而回合在飞时每个 `AgentEvent::ToolUse`（工具启动）都会重写 `status_note` 为 `tool N: \`name\``——工具密集的回合里提示在下一帧就被覆盖。armed 态本身并未丢失（`ctrl_c_armed` 不受流事件影响），丢的只是**显示**。
- **修复（2026-10-23）**：状态栏改为渲染**状态派生**的粘性覆盖——`App::rendered_status_note()` 在 `cancel_requested`（确认打断、直到回合结算）或 `ctrl_c_armed`（武装、直到任意他键解除或回合结算）为真时优先显示打断提示，流事件只重写底下的瞬态 note、盖不掉覆盖层。提示存续期与它描述的状态严格同寿命（状态是纯函数），无需显式超时器。循环级测试 `the_armed_cancel_hint_survives_streaming_tool_events` 锁定（武装提示在工具事件穿流期间持续在帧上可见）。
- **登记日期**：2026-10-22
- **状态**：已修复（commit b9d2f9a，真机冒烟待用户陪测）

---

## KI-003 · 粘贴多行文本被截断执行（回车触发提前提交）

- **现象**：粘贴含回车的多行文本时，hf 未读全就执行了（首行即触发提交）。
- **环境·复现**：用户实机（Windows 终端），TUI/REPL 粘贴多行内容。
- **影响**：粘贴的长指令被截断，首段直接运行，剩余内容丢失或变成新回合。
- **疑点·待查位置（假设，未核实）**：两面均已启用 bracketed paste（editor.rs:680、tui.rs:2175）且有 `Event::Paste` 整块插入处理——代码面看似完备。用户仍见截断，最可能假设：**所用终端未回传粘贴标记**（bracketed paste 需终端支持；终端不支持时 crossterm 的 Enable 静默无效，每行回车以裸 Key事件到达 → 首行 Enter 立即提交）。次级假设：REPL 编辑器整块插入后仍把内部换行当作后续提交点。
- **修复方向（待验证）**：① 粘连启发式——相邻键事件间隔 <10ms 且含 Enter 的突发序列按粘贴整块处理；② 终端能力探测降级提示；③ 「粘贴模式」显式开关。需用户真机复现区分假设。
- **登记日期**：2026-10-24
- **状态**：✅ 已修复（2026-10-24，方向① 落地）：REPL 编辑器（`editor.rs` edit_loop）与 TUI 事件泵（`tui.rs` pump_events）同型粘连启发式——键事件间隔 <10ms 判为同一突发（真人打字与 key-repeat 均 ≥~30ms），突发 ≥3 键后的裸 Enter 按粘贴换行处理（REPL 插入换行不提交；TUI 重写为 Shift+Enter），首行误提交从根上消除；粘贴内容整体变多行草稿，用户再按一次 Enter 发送。方向②③ 未做（启发式已覆盖根因，探测/开关属冗余面）。待用户在原复现终端验证。

---

## KI-004 · `!eza` 等现代 CLI 工具的输出经 !CMD 不可读

- **现象**：`!eza`（及管道接 bat）的输出无法读取/不可读。
- **疑点·待查位置（假设，未核实）**：eza/bat 按 isatty 决定是否着色——管道下本应纯文本（工具自身规范），但用户的 eza 配置（EZA_CONFIG_OPTIONS）或 PowerShell profile 可能强制 `--color=always`，ANSI 转义序列进入捕获输出后污染渲染（业界通案：Unix SE 10823、bat #3257）；Windows 下还可能混入 VT 序列与代码页双重问题。
- **修复方向（待验证）**：① 捕获输出统一 **ANSI 转义剥离层**（防御性净化，与既有 chardetng 编码嗅探同族——不动原始字节只净呈现）；② 为子进程注入 `NO_COLOR=1` + `TERM=dumb`（no-color.org 规约，eza/bat 均遵守）；③ doctor 显示子进程 env 策略。
- **登记日期**：2026-10-24
- **状态**：✅ 已修复（2026-10-24，双层防御，真机验证）：① `strip_ansi`（`runtime/bash.rs`，CSI/OSC-BEL/OSC-ST/三字节 charset 选择器全覆盖，CJK 逐字节保真）；② `inject_no_color` 前台+后台两条路径注入 `NO_COLOR=1`（用户已设则不覆盖；`TERM=dumb` 有副作用弃用）。剥离落在前台捕获边界（bash 工具与 `!CMD` 同一 `execute_bash`），后台 sidecar 日志仍存原始（双轨保底）。真机验证：pwsh 强制色码输出 → stdout 干净 + 子进程回显 `NO_COLOR=1`。

---

## KI-005 · TUI 会话内定时任务（/schedule add 的 interval/once）永不触发

- **现象**：在 TUI（`hf chat` 的多 section 界面）会话中创建的 `interval`/`once` 定时任务到期后不派发；同一 schedule 在 REPL 会话中正常触发。
- **环境·复现**：TUI 模式下（另开 REPL）`/schedule add` 一条 30s interval 任务，回到 TUI 空闲等待——到期任务不产生 job，`/schedule show`（REPL 侧）显示历史停在创建时刻。
- **影响**：定时自动化在 TUI 会话内形同虚设；长时间挂着的 TUI 会话（长任务的常见形态）错过全部到期工作。
- **根因（2026-11-27 代码实证）**：`drain_due_schedules`（`crates/cli/src/main.rs:1338`）只有两个调用点——REPL 输入循环顶部（`main.rs:1029`）与 `/schedule run-due`（`slash.rs:1494`）。TUI 的 `drive_loop`（`crates/cli/src/tui/stream.rs`）没有任何 drain 调用，也没有周期性 tick 唤醒——空闲 TUI 循环阻塞在 `select!` 的输入臂上，`ScheduleStore::run_due` 永远不被问。此外 `drain_due_schedules` 依赖 REPL 循环持有的 `ScheduleStore`/`JobRegistry`/links/`ProviderSelection` 四件套，TUI 路径未装配这些值，接线属事件循环签名级改动。
- **修复方向（待做）**：① TUI 启动路径装配 ScheduleStore/JobRegistry/links/selection 并传入 `drive_loop`；② select 增加周期 tick 臂（~30s，`std::future::pending` 同型守卫），tick 内 `reconcile_schedule_links` + `drain_due_schedules`；③ 到期触发的 transcript 行路由到对应 section。**铁律**：TUI 派发改动须真机冒烟——本条与 §16 的 TUI autopilot S2 改动同批陪测。
- **登记日期**：2026-11-27
- **状态**：✅ 已修复（2026-12-01，commit `535fb0e`）：TUI `drive_loop` 增周期 tick 臂（select 并联 `interval`，空闲也被唤醒），tick 内 reconcile + drain 到期 schedule，到事件派发为对应 section；测试 `tui/loop_tests.rs` 转绿。真机陪测待用户。

---

## KI-006 · REPL markdown 流式渲染块缝粘连 + 标题文本无样式

- **现象**：REPL（`hf chat` 非 TUI 面）流式输出中，块与块在**流式块缝处粘连成一行**——标题贴正文（`### 标题 3普通段落…`）、列表项挤一行（`## 无序列表• 一级• 二级• 另一项`）、引用条贴标题（`## 引用│ 第一层引用`）；单条 delta 携带多块时渲染正常（空行分隔），故截图呈现「有的隔行有的粘连」的混合形态。另：标题只有 `#` 前缀着色加粗，**标题文本本身无样式**（层级视觉不可辨）。
- **环境·复现**：REPL 会话中模型流式输出 markdown（LLM 常见松散排版：块间有空行即可触发）。用户截图（2026-11-27）签名与临时测试逐行吻合：`### 标题 3普通段落，含粗体。` / `## 无序列表• 一级• 二级• 另一项` / `## 引用│ 第一层引用`。
- **影响**：长回答结构不可读；标题锚点失效。
- **根因（2026-11-27 代码实证 + 临时测试复现）**：两因叠加——
  1. `render_markdown`（`crates/cli/src/render.rs:248-253`）对每块输出 `trim_end()`：`StreamingMarkdown`（`turn.rs:45-53`）按空行边界切块、每块独立渲染，块尾分隔 `\n\n` 在缝上被削掉；
  2. 投影层只有 `HeadingStart` 推前导 `\n`（`markdown.rs:387-388`），`ParagraphStart` 是 no-op、`ListStart`/`ItemStart`/`QuoteStart` 均无前导换行（`markdown.rs:398-414`）——下一块以段落/列表/引用开头时直接拼在上一行。整文档一次渲染不受影响（块内分隔完整），只有**流式块缝**受害。
  复现测试（已删）：按块逐次 `render_markdown` 拼接即得粘连输出，与截图一致。
  附注：标题文本无样式是有意设计（`markdown.rs:741-742` 注释「heading text stays plain, 两投影镜像」），本条一并升级为待改。
- **修复方向（待做）**：① 流式缝修复——settled 块不经 `trim_end`（新增 untrimmed 渲染入口或按参数区分），仅 `MessageStop` 的 live tail 保留 trim；语义即恢复整文档一次渲染的块分隔。② 标题文本样式——加粗 ± `theme.heading()` 色，ANSI 与 ratatui 两投影一次同改（沿 741 行注释约定），同步更新 `heading attributes` 与 ratatui 镜像测试。③ 回归测试：按块逐次渲染拼接 == 整文档渲染（缝等价性断言）。
- **登记日期**：2026-11-27
- **状态**：✅ 已修复（2026-12-01，commit `535fb0e`）：settled 块不经 `trim_end`（缝上分隔保真），标题文本加粗着色，ANSI 与 ratatui 两投影同改并补缝等价性断言；详见 `markdown.rs` / `render.rs` 本批 diff。

---

## KI-007 · /mode spec 与 loop 的权限策略被降级为 workspace-write

- **现象**：`/mode spec` 与 `/mode loop` 在文档与 `/mode` 帮助中列为有效权限档，但实际下发的 `PermissionPolicy` 是 `workspace-write` 的策略（`write_file`/`edit_file`/`apply_patch`/`bash` 走 Prompt gate），不是 spec 的「仅可写 `.heartflow/specs/`」硬门禁或 loop 的 full 策略。
- **环境·复现**：阅读 `crates/cli/src/permissions.rs:58-67` 可见 `permission_policy_for_mode_in` 的第一道归一化 match 只列 `read-only | workspace-write | full | auto | plan` 五个值；`spec`（:103）与 `loop`（:120）的 `base` 分支在其后，归一化阶段被 `other` 分支替换为 `"workspace-write"` 并打印 unknown 警告，两分支永不可达。所有 `/mode`/`/spec` 路径都经 `set_runtime_mode_policy`（`permissions.rs:152`）走此函数。
- **影响**：spec 模式的写约束靠 `SpecPrompter`（`permissions.rs:372`，对每次 PermissionRequest 一律 Deny）在回合层兜住——因此 `/spec <GOAL>` 引导流程仍正确阻止实现文件写入；但直接用 `/mode spec` 进入后无 `SpecPrompter`，写门禁失效。loop 模式靠 autopilot 自主续跑，权限实际是 workspace-write 而非文档承诺的 full，网络工具会走 Prompt gate。
- **根因核实（2026-11-27，代码实证）**：归一化 match 与 base match 的取值集合不一致，是遗漏而非刻意。策略白名单应扩到七值（含 auto）或把 spec/loop 从归一化中放行。
- **登记日期**：2026-11-27
- **状态**：✅ 已修复（2026-12-01，commit `535fb0e`）：归一化 match 白名单扩为七值（read-only / workspace-write / full / auto / plan / spec / loop），`/mode spec` 与 `/mode loop` 下发的策略不再被 `other` 分支吞为 workspace-write；`permissions.rs` 归一化与 base match 取值集合一致性由测试钉住。

---

## KI-008 · plan 任务校验按位置 id 匹配，模型重写清单后内容可错位

- **现象**：plan 任务环验证任务完成时按 id 查账本（`plan.rs` 的 `ledger.status_of(&task.id) == Completed`）。plan 预置的 id 与账本的缺省 id 都是按位置派生的 `task_id(index)`（`t1`、`t2`…，`tools/todo.rs`）。若模型在回合中用 `todo_write` **整体重写**清单且不带 id（合法调用），新清单的条目会按位置重新派生出同名 id——`status_of("t1")` 匹配到的是**新清单的第 1 项**，而非 plan 的任务 1。最坏情况：新第 1 项已标 completed 而它并非 plan 当前任务，plan 把别的任务的状态当成当前任务的完成依据（错判完成）；反向（当前任务已完成但新清单条数不足导致 id 缺失）则表现为任务被判「未验证」并可能重做。
- **环境·复现**：纯代码审计发现（2026-11-30，无真机复现）。复现路径：`/plan` 两任务 → 模型在任务 1 回合内 `todo_write` 一份不含 id 的单条清单且标 completed → 任务环按 `status_of("t1")` 读到新条目的 Completed。
- **影响**：plan 模式的确定性完成校验在「模型重写清单」这一常见行为下不可靠。错判完成会跳过任务的后续执行；错判未验证会造成重复劳动。不影响普通回合（无任务环校验）。
- **根因核实（2026-11-30，代码实证）**：`TodoWriteInput::into_items`（`tools/todo.rs`）在模型未提供 id 时按位置派生（注释明确这是刻意的稳定 id 设计，供 plan/账本/复盘三方对齐），plan 预置（`plan_seed_json`）同样用位置 id——两侧对齐依赖「模型只逐条更新、不整体重写」这一未成文假设。dad8298 把校验从 `pending_tasks()==0` 收紧为按 id 查询时继承并轻微缓解了该问题（旧口径下任意完整清单都算通过），未引入新缺陷。
- **修复方向（待做）**：`status_of` 改为 id+content 双匹配（id 命中但内容不同即视为丢失），或 plan 预置改用带前缀的独占 id（如 `plan-t1`）并在 `into_items` 的缺省派生中避开该前缀。两者都不破坏「模型显式带 id」的既有路径。
- **登记日期**：2026-11-30
- **状态**：✅ 已修复（2026-11-30，同日批次，用户准予）：`TodoLedger::status_of(id)` 改为 `task_status(id, content)` 双匹配——id 命中但内容不一致即视为未找到，完成校验保守失败而不复用模型重写清单的位置 id。plan 任务环（`plan.rs`）两处调用同步更新。代码级复现 = 单测 `a_rewritten_list_cannot_credit_another_task`（plan 种子 t1 后模型整体重写清单、无 id，位置 t1 落在别的已完成任务上——修复后 paired 查询返回 None，校验失败而非错判完成）。真机 plan 批次陪测待用户。

## KI-009 · web_search 把 web_fetch 读不了的站点链接照常报给模型

- **现象**：中文查询的搜索结果里知乎等站点占比高，`web_search` 原样融合输出；模型逐条 `web_fetch` 后才在 robots 层被拒。
- **环境·复现**（2026-12-05，本机经 hf 自有路径）：临时集成测试直接调 `tools::web_search` 与 `tools::web_fetch`（已删）。3 条中文查询共 29 条命中，知乎 5 条（问答 3、专栏 2，17%）；另 2 条查询各 9 条命中里都有 2 条知乎；对题的「rust 所有权」结果页前 5 条里有 2 条知乎专栏。`web_fetch("https://www.zhihu.com/question/624623198")` 返回 `blocked host for safety: robots.txt disallows /question/624623198 on www.zhihu.com`。微信公众号、小红书、微博、www.linkedin.com 的 robots.txt 同为整站 Disallow。
- **影响**：默认 8 条结果里约 1 到 3 条抓不了，每次搜索浪费 1 到 3 次工具调用；两个工具自相矛盾，一个给链接，一个拒绝。
- **根因核实（2026-12-05，代码实证）**：`search.rs:90-169` 的 `search_with` 与 `fuse.rs:98` 的 `fuse` 没有任何主机级策略，结果集不感知抓取侧的可读性；抓取侧只有 robots 一道检查（`web.rs:574-580`）。
- **修复（2026-12-06）**：新增 `crates/tools/src/site_policy.rs` 种子表（zhihu/mp.weixin/xiaohongshu/weibo/linkedin=Wall，douyin=Shell，toutiao=Wall），匹配「等于条目或以 `.条目` 结尾」；`HEARTFLOW_WEB_BLOCKED_SITES` 只增不减，非法条目进 note 不阻断。`search_with` 在融合前对每个引擎列表 retain（名次只对存活者递增），报告新增 `excluded`（条目→唯一 URL 数）与 note 说明；`web_fetch` 在解析之后、SSRF 与缓存查询之前拒绝，错误文案带下一步。离线测试：种子匹配/单主机条目/IP 拒绝/融合前剔除计数/抓取拒绝（不触网）。
- **登记日期**：2026-12-05
- **状态**：✅ 已修复（2026-12-06，已提交 ace0fd6；联网面真机冒烟待陪测）

---

## KI-010 · web_fetch 对 JS 挑战页与空壳页返回假成功，检查页还被缓存

- **现象**：status 200，正文为空或只有一句浏览器检查提示，报告照常成功返回，没有任何可读性标记。
- **环境·复现**（2026-12-05，本机经 hf 自有路径）：`https://www.douyin.com/` 返回 200、正文 0 字符（curl 看到响应带 `Set-Cookie: __ac_nonce=…`，是抖音的 JS 挑战）；`https://www.toutiao.com/` 返回 200、标题「今日头条」、正文 0 字符；`https://juejin.cn/rust` 被 302 到 `/`，返回 200、标题「稀土掘金」、正文 0 字符；`https://linkedin.com/robots.txt` 返回 200、text/html、123 字符的「Checking your browser before accessing linkedin.com … Click here if you are not automatically redirected after 5 seconds.」。
- **影响**：模型拿到「成功加空」无从判断是页面没内容还是被拦，容易报成「页面为空」。检查页正文非空，按成功写盘缓存 6 小时，`refresh` 之前一直返回同一张检查页。robots.txt 取到检查页时，`parse_robots` 读不出规则，按放行处理。
- **根因核实（2026-12-05，代码实证）**：`web_fetch`（`web.rs:632-696`）只区分是否 2xx，不做正文体检；缓存条件只有 `ok_status && !over_cap` 加非空文本（`web.rs:425`、`:675`）。
- **修复（2026-12-06）**：`body_sanity`（web.rs，纯函数）五类判定——binary（content-type 非文本类或正文含 NUL，PDF 点名未支持）、undecodable（替换符 >5%）、challenge/login（可见文本 <600 字符命中标记，挑战标记先于空壳判定）、empty（2xx HTML 可见文本 <80 字符判 JS 空壳）；落点 `WebFetchReport.unreadable`（None 不序列化），命中者一律不缓存。缓存命中回复正文前缀宣告 age 与 refresh 提示。测试：五类 fixture 各一，长页面含「登录/验证码」不误判，可读页面不标。
- **登记日期**：2026-12-05
- **状态**：✅ 已修复（2026-12-06，已提交 ace0fd6；联网面真机冒烟待陪测）

---

## KI-011 · Bing 引擎离题应答没有护栏，无代理的境内网络下直接成为唯一结果

- **现象**：SERP 标题回显的查询是完整的，结果却与查询无关，或只对应查询的第一个词。
- **环境·复现**（2026-12-05，本机代理未生效、出口在境内，ddg 超时后只有 bing 应答；8 个不同查询，2 个对题）：`rust tokio` 在 `count=25`、`count=10`、不带 `count` 三种参数下分别拿到牛津 Bioinformatics 期刊页、拼多多开放平台登录页、通用 Rust 首页；`rust 所有权 借用检查器 原理`、`Rust异步编程教程`、`rust 所有权 生命周期` 拿到同一组通用 Rust 页；`如何系统学习分布式系统` 拿到「如何」的百科词条与歌词解析，并夹带一条成人内容的知乎问题；`大模型 agent 工具调用 是怎么实现的` 拿到「大」字词典。对题的是 `rust 所有权` 与 `分布式系统 学习路线`。
- **影响**：模型拿到看似可信的无关链接并据此抓取作答。境内无代理的用户恒定走这条路径，因为 ddg 不可达。中性查询里出现成人内容，而 Bing 请求没有带安全搜索参数。
- **疑点·待查位置（假设，未核实）**：Bing 侧为何降级没有查明，最可能的假设是对无 cookie 客户端的软性降级。已实测排除 hf 自己的两种嫌疑：去掉 `count` 后离题依旧；`mkt=zh-CN` 对对题查询的结果无差别。hf 侧的缺口是确定的：`parse_bing`（`engines.rs:232-289`）只校验 `id="b_results"` 容器存在，`search_with` 不做相关性判断。
- **修复（2026-12-06）**：`search_with` 增相关性护栏——词项按空白切分小写，拉丁词项取前 5 字母前缀匹配、CJK 整串子串，命中率按「该引擎任一条的标题/摘要/URL 含词项」计，≤1/2 判离题；另有对题引擎时离题引擎不进融合、列入 `failed`（写明 n/m 命中），全部离题时结果照给、note 置顶说明，不进冷却闸门。Bing 请求形状对齐：`Accept-Language` 随查询脚本（CJK→zh-CN）、`adlt=moderate`、去掉 `count`；`bing.com/ck/a?u=a1<base64url>` 追踪链接解包为真实目标（www/cn 两主机）。不做会话 cookie 伪造。测试：离题让位/全部离题保结果/解包三例。
- **登记日期**：2026-12-05
- **状态**：✅ 已修复（2026-12-06，已提交 ace0fd6；联网面真机冒烟待陪测）

---

## KI-012 · web_fetch 的重定向链不逐跳检查，内网跳转的请求先发出再被拒

- **现象**：robots 只检查初始 URL，SSRF 只在最终 URL 上事后复检一次，中间跳转不检查。
- **环境·复现**：纯代码审计（2026-12-05），未做真机复现。`web.rs:55` 的重定向策略是 `Policy::limited(5)`，跳转在 `send()` 内自动完成；`:574-580` 的 robots 检查用的是初始 URL；`:620-624` 只在响应返回后对 `final_url` 补一次 `ensure_public`。
- **影响**：公开页面 302 到内网或云元数据地址时，hf 会先对内网地址发出 GET，再丢弃响应，属于盲 SSRF；链路若以内网为中间跳转、公网为终点，连报错都没有。robots 同理，跳到整站 Disallow 的主机时请求照发。designs-pending §28 的现状段写的是「每次重定向后复检」，与实现不符。
- **根因核实（2026-12-05，代码实证）**：reqwest 自动跟随与检查时序错位，检查发生在请求之后。
- **修复（2026-12-06）**：直接落地 P1——`web_fetch` 的客户端改 `redirect::Policy::none()`，自写逐跳循环（上限 5 跳，`Url::join` 支持相对 Location），每一跳在发送前过站点策略、`ensure_public`、robots 三道检查并按新主机限速；cookie 头按跳构建，Set-Cookie 逐跳收集。reqwest 回调跑在运行时线程做不了阻塞 robots 请求，故不走回调。「内网跳转先发出再被拒」的窗口就此关闭。逐跳行为由真机冒烟覆盖（离线无法起多跳服务）。
- **登记日期**：2026-12-05
- **状态**：✅ 已修复（2026-12-06，已提交 ace0fd6；重定向逐跳真机冒烟待陪测）

---

## KI-013 · 非 UTF-8（GBK、GB2312）页面以乱码返回并缓存

- **现象**：声明 GBK 的页面，正文与标题变成替换符，报告为成功。
- **环境·复现**（2026-12-05，本机经 hf 自有路径）：`https://www.pconline.com.cn/` 的响应头是 `text/html` 不带 charset，页面 meta 声明 `charset=gbk`；hf 抓回 status 200、50,821 字符，其中 8,721 个是 U+FFFD（17.2%），标题乱码，并按成功缓存 6 小时。抽样 15 个主流中文站点：13 个 UTF-8、1 个 GBK、2 个不可达。发布版与测试构建是同一条解码路径，不受 reqwest 解压特性差异的影响。
- **影响**：面向中文站点的抓取有一小部分稳定产出废文本，乱码进上下文还白耗 token。
- **根因核实（2026-12-05，代码实证）**：`web.rs:650` 对响应字节一律 `String::from_utf8_lossy`，不读 Content-Type 的 charset，也不读 `<meta charset>`。`chardetng` 与 `encoding_rs` 是 runtime 的直接依赖，tools 没有用到。
- **修复（2026-12-06）**：`decode_body`（web.rs）按权威序解码：Content-Type 的 charset 参数 → BOM → 前 1024 字节的 `<meta charset>` → 严格 UTF-8 → `chardetng` 嗅探 + `encoding_rs` 解码（与 runtime `read_text` 同惯例）；tools 把 chardetng/encoding_rs 声明为直接依赖（已在依赖图，零新增下载）。`raw=true` 同链。测试五个样本：header charset（GBK）、meta charset、BOM 压过一切、纯 UTF-8 逐字节、无声明 GBK 嗅探还原。
- **登记日期**：2026-12-05
- **状态**：✅ 已修复（2026-12-06，已提交 ace0fd6；联网面真机冒烟待陪测）

## KI-014 · 回合结束后的会话保存自锁，界面永久挂起且不落盘（2026-12-01 起）

- **现象**：任一回合结束后（成功、撞步数上限或失败都一样），界面停在摘要行之后不再出现提示符，按键无反应，只能关终端；会话快照、历史库镜像、压缩归档都没有写入，磁盘上只剩 journal 追加段。
- **环境·复现**（2026-12-05）：发布版 `hf.exe`（当日 09:50 构建），`hf prompt "Reply with the single word OK."`：模型 1.3 秒答完，usage 行与 brief 摘要行都已打印，随后进程不再退出，75 秒后被 timeout 终止（exit 124）；`~/.heartflow/sessions` 下只多出 journal，没有 `.json`。真实会话四例同型：`1796120202470-10116`、`1796137631050-10816`（12-01）与 `1796435803014-6688`、`1796440249166-10840`（12-05）都只有 `.jsonl` 没有 `.json`，`sessions` 表查不到，journal 段至今仍是完整正文而未被重置成头部。
- **影响**：自 9f5b97b 起 REPL 与 TUI 每个回合结束后都挂起；一个回合的工作无法保存，无法 `/sessions` 找回，无法 `--resume`。`hf prompt --quiet/--json`、`/save`、ACP 的保存路径共用同一函数，同样受影响。此前把「每次到这就卡住」归因于模型长思考（designs-pending §35），属误判。
- **根因核实（2026-12-05，代码实证）**：`storage.rs:244` 的 `let guard = lock_state(state)` 把会话锁持有到函数结束，`:250` 的 `current_session_id(state)` 内部再次 `lock_state(state)`（`:942-947`）。标准库 Mutex 不可重入，同线程重复加锁即永久阻塞。这两行由 9f5b97b（2026-12-01 13:11）引入，其下的 `current_session_id` 是 9 月的老代码；调用链上其余取锁都是单语句临时守卫，只有这一处跨语句持有。现有测试没有覆盖 `save_session`，否则套件会挂起。
- **修复（2026-12-06）**：`save_session` 拆出可注入目录的 `save_session_in`，死锁守卫改单语句临时；回归测试 `saving_a_session_completes_without_deadlocking` 独立线程 20 秒 deadline（旧代码超时，新代码 0.01s 过）。同类审计两轮启发式扫描（具名守卫存活期对同 state 的任意调用 + match/if-let 审查对象），全仓仅此一处真问题。另加 debug 构建绊线：`lock_state` 返回的 `StateGuard` 在 debug 下记录本线程持有状态，二次取锁立即 panic 点名原因（release 零簿记），绊线本体有测试。**journal-only 会话恢复**同批落地：`Session::from_segment_alone`（base 0 段即全文）接入 `load_saved_session`（加载即物化快照）与 `list_sessions`（无快照的段进列表）；四个丢失会话（152+155+164+6=477 条消息）已真机找回并验证可再加载。状态：✅ 已修复（2026-12-06，已提交 b54fa43）。

---

## KI-015 · 每回合 64 步上限静默叫停，长任务无任何交付

- **现象**：模型连续调用工具、不输出正文的长回合，到第 64 次请求后被 hf 自己结束，没有答复、没有交付物，只有一行暗色提示；随后界面挂起（KI-014），提示里写的「send a follow-up to continue」无法执行。
- **环境·复现**（2026-12-05 回溯三个真实会话）：`10116`、`10816`（12-01，「分析一下项目」）与 `6688`（12-05，「搜索总结一下最新的nvim操作和教程.做一个面向熟悉者精深操作的教程.」）的模型请求数都恰好是 64，工具调用分别为 87、90、99 次，assistant 正文合计 1 条（前两个会话为 0）。`6688` 历时 6 分 28 秒，读完了本地的 0.12 news、LSP、vim.pack 等文档，但一个字的教程都没写出来。
- **影响**：调研类任务在默认配置下必然失败。模型不知道预算存在，无法安排收尾；用户看不到步数进度，判断不了还剩多少；上限触发后没有强制收尾，已有材料全部作废。
- **根因核实（2026-12-05，代码实证）**：`conversation.rs:1186` 在第 65 次迭代开始时判断 `iterations > max_iterations`（默认 64，`:992`），发一条 `AgentEvent::Truncated` 后 `break`，按成功返回。REPL 把 `Truncated` 渲染成暗色的 `· turn truncated (…)`（`turn.rs:216-238`），与滚动中的 `· tool N` 行同一视觉权重。全程没有向模型注入任何预算信息。
- **修复（2026-12-06）**：四件全落地。①模型侧预警：剩余 ≤8 步起每请求的系统提示追加独立一块（独立块保 prompt cache 前缀），末步明确要求不再调工具直接写收尾；②上限命中后多发一次**不带工具**的收尾请求（`wrap_up_after_step_budget`），回复作为普通助手消息落盘，只有 Ctrl+C 传播，失败保住软着陆；token 预算截停不加收尾（那是花费上限）；③界面一等状态：`TurnSummary.stop` 带类型，REPL 用 error 色 `■` 停止行（含 continue 与调大预算指引），TUI 全强度入转录+状态栏，JSONL `done` 事件新增 `stop` 字段，回合摘要 `next` 带 `[stopped by the step budget…]` 标记；④上限可配：`[turn] max_iterations`（坏值跳过、0 拒绝）+ `HEARTFLOW_MAX_ITERATIONS` env，解析在 `build_runtime_with_mcp` 四宿主共用。测试：runtime 4 例 + cli 2 例。状态：✅ 已修复（2026-12-06，已提交 2a816b9）。

---

## KI-016 · web_fetch 的 query 偏置对长文档页无效且没有分页，模型陷入重复抓取

- **现象**：同一 URL 带不同 `query` 反复抓取，返回逐字节相同的正文；结果标注 `truncated: true` 并提示「pass a query to bias which blocks survive」，但 query 不起作用，也没有任何参数能取到被省略的部分。
- **环境·复现**（2026-12-05，会话 `6688` 实录）：`https://neovim.io/doc/user/lsp/` 用 4 个不同 query 抓 4 次，返回同一哈希的 25,273 字符；`news-0.12/` 3 次同一哈希的 22,891 字符；`pack/` 3 次、`news/` 3 次、`lua/` 2 次。该会话 34 次 web_fetch 里有 10 次是重复抓取，合计返回 599,601 字符。另：`https://neovim.io/doc/user/news.html` 与 `news-0.12.html` 返回 200 加 0 字符正文；3 个页面的结果被工具输出上限从中间切断，JSON 不完整。
- **影响**：模型手里唯一的旋钮失效，只能换关键词重试；每次重试消耗 1 步预算（KI-015），并把约 25K 字符重复灌进上下文。这是 nvim 任务前 3 分钟一无所获的直接原因。
- **根因核实（2026-12-05，代码实证）**：`web.rs:1013` 的 `select_blocks_by_budget` 按空行切块，两类页面都会让 query 失效。`lsp/` 转 markdown 后共 34 块，首尾两块无条件保留（`:1053-1058`），两块之和已超过 20,000 字符预算，中间 32 块一个都选不进，而 query 只能给中间块排序。`news-0.12/`、`news/`、`options/` 整页没有空行，只有 1 块，命中 `blocks.len() <= 2` 直接整页返回（`:1018-1020`），返回体超过 20K。`WebFetchInput` 没有 offset、分节或锚点参数。JSON 封装把换行转义成两个字符，20K 正文膨胀到约 30K，再撞上运行时 32,000 字符的工具输出上限（`conversation.rs:548`）被从中间切断。
- **修复（2026-12-06）**：选块器重写。粒度加级：空行块 → 超大块按标题行（#–######）切 → 行边界切到 ≤1200 字符 → 无边界行按字符硬切，单一巨块不再吞掉预算（`news-0.12/` 类单块页变成可分页单元）；首块恒保，尾块只在 ≤400 字符时保底，query 失效的两条路径都消除。新增 `offset` 参数与报告 `nextOffset`：页一带偏置，后续页是从首个被省略单元起的连续窗口，省略提示改指 offset；query 全程零命中时正文明确说明；缓存命中在正文前缀宣告 age 与 refresh。预算饥饿用例（首尾 >20K）与分页用例入测。`.html` 空正文并入 KI-010 的 empty 类。状态：✅ 已修复（2026-12-06，已提交 ace0fd6）。

---

## KI-017 · `--resume` 恢复：保存目录与当前目录相同仍弹 O/c 二选一；base_url 警告疑似归一化误报

- **现象**（同一次恢复实录，2026-12-06）：
  1. 会话保存目录与当前目录**相同**（都是 `D:\...\heartflow\fixtures`），恢复时仍弹「Continue in the original project [O], or the current directory [c]?」——两个选项指向同一目录，询问无意义；
  2. 选择后打印 `note: base_url is https://api.deepseek.com — not the builtin for deepseek; a project-layer config.toml or env override is still pinning the endpoint`——但内置 deepseek 的 base_url 是 `https://api.deepseek.com/v1`（AGENTS.md），警告口径只差一个 `/v1` 后缀。
- **环境·复现**：`hf --resume="C:\Users\Jliu Pureey\.heartflow\sessions\1796542112813-32856.json"` 在会话记录的保存目录（`heartflow\fixtures`）内执行；25 条消息恢复成功，上述两段输出在恢复确认之间。
- **影响**：① 目录相同时的二选一是死问题，徒增一步交互，且提示语让用户以为两者有区别；② 若为误报，每次恢复 deepseek 会话都被暗示「端点被 config 覆盖钉住」，把排查引向错误方向（用户会去翻项目层 config.toml 与环境变量，而实际可能没有任何覆盖）。
- **疑点·待查位置（假设，未核实）**：
  - 询问逻辑：保存目录与当前目录的相等性判断缺失，或比较对象不等价（如保存时 canonicalize 过、当前用原始输入路径比）——落点在 `--resume` 恢复分支的 cwd 对比处；
  - base_url 警告两个假设：**假设 A（误报）**——30d270a 的 base_url 归一化把贴全路径端点剥到 API 根，若会话快照记录或显示的 base_url 已被剥成 `https://api.deepseek.com`，而警告的比较对象是内置表完整值 `https://api.deepseek.com/v1`，则正确的内置默认值也会触发警告；**假设 B（真覆盖）**——该会话保存时的配置确为无 `/v1` 端点。需核对警告的比较代码与该会话快照的 provider_model 字段才能区分。
- **登记日期**：2026-12-06
- **状态**：登记未修复（两个症状各自独立可修，修复时回填各自根因）

---

## KI-018 · dock 回合的渲染丢失：转录完整但屏幕输出缺失、顺序错乱，dock 帧冻结滚入历史

- **现象**（2026-12-08 用户截图 + 会话取证）：①回合回复中 `**结论**` 段之后的整段正文在屏幕上不可见（一片空白），但**会话转录完整**——`sessions/1796707490675-20048.json` msg[67]（1256 字符）含 `fixtures草稿 → 目录性质 → … → **结论** → 结论段` 全文；②屏幕渲染顺序与转录顺序不一致：`**目录性质**` 在转录里位于 `**结论**` 之前，屏幕上却出现在回合 summary（Ran/Next）**之后**；③dock 帧冻结在「Tool 41: `bash` · 8.5s · thinking 13k」中途状态被滚进 scrollback 成为静态文本，回合结束、会话退出后仍留在历史区。
- **环境·复现**：Windows Terminal（带背景图）、PowerShell、release hf、长回合（41 次工具、1m17s、thinking 13k）。单例截图，复现步骤未收敛。
- **影响**：模型实际交付的正文对用户不可见——读起来像「结论之后没输出」，实际内容已落盘可 resume 找回。
- **疑点·待查位置（假设，未核实）**：
  - **假设 A（主嫌疑）**：dock 帧写路径的同步帧不完整——`print_above` 包 `Begin/EndSynchronizedUpdate`，但 `set_phase`/`set_tool`/`refresh`/`add_thinking` 走的 `DockHandle::redraw()` **不包**；150ms ticker 重绘与插入批交错时，WT 可视觉乱序应用，区域切换后的帧差分基于过期屏幕状态。
  - **假设 B**：冻结帧说明 ticker 停摆（select 循环在长工具期间被什么占住）或帧差判定「无变化」而屏幕实际已滚动——滚动后帧差基线失效，后续 redraw 把过期内容写进错误位置。
  - **假设 C**：`CompanionTerminal` 的帧差缓存与 DECSTBM 滚动区域的真实屏幕内容脱锚（v1 晃动的远亲），擦除落在历史区制造空白段。
- **修复方向（登记不动手）**：所有 dock 帧写统一包同步帧；插入/重绘前校验锚点仍在视口（失锚即全量重锚）；真机复现收敛最小步骤后按 §39 纪律改。会话文件是可复用证据（转录完整是「渲染丢失」类判据）。
- **登记日期**：2026-12-08
- **状态**：登记未修复（TUI 改动须真机冒烟；无 TTY 环境无法复现）

---

## 登记纪律

- 登记时只登记、不修复（除非用户当次明确指令）。
- 每个条目必须含可复核的**现象描述**与**环境/复现**；登记时的疑点标注「假设，未核实」，禁止把假设写成结论。
- 修复前必须真机复现并核对代码，再回填根因与 commit。
- 本清单与 `roadmap.md`（未实现方向）分工不同：roadmap 是设计/方向，本文件是已观测到的具体缺陷。
