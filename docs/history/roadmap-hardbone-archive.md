# 硬骨头执行序列（已落地存档）

源文件 docs/src/roadmap.md，2026-11-27 拆分。内容为原 §11（342-433 行），逐字搬运、未删减。
本节记录已落地的执行序列与顺序建议，保留供回溯；活动路线见 docs/src/roadmap.md。

---

### 11. 硬骨头作战序列（架构级，按依赖排序执行）

> §1–§10 是方向研究（只记录不执行）。本节把其中**需要动大代码 / 改架构**的条目抽出，按依赖排序成**执行序列**，供迭代落地。铁律：所有 TUI 改动须真机冒烟；所有流式路径改动须先录 cassette（当前无已录夹具）。

#### 11.0 根因锁：P2 并发模型 / 事件循环重构（一切的前提）

- **根因（代码实证）**：`crates/cli/src/tui.rs:1889-1935` 的 live-turn 守卫 + `run_one_turn` 在回合边界内联 `await`，把事件循环停住；`tui.rs:451`/`:527` 注释自陈「the loop intercepts these keys before the reducer sees them」——按键拦截层在 reducer 之前。后果：**在飞回合不可被事件循环够到**。
- **要改的大代码**：把 turn driver 从「内联 await 停住循环」改为「可被事件循环 pump 的任务」；live-turn 守卫改为非阻塞轮询；TUI 事件循环拆为「输入采集 / turn 驱动 / 渲染」三相。涉及 `cli/src/tui.rs` 事件循环 + `cli/src/main.rs` `run_one_turn` + `runtime` World 所有权（单写者，§9 事件循环调度）。
- **解锁项（全部挂在它后面）**：P-D Steer、mission 回合自动记账（D1.3）、在飞回合取消（double-Ctrl+C，§4）、§7.2 优雅停机交接、codexmon 工具卡死超时（§8.1）、子代理看门狗（§8.4）、§10.2 每回合 ephemeral + session resume、§10.4 `agent_settled` 真终态（修 `run_one_turn` 终态判据）。
- **风险**：TUI 交互式，本环境无法真机冒烟，须用户陪测；改动前先录 cassette。
- **落地状态（2026-10-22，循环结构已重构，待真机陪测）**：
  - **三相事件循环 ✅**：`drive_loop`（`tui.rs`）拆为 Phase R（脏则渲染）/ Phase T（回合驱动：出队输入、同步 `begin_turn` + `Msg::TurnStarted`、take runtime+prompter 组装回合）/ Phase I（biased `select!`：回合完成臂优先 settle，共享 Msg 通道臂处理导航/reducer/权限/取消/提交）。回合在飞时循环照常迭代，§11.0 根因（内联 await 停住循环）已消除——回归测试 `keys_reach_the_reducer_while_a_turn_is_live` 锁定。
  - **所有权反转 ✅**：回合 future 改为 `'static` 盒装 future（`Pin<Box<dyn Future<Output = TurnResult<C,T>>>>`），**自持有**该回合的 runtime 与 prompter，结束时经 `TurnResult` 交还；循环持 `Vec<Option<ConversationRuntime>>` 槽位（None ⇔ 该 section 回合在飞）。回合中新建 section 不再与借用冲突，且 future 已具 spawn 条件（本次仍就地 poll，未 `tokio::spawn`——下一步可选）。
  - **`run_one_turn` 已溶解 ✅**：原函数整体并入三相，无遗留外壳。
  - **`TurnSaver` seam ✅**（`storage.rs`）：`DiskSaver` 生产实现 + 测试用 `RecordingSaver`，settle 持久化不再耦合真实磁盘路径。
  - **`guide_snapshot` 泛型化 ✅**：改走 trait 级 `executor().pending_tasks()`，不再下钻具体 executor 类型。
  - **在飞取消接线 ✅**：double-Ctrl+C 经 `CancellationToken` 取消在飞回合，settle 仍持久化（`double_interrupt_cancels_the_live_turn` 锁定）。
  - **验证**：`cargo test --workspace` 654 通过 / 0 失败（含 6 个循环级测试：回合完整跑通并持久化、回合中按键达 reducer、follow-up 合并进下一回合、double-Ctrl+C 取消、回合中禁导航、空闲新建 section 独立跑回合）；clippy `-D clippy::all` 干净；panic 棘轮 debt=0；fmt 干净。
  - **诚实边界（未做）**：① future 仍未真正 `tokio::spawn`（就地 poll，跨线程并发留给 P2 下一步）；② **真机冒烟未做**（本环境无 TTY）——须用户按下方陪测清单逐项验证后才算闭合；③ 流式路径本体（runtime）未动，未录 cassette 不阻塞本项，但后续 §11.5 流式改动仍须先录。
  - **真机陪测清单**：正常多轮对话与 follow-up 合并；回合中 PageUp/PageDown 滚动与按键响应；double-Ctrl+C 取消在飞回合（transcript 出现取消痕迹且会话已保存）；回合中 Ctrl+PgUp/PgDn 被拦（出现 "finish or cancel" 守卫提示）；Ctrl+N 新建 section 并独立跑回合；权限弹窗（Allow/Deny）在回合中正常往返；退出（idle 双击 Ctrl+C / 回合中取消后退出）无卡死、无 panic。

