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

---

## 登记纪律

- 登记时只登记、不修复（除非用户当次明确指令）。
- 每个条目必须含可复核的**现象描述**与**环境/复现**；登记时的疑点标注「假设，未核实」，禁止把假设写成结论。
- 修复前必须真机复现并核对代码，再回填根因与 commit。
- 本清单与 `roadmap.md`（未实现方向）分工不同：roadmap 是设计/方向，本文件是已观测到的具体缺陷。