#### 11.1 TUI 升级（用户点名，真机冒烟陪测）

- **P-C TUI 三件套（§1 P-C）**：回合内输入路由补 `DeliveryMode` + 计数显示；队列编辑键位（withdraw/edit/reorder/改派）；引导 overlay（T6 两栏可编辑确认）。
- **KI-001 Alt+Enter 全屏**（known-issues.md）：交互式 PTY 内 Alt+Enter 被 TUI 按键拦截层吃掉，未透传 → 交互态激活时透传 PTY。
- **KI-002 Ctrl+C 提示过短**（known-issues.md）：打断/确认提示走瞬时 `status_note` 被下一帧覆盖 → 改为持久状态栏保留到结算或显式超时。
- **已知未修（§9）**：TUI 流式尾部每帧 clone、表格列宽不按终端封顶 → 端到端冒烟 + cassette 后改。
- **铁律**：TUI 斜杠命令派发（`println!` 与 alt-screen 不兼容）刻意不盲改，只有真机冒烟能验。
- **依赖**：KI-001/002 是「拦截层局部透传」小改，可**先于 11.0** 落地；P-C 三件套建议 11.0 后做最稳。
- **落地状态（2026-10-23，KI-001/002 已修；2026-10-24，P-C 三件套已落地；均待真机冒烟）**：
  - **KI-001 根因更正（代码实证）**：「TUI 拦截层吃掉 Alt+Enter」不成立——无绑定认领该键、textarea 对任意修饰键 Enter 都插换行；「全屏」来自 Windows Terminal 默认键绑定 `alt+enter → toggleFullscreen` 在 ConPTY 之前消费按键。且「透传 PTY」无机制可挂（全仓无 PTY，`!CMD`/bash 子进程 stdin 均 null）。真缺陷 = TUI 与 REPL 输入面不一致：TUI 里 Shift+Enter 因 keymap 匹配掩盖 SHIFT 而**提交**（REPL 是换行），宿主吃掉 Alt+Enter 后用户无可用多行键。修复 = `on_key` 在 keymap 解析前拦截 Shift/Alt+Enter 插换行 + 输入栏标题提示 `shift+enter newline`（与 REPL「裸 Enter 发送、Shift/Alt+Enter 换行」对齐）。
  - **KI-002 修复**：`App::rendered_status_note()` 把武装（`ctrl_c_armed`）与确认打断（新增 `cancel_requested`，直到回合结算）做成**状态派生的粘性覆盖**，流事件（每个 `ToolUse` 重写瞬态 note）盖不掉；提示寿命与状态严格同寿命（他键解除武装/回合结算即消失），免超时器。循环级测试 `the_armed_cancel_hint_survives_streaming_tool_events` + 3 个 App 级测试锁定。
  - **P-C 三件套（2026-10-24）**：
    - **队列编辑面板**：`Action::QueuePanel`（默认 **Ctrl+Q**，可重映射；空队开面板给提示不开死面板）模态浮层，行为读**活队列**（settle 递送后面板不显示幽灵行）：↑/↓ 选择、`e` 取出回输入框回炉（D2.4）、`x` 撤条入台账、`+/-` 前后移、`l` 在 main+既有 lane 间轮转改派、Esc 关闭；回合中可开（队列变更只在 settle 边界生效，不打扰在飞回合）；权限弹窗弹出时压下面板。REPL 侧补 `/queue relane <id> <lane>`（D2.4 改派此前两面皆缺，core 补 `reassign_lane`——lane 是观测/编辑维度，不动到达序）。
    - **引导 overlay 升 T6 两栏可编辑**：草稿装进 overlay 内的 `TextArea`（左栏任务+说明、右栏可编辑草稿、粘贴进草稿），Enter 发送**编辑后**的正文（所见即所发不变，只是所见可改）；Esc 取消任务留输入框不变。
    - **输入路由与计数**：mode 路由已随 §11.2 落地（Enter=FollowUp、Ctrl+S=Steer）；状态栏计数分流 `[N queued · M steering]`。
    - **测试**：core `reassign_lane`（no-op 边界 + 不动序）、App 级 3（面板编辑/撤条/重排/改派全走查、末条撤空自动关、guide 编辑后发送）、循环级 `a_withdrawn_queue_entry_never_runs`（回合中排入→面板撤条→结算后零递送，请求数=1）。
  - **验证**：763 通过 / 0 失败、clippy `-D clippy::all` 干净、fmt 干净、panic 棘轮 debt=0（uv 跑）。**真机冒烟待陪测**（新增 3 张：① 回合中 Ctrl+Q 开面板、e/x/+/-/l 各操作、Esc 关闭；② Ctrl+G 草稿可编辑、Enter 发送编辑后正文；③ 状态栏 queued/steering 分流计数）。

#### 11.2 P-D Steer（注入在飞回合）

- 前置 11.0。递送语义 `Steer` = 注入当前回合（§1 D2.x）；默认 `FollowUp`，`Steer` 经 11.0 可用。逐条 steer 递送 + 失败按条目重排 + 明示（§1 P-D/P-E）。
- **落地状态（2026-10-23，全链落地，待真机冒烟）**：
  - **runtime 半边**：`SteerMailbox`（`Arc<Mutex<VecDeque<String>>>` 共享信箱，锁污染恢复）+ `ConversationRuntime::set_steer_mailbox`（按回合武装，回合前设置、settle 时复位）；回合循环在**迭代边界**（与取消检查同点——pi「runner 在安全点消费，不抢断 LLM 调用」语义）drain 信箱，把每条 steer 作为**用户消息**追加进 session，发 `AgentEvent::Steered(text)`；无工具调用的末轮自然结束 → 未消费的 steer 留给宿主回收。测试：`steered_text_joins_the_next_request_as_a_user_message`（工具处理器内 push，断言第二请求携带、第一请求不携带、恰好一个事件）。
  - **core 半边**：`DeliveryMode { Steer, FollowUp(默认，D2.3), Auto(保留) }` 进 `QueueEntry`（`#[serde(default)]`，旧 queue.json 无该字段可加载，测试钉死）；`send_with_mode` + `claim_steered`（pi FIFO 文本认领：等文本的最旧 steer 条目认领 `Steered` 事件，Delivered 入台账，幂等）+ `recover_pending_steers`（未消费→FollowUp，条目不丢）+ `drain_injection` 排除 Steer 条目（steers 永不混进下一回合合并注入）。
  - **TUI 半边**：`Action::SteerSubmit`（默认 **Ctrl+S**，可经 keymap.toml 重映射；空闲时回落为普通 submit，永不是死键）；`submit_steer` 回合在飞时入队（mode=Steer 供 `/queue` 观测）+ 暂存给循环推入信箱 + transcript 回显 `(steering)`；`Steered` 事件到达时认领条目 + `· steered:` 行明示；settle 时先 `recover_pending_steers`（transcript `· N late steer(s) queued as follow-up(s)` 明示）再合并注入——**「child completed before consuming steering」诚实命名**。循环级测试：`a_steer_joins_the_running_turns_next_request`（Ctrl+S 后第二请求携带文本、第一请求不携带）+ `a_late_steer_is_recovered_as_the_next_turn`（无工具回合结算后 steer 转下一回合，saves=2）。
  - **诚实边界**：REPL 侧无 in-flight 输入面，steer 仅 TUI 可达（turn.rs 的 `Steered` 臂保持穷尽）；`Auto` 模式保留未实现（steer 保持显式，默认语义不变）；TUI 注入仍是「合并注入」形态（逐条递送的 TUI 化属 P-C 队列编辑键位）。
  - **验证**：755 通过 / 0 失败（+8 新测试）、clippy `-D clippy::all` 干净、fmt 干净、panic 棘轮 debt=0（uv 跑）。**真机冒烟卡**：回合运行中 Ctrl+S 发文本 → 状态栏 `steering` 提示、工具步后模型看到并回应；无工具短回合中 Ctrl+S → 回合结束出现 `late steer(s) queued` 且下一回合执行该文本；`/queue` 列表出现 `·steer` 标注条目。

#### 11.3 mission 回合自动记账 + 在飞回合取消

- **D1.3 runtime 续跑驱动器**：每 turn 开头注入 mission reminder（status + criteria + 预算剩余）；截止调度（到期限提醒，不杀）。前置 11.0 事件循环够到。
- **在飞回合取消（§4）**：double-Ctrl+C 取消在飞回合。前置 11.0。
- **落地状态（2026-10-23，D1.3 全链落地，待真机冒烟；在飞取消已随 §11.0 落地）**：
  - **reminder 注入**：`runtime::mission::turn_reminder`（纯函数）把盘上账本投影为单条系统提示段——Active 带 `goal_continue`（kimi「runtime 驱动续跑而非模型自觉」）+ 判据进度 + 三轴预算 + ≥90% attention；Blocked 带「本回合决定：解阻/改派/暂停」；Paused 一行不带续跑催促（暂停是主动选择，账本应尊重）；budget-exhausted 跳过（D1.2 停提醒不关）、Complete 跳过。经 `ConversationRuntime::set_turn_context` **追加进每请求的 system_prompt 末尾**——刻意不落盘 session（投影非事实源），回合边界由宿主重建；段内容回合内稳定，prompt cache 只在账本真变时重付。REPL（`run_turn_interactive`，doctor/plan 同路）与 TUI（Phase T 回合组装）两面接线。
  - **回合自动记账**：`runtime::mission::auto_record_turn(root, tokens)`——**仅当恰好一个 Active mission** 才把该回合的 tokens(input+output) 记入并触发 needs-attention（多活跃归属是猜测，不写）；**只记成功回合**（失败回合不是有效工作，不该清 blocked streak / 推进 turn 预算）；REPL 打印 attention、TUI 落 transcript 行。手动 `/mission record` 保留。
  - **测试**：`turn_reminder_renders_each_open_state_and_skips_closed_work`（四态渲染 + 两类跳过 + 空账 None）、`auto_record_turn_accounts_the_single_active_mission_only`（记账/D1.2 停提醒/多活跃零写入）、`turn_context_rides_the_system_prompt_and_never_the_session`（段追加、清除即消失、session 无痕）。
  - **诚实边界**：「截止调度」未做独立调度器——墙钟到期即预算耗尽路径，由 reminder 内嵌的 budget_attention 覆盖「到期提醒不杀」（D1.2 预算不杀本就成立），独立 deadline scheduler（日历时刻触发）无真实需求前不加。多活跃 mission 的回合归属仍是空白（等「当前 mission」显式绑定设计）。
  - **验证**：758 通过 / 0 失败、clippy 干净、fmt 干净、panic 棘轮 debt=0。真机冒烟卡：`/mission create` 后任一回合请求应含 reminder（可用 `/mission` 状态对照 tokens/turns 增长）；预算 ≥90% 回合末出现 attention 行。

#### 11.4 per-section 泳道递送轮转（TUI 半边）

- 数据结构（`QueueEntry.lane`）+ REPL 观测面已落地（§1 2026-10-22 批次）；TUI 侧轮转规则（`MAX_SECTIONS=9`，`tui.rs:1103`）未做。前置 11.1 TUI 升级的队列编辑键位。
- **落地状态（2026-10-24，全链落地，待真机冒烟）**：
  - **轮转规则裁决（按 D2.1 既定倾向）**：**section 就是递送泳道**——轮转发生在 section 之间，section 内部保持到达序（lane 维持「观测与编辑维度」纪律，2026-10-22 批次的约束原样保留）。循环空闲且无 fresh 提交待跑时，`Shell::next_queue_section` 从 `delivery_cursor` 起环形扫描，取下一个有待发条目的 section，**一次取一条**跑一个完整回合（`/queue merge` 的 section 仍按 opt-in 整队合并为一条）；游标在被服务的 section 之后推进——公平轮转而非前排独占。这同时补齐了 D2.2 的 TUI 半边：TUI 递送从「整队合并注入」改为**默认逐条**（与 REPL 逐条路径同语义，裸文本、无合并头）。
  - **前置解锁：回合事件按 section 路由**——`Msg::Event/TurnStarted/TurnFinished` 携带 section 标签，后台 section 的回合流进**自己的** transcript/状态栏，绝不污染活动 section；`Msg::PermissionRequest` 仍属活动面。由此**解除 §11.0 时代的「回合中禁止切换 section」封锁**（该封锁是为旧内联循环设的防线）：回合运行中可自由 Ctrl+PgDn/PgUp/Ctrl+T 切换与开新 section——这正是「当前工作时切换另一个 section」的原始诉求；后台回合运行时活动 section 的 Ctrl+C/Esc **转交运行中 section** 处理（双击取消语义全局一致，Esc 不再误退整个 shell）。
  - **自动递送的护栏**：轮转是自动的，失败的条目**自动重排一次**；**同一 id 连续第二次失败终态化为 `Failed`**（台账可见、明示）——自动队列绝不无限重试毒条目。迟到 steer 的回收（§11.2）改为留在本 section 队列里等轮转，不再整队合并注入。
  - **测试**：`follow_ups_submitted_during_a_turn_run_one_per_turn`（逐条递送，每条一个请求）、`section_navigation_works_while_a_turn_is_live`（封锁解除，回合中切换、回合留在原 section）、`queued_work_rotates_into_a_background_section`（标题场景：排队工作在后台 section 自动跑完、操作者已切走、台账 delivered）、`a_poisoned_queue_entry_fails_after_one_retry`（恰好两次尝试后 Failed，请求数=3）。循环测试的 `LoopReport` 新增全 section 台账快照。
  - **验证**：765 通过 / 0 失败、clippy `-D clippy::all` 干净、fmt 干净、panic 棘轮 debt=0（uv）。顺手修掉 `jobs.rs` 槽位测试的固定 120ms sleep 时序断言（满载并行下饿死，改有界轮询）。**真机冒烟卡**：① 回合中 Ctrl+T/Ctrl+PgDn 切换 section，原 section 的回合继续、tab 带 `*`、流式只进原 section；② section A 排两条 follow-up → 切到 section B → A 的条目在后台逐条自动跑完、状态栏计数递减；③ 制造一条必败 follow-up → 观察一次自动重试后 `Failed` 入台账、不再无限请求。

#### 11.5 次级 / 独立（不阻塞主线）

- **§4 cassette 录制扩展**为 ds4 式集成测试：先录夹具（铁律），再动流式路径。
  - **落地状态（2026-10-24，夹具已录 + 离线回放套件上线）**：机制本就全备（`CassetteClient` Record/Replay、请求逐节比对、`HEARTFLOW_CASSETTE` 已接进 hf 装配），缺的是**真实夹具**——现已录两个 DeepSeek 实链路夹具入库（`crates/provider/tests/fixtures/`）：
    - `text-turn.json`：纯文本回合（含 25 条真实 reasoning delta——推理流首次有了离线回归锚点）；录制命令：`HEARTFLOW_CASSETTE=record:crates/provider/tests/fixtures/text-turn.json hf prompt -q "..."`。
    - `tool-turn.json`：真实工具往返（模型真实发起 `bash` 调用、真实执行、第二请求携带真实结果）。
    - **离线回放集成套件**（`crates/provider/tests/fixtures.rs`，4 测试）：从夹具读回**录制的系统提示**（非重建——含日期/git 状态的活提示天然不可复现）+ 夹具供给工具结果的 `FixtureExecutor`（跨平台确定性：录制的 PowerShell 输出不必在 Linux CI 重跑）→ 复穿真 `ConversationRuntime`；任何提示组装/回放投影/工具广告/消息序漂移都会在请求比对处点名失败——**从此流式路径改动有了可跑进 CI 的回归网**（ds4 四轴：模型/协议加载、提示渲染、工具往返、会话配对不变量）。
    - **脱敏护栏**：夹具扫描测试（`sk-` 形值/Bearer 即败）+ 提交前人工核验（环境变量名会出现在系统提示文档段，属正常；值绝不入库）。诚实边界：保真层级是 **AgentEvent**（非 wire 字节，§7.2.4 既定裁决）；带错误工具结果的回合暂不可逐字回放（执行器错误由循环自行格式化）；夹具含日期/git 状态，**改提示组装后须重录**（重录命令即一行 env + `hf prompt`）。
    - provider 公开面新增 `read_entries`/`RecordedEntry`（夹具读取 API）。
- **§10.2 ephemeral + session resume** / **§10.4 `agent_settled` 真终态**：与 11.0 同源，可在 11.0 一并收口。**收口核对（2026-10-24）**：§11.0 后「回合终态」= turn future 解出（重试在 api 层内、压缩在循环内、steer 吸收后循环继续下一迭代——`agent_settled` 语义在 `run_turn` 结构内成立）；§10.2 的「勿让长生命周期进程卡住事件循环」已由三相循环 + §11.4 后台 section 轮转覆盖；heartflow 是 HTTP 客户端无 per-turn 进程可 ephemeral——两条按「架构上已吸收」结案，无需独立改动。
- **跨进程单写者 World（P2 跨进程）**：进程内 Semaphore 先行，跨进程槽位留给 bash 长任务外置（§1）再搬。~~已知缺口：job id 是进程本地序号，两进程共用 `JOBS_ROOT` 会互踩~~（2026-10-24 已修：pid 命名空间 + 探活对账，见 §4 遗留记录更新）。
- **全树 `cargo update`**：无关 major 的传递刷新，独立小步验证（brotli 8→9 等）。
- **§7.1 deepseek-recipe 引入评估**：外部依赖大决策，须先验证 MSRV/构建体积，不在硬骨头首批。

#### 执行顺序建议（明日）

1. **11.0 根因锁**（最大架构块，先做解锁一切）—— 本环境无法真机冒烟，用户陪测。
2. **11.1 TUI 升级 + KI-001/002**（用户点名陪测）—— KI-001/002 小改可先于 11.0。
3. **11.2 / 11.3**（Steer + mission 记账 + 取消，前置 11.0）。
4. **11.4**（per-section 轮转，前置 11.1）。


