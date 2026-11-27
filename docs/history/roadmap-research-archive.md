# 路线图研究档案（外部项目借鉴）

源文件 docs/src/roadmap.md，2026-11-27 拆分。内容为原 §1 借鉴点子子节（47-225 行）与 §4 借鉴点子子节（256-328 行），逐字搬运、未删减。
这些是设计研究素材，不再是活动路线图；活动面见 docs/src/roadmap.md，先不做清单见 docs/src/roadmap-deferred.md。

---

#### 借鉴点子（pi-subagents 深度研读，设计/架构级，待落地）

从 `src/intercom/native-supervisor-channel.ts` 与 `src/shared/parent-wake.ts` 提炼七条可直接照搬的协议级模式：

1. **文件信箱 + 原子 0600 写入 + 生命周期 GC**：worker 写 `requests/<id>.json`、监工回 `replies/<id>.json`，目录 `mode 0700`、写入走 `writeAtomicJson`（temp+rename，:122-133/:238/:573-584）；请求有 `pending/resolved/expired/inactive/missing/wrong-session` 六态（:517-528），resolved/expired/inactive 即删源文件；空通道 60s 后 GC（:394-434）。→ heartflow 跨进程工人（bash 长任务）走同样的磁盘信箱，崩溃不丢问；进程内工人用 `mpsc` 即可。
2. **reason 三分法含 fire-and-forget**：`progress_update` 设 `expectsReply=false`，监工收到即删、不触发回合（:213/:825-830）；仅 `need_decision`/`interview_request` 唤醒监工。→ 这正是「监工默认等候，收到工人消息才工作」的最小实现：汇报不唤醒，阻塞决策才唤醒。
3. **按需门控轮询（空闲零 CPU）**：`hasTransportDemand()` 为真才起 500ms 轮询，否则停（:769-780/:980-990）。→ 监工空闲时彻底不占轮询。
4. **双阶超时 + 排队续命**：ask 默认 10min（`PI_INTERCOM_ASK_TIMEOUT_MS` 可配，:29），父会话正忙、notice 被排在忙 run 后时，`extendQueuedNotices` 把 `expiresAt` 续半程（:961-978）——问因父忙而不超时。
5. **settle 提醒预算 + 禁止自动批准**：父回合即将 settle 而仍有未答 ask，注入「Silent supervisor wake」提醒；预算耗尽再注入 `BLOCKED` 条目，但明文「Do not auto-approve」（:877-930）。→ 工人不被静默饿死，监工绝不代工人越权批准。
6. **会话继承重匹配**：`requestMatchesOwner` + `inheritedSessionIds` + `ownsRun`（:436-449）、`noticeDelivered`/`parentRunSettled`（:940-950）——压缩/重载后，在飞 ask 凭 runId 重新匹配到当前会话，不丢。
7. **有界资源**：单消息 64KiB 上限（:28）、关联表 256 条 + 10min 保留（:34-35）。→ 信箱不会无限涨。

唤醒契约（`parent-wake.ts`）：仅 idle 父会话才真正触发回合（`PARENT_WAKE_TEXT` 限定监工被唤醒时「不重跑已完成工作、不越权、只在本授权内答复」），busy 只 append；10s pending 上限，过则视为放弃（notice 已在会话里，仅丢回合，:3-6/:57-78）。reload 不丢 reservation、真 shutdown 才清（:92-94）。

#### 借鉴点子（kimi-code：Goal 模式 + 状态机 ReAct，源码实证，待落地 §1/§4）

1. **Goal 模式 = mission 完成定义 + 三轴预算 + 四态状态机 + 续跑驱动器（源码实证，`packages/agent-core-v2/src/features/goal/`）**：goal 功能四工具 `CreateGoalTool` / `GetGoalTool` / `SetGoalBudgetTool` / `UpdateGoalTool`（`goalFeature.ts:27-41`）；`GoalSnapshot`（`types.ts:24-34`）= `objective` + **`completionCriterion`**（完成判据，即 mission 的「验收标准」；粘贴稿所谓 "rubric" 的源码实际术语）+ `status` + `turnsUsed/tokensUsed/wallClockMs` + `budget`；`GoalStatus = active|paused|blocked|complete` 四态（`types.ts:1`）；**三轴预算** `GoalBudgetLimits = tokenBudget|turnBudget|wallClockBudgetMs` + `GoalBudgetReport` 剩余/达成/超支（`types.ts:5-22`，比 §4 pi-subagents 纯 token 预算更细）。
   - **UpdateGoalTool 的完成/阻塞纪律（`tools/update-goal/update-goal.md`，可直接抄的提示词工程）**：`complete` 仅当「目标满足且所有显式验证通过」——**弱/间接证据不算完成、预算将尽或想停不算完成、只出了计划/首遍/部分结果不算**；`blocked` 需**同一阻塞连续 ≥3 个 goal 回合**才可标记（防一遇阻就弃），且「工作大/难/慢/不确定/待验证」都不构成 blocked；「**多数活跃 goal 回合不应调此工具**，做完一个有用切片且仍有实质工作就正常结束回合，**runtime 会在下一 goal 回合提示继续**」——即 `goal_continue` 由 runtime 驱动而非模型自觉；「状态是机器可读信号，完成摘要/阻塞解释由模型在下一句写」——机器信号与人话分离。
   - 每回合注入 active/blocked/paused 三态 reminder（`features/goal/injection/`）+ `goalDeadlineScheduler`（截止调度）。
   - → heartflow 落点：这是 §1 监工 mission「**何时算干完 + 预算 + 状态 + 谁驱动续跑**」的完整范本——mission 应带 `completionCriterion` + 三轴预算 + 四态，并把 UpdateGoal 的「反过早完成 / 反过早放弃」纪律写进 mission 系统提示；runtime 自动续跑 goal 回合 = §1「回合串联」的驱动器（比单纯 `goal_continue` 注入更强：默认就续，除非显式 complete/blocked）。
2. **事件驱动状态机 ReAct（源码实证，对照 kimi `human/agent/turn.ts`）**：经典 ReAct while 循环的外部介入是「纸条 + 轮询」——循环只能在**迭代边界**看到 abort，LLM 调用期间是**死区**，Esc 白花一整次调用；状态机把介入点变成**图上的边**。已核实的结构：`{ type: 'turn.abort' }` 事件类型（:199）与 `invoke`(LLM 调用) 态（:460/:492）**并列**，abort 直达进行中的调用（迁移 :470/:706/:723/:803/:817/:865 → `#turn.aborted` :812）；`llm.done` 的 guard「`toolCalls.length > 0`→acting / 否则 done」**就是 ReAct 本身**（:575）；`retrying` 是**带定时器的状态**（`after: { retryDelay: 'thinking' }` :719-720，等待期间 abort 依然可达、定时器随状态迁移一起清除）；`mailbox + run-to-completion` = 零锁并发；`snapshot()` 让状态成为外部可读的**数据**（`loopService.ts`）。→ heartflow 落点：`runtime` agent loop（P1 已异步化、P2 并发模型规划中）应把「回合」建模为状态机，使 (a) abort 能打断**在飞**的 LLM/工具调用（对应 §4 ds4 cooperative interruption + easy-llm-cli `execute(AbortSignal)`，修本仓「abort 只在回合边界生效」的隐患）；(b) 「等待/重试」是一等状态而非 try/except 嵌套（对应 `crates/api/src/retry.rs` 重试路径）；(c) `snapshot()` 供 §4 可观测性与 §1 监工观测工人状态。同进程工人循环直接复用这台小机器（mailbox 语义天然适配 §1 消息总线）。

#### 设计规格：mission 完成判据 + 三轴预算（kimi-code Goal 范本，待落地 §1，仅记录）

范本已源码核实（`.workbuddy/kimi-code/packages/agent-core-v2/src/features/goal/`，详见 §1 上文条目）。本规格把它落成 heartflow 的数据结构与推进相。

**数据结构（设计，未实现）**：

```rust
/// 监工全权负责项目的耐久任务单元（pi-subagents mission + kimi goal 合体）。
struct Mission {
    id: MissionId,
    objective: String,
    criteria: Vec<CompletionCriterion>,   // 全部满足才可 Complete（kimi completionCriterion）
    status: MissionStatus,                // Active | Paused | Blocked | Complete
    budget: MissionBudget,                // token / turn / wall_clock 三轴，None = 不限
    used: MissionUsage,                   // turns_used / tokens_used / wall_clock_ms
    ledger: MissionLedger,                // durable state.json + delivery receipts
}

enum CompletionCriterion {
    CommandSucceeds { cmd: String },          // 验收命令退出码 0
    FileMatches { path: String, pattern: String },
    NoDiagnostics { scope: PathBuf },         // cargo check / LSP 干净
    HumanApproved,                            // 用户/监工显式批准
    FreeText { check: String },               // 模型自述判据（弱证据，须搭配上面任一条）
}
```

**D1.1 完成纪律（UpdateGoalTool 提示词契约，可直接抄）**：`complete` 仅当「objective 满足且所有显式验证通过」；弱/间接证据、预算将尽、只出计划/首遍/部分结果——都不算完成；`blocked` 需同一阻塞连续 ≥3 个 mission 回合（防一遇阻就弃）；「多数活跃回合不应调 update，做完一个有用切片即正常结束回合，**runtime 下一回合提示继续**」——续跑由 runtime 驱动而非模型自觉；机器状态信号与人话摘要分离（`tools/update-goal/update-goal.md`）。

**D1.2 三轴预算 + needs-attention**：任一轴将尽（≥90%）→ 回合末注入「剩余预算 + 下一就绪动作」提醒监工；超支 → 转 `budget-exhausted`：**停提醒但不关 mission**（pi-subagents `missions.md:42-64` 口径——大项目跨多次会话续命，不因单次预算耗尽被杀）。

**D1.3 runtime 续跑驱动器**：每 turn 开头注入 mission reminder（status + criteria 进度 + 预算剩余 + `goal_continue` 语义「上一回合未完成，继续」）；截止调度（kimi `goalDeadlineScheduler` 式）：到期未完成 → 提醒监工，**不自动杀 mission**。

**D1.4 落点映射**：监工 = mission owner（create/pause/resume/complete 四权限，「全权负责项目」的落地）；工人 = 执行体，经 §1 `contact_supervisor` 三 reason 上报（`progress_update` 不唤醒）；mission ledger = pi-subagents `state.json`（文件锁 + 原子写 + 256KiB 上限，`missions.md:24`）；恢复优先级：`mission.list/show` 先于一切新动作（压缩/重启后第一动作，与 §1 会话继承重匹配同源）。

**推进相**：P-A mission ledger（durable state + receipts，纯存储层可离线测）→ P-B criteria + UpdateGoal 纪律进 mission 系统提示 → P-C runtime 续跑注入 + 截止调度 → P-D 观测（snapshot 供 §4 可观测性 + 监工观测工人状态）。

**明确不做**：通用任务平台、跨机器编排、**自动批准**（pi-subagents settle 纪律「Do not auto-approve」明文保留——监工绝不代工人越权）。

#### 多子代理：spawn 面、并行组与容量治理（pi-subagents 源码实证，待落地）

**现状（代码实证）**：工具面是单会话单循环——`crates/tools/src/lib.rs:366` `execute_tool` 固定分发 15+ 工具，`AgentRuntime` 一实例持有 `session()` + `executor()`（`crates/runtime/src/conversation.rs:1039-1079`，另有 `reset_for_task`/`seed_plan` 供任务环换新鲜上下文）。**没有 spawn 面**：模型无法让「另一个自己」并行做事，§1 的监工/工人因此还缺执行体。

**pi-subagents 的多子代理机制（`archive/pi-research/pi-subagents`，源码实证）**：

1. **并行组（parallel groups）**：run 的步骤不是单纯链——`normalizeParallelGroups(run.parallelGroups, steps, chainStepCount)`（`src/runs/background/async-job-tracker.ts:156`）把步骤分成串行链 + 同组并行；job 状态带 `currentStep`/`chainStepCount`/`parallelGroups`/`hasParallelGroups`/`activeParallelGroup`，widget 只渲染**活跃并行组**的步（:157-162）——进度视图不被 64 个工人同时刷爆。→ heartflow 落点：`subagent` 工具一次 spawn N 个工人时，参数就是「chain 步骤表 + 并行组标注」，观测面按组折叠。
2. **child-safe state**：子进程拿到全新 state（`src/extension/fanout-child.ts:41-64` `createChildSafeState`）——不继承父的轮询器/watcher/completionSeen，只带必要配置。→ heartflow 落点：子进程工人 = 新 `AgentRuntime` + 显式传入的 mission/budget/权限，**不共享父的任何可变状态**（对应 §4 ds4 单写者纪律）。
3. **能力天花板（交集语义）**：派生子代理时能力取交集——`intersectSubagentCapabilityCeilings`（`src/runs/background/async-resume.ts:10`）+ `intersectThinkingCeilings`（:18）+ tool budget 三档 soft/hard/block。子代理只能**更窄不能更宽**。→ heartflow 落点：直接对应本仓权限门（`crates/cli/src/permissions.rs` 的 mode + Prompt gate）——工人权限档 ≤ 监工，取交集而非继承。
4. **容量治理（跨进程槽位）**：`src/runs/background/active-async-capacity.ts` 用文件化 slot 预留（`ActiveAsyncCapacityOwner`：reservationToken + generation + ownerSessionKey + slot，:16-31），abandoned slot 5min–24h 后释放（默认 20min，:11-14）；放槽前要 **PID 活性 + process-terminal proof 双重证据**。→ heartflow 落点：进程内先用 `Semaphore`（默认并发上限待 D 定）；跨进程槽位留给 bash 长任务外置时再搬（与 §4 pi-job-listener 条目合流）。
5. **恢复/续跑二态**：`AsyncResumeTarget.kind: "live" | "revive"`（`async-resume.ts:42-64`）——活着就 reattach（挂监视器），死了就 revive（新进程接旧 `sessionFile` + `managedWorktree` 保留工作树 + `launchContractDigest` 校验启动契约未变）。→ heartflow 落点：§1「会话继承重匹配」的执行体；`launchContractDigest` 对应「配置热重载后旧 worker 的契约校验」。
6. **headless 排空**：`src/runs/background/auto-drain.ts:41` `drainOutstandingWork`——无头会话退出前**排空本 session 全部后台工作（含排空期间新增的）**，默认 30min 超时（:9），session 变更即停，有未决 supervisor request 即 break。→ heartflow 落点：`hf -p`/pipe 模式退出前的收尾；与 §7.2 优雅停机同族。

**落点**：新工具 `subagent`（`execute_tool` 加分支，tools crate）或 runtime 层 `spawn_worker(objective, budget, capability_ceiling)`；worker = 同进程 `AgentRuntime` 实例（默认，快、可流式、共享 MCP 连接）或子进程（隔离，由参数决定）。**明确不做**：通用多 agent 平台、跨机器编排、worker 自建工具（工具面仍由宿主注册表单点分发）。

#### pi 的 job：异步任务系统（pi-subagents 源码实证，待落地 §1/§4）

job = 「提交后不必原地等」的任务单元。pi-subagents 把这套做成了完整契约；heartflow 现在**只有**回合内队列（见下节），没有任何跨回合/跨会话的任务存活机制。

1. **磁盘目录即状态机**：每个 async run 一个目录——`status.json`（状态快照）+ `events.jsonl`（追加事件流）+ `control/`（控制收件箱）+ `results/`（结果）。状态集 `queued/running/complete/failed/partial/paused/rejected/stopped`（`src/runs/background/async-job-tracker.ts:67-68`），外部 provider 再加 `blocked`（`src/api/external-job-provider.ts:11`）。→ heartflow 落点：`store` crate（SQLite）存索引 + `~/.heartflow/jobs/<id>/` 存目录；状态机先在纯存储层落地（离线可测）。
2. **观察者三件套**（`async-job-tracker.ts`）：per-job `fs.watch`（status.json / events.jsonl / control 目录，:620-675）+ **5s liveness sweep 兜底**（:58，漏事件的安全网）+ 25ms 刷新 debounce（:59）；事件读取是**字节游标增量**（:286-411：mid-line 起点检测、1MB 单行上限、2MB 扫描窗、只推进到最后一个完整行）——「不重扫、确定即发射」铁律的磁盘版。→ heartflow 落点：`notify` crate 可选（Windows 上 fs.watch 本就不可靠，sweep 是主、watch 是优化——pi 的 `shouldUseNativeFsWatch` 是同款判断）；游标式读法直接对应本仓「流式两路径不按 delta 重解析」。
3. **恢复与对账**：会话切换/重载后 `restoreActiveJobs` 按 sessionId 重新挂上 queued/running 的 job（:849-871）；`stale-run-reconciler` 对账「目录在但进程不在」的孤儿 run；status.json 缺失时 queued→running 的宽恕推进（:583-587）——**观察缺失不等于任务失败**。
4. **保留与 GC**：终态后 10s 才清理（:88/:222-234）；fleet 视图只保留最近 20 条终态（:57/:70-77）。→ heartflow 落点：job 列表有界，`/jobs` 不无限涨。
5. **控制收件箱（跨 OS 的关键修正）**：Windows 不能跨进程投递信号（`process.kill` 抛 `ENOSYS`，原 SIGUSR2 方案在 Windows 上**完全不可用**）→ 改成文件收件箱：`control/{interrupt,timeout,stop}.json` + `steer-requests/`，原子写（temp+rename）、消费即删（幂等）、`*-inbox-closed.json` 终态标记 + **写后复检的竞态处理**（写了才发现已关闭 → 删掉并报错，`src/runs/background/control-channel.ts:269-273/:310-314`）。→ heartflow 落点：子进程工人的唯一控制通道（与 §1 文件信箱同构）；这条同时是 Windows 优先环境的直接答案。
6. **调度（scheduled-runs，`src/runs/background/scheduled-runs.ts:26-79`）**：九动作 `schedule.create/list/show/history/pause/resume/run/run-due/delete`；trigger 三型 `once`/`interval`/`calendar`（calendar = day|week + HH:mm + IANA 时区，`src/runs/background/calendar-schedule.ts:13-30`，DST 取早、32 天搜索窗、不存在的时间跳过）；**`overlap: "skip"` 是唯一重叠语义**（不排队、不并行，上一个没完这一个就 skipped）；`catchUp: "none"|"latest"`；`quiet`（成功不唤醒父会话）；`sessionOnly`；`DEFAULT_MAX_PENDING=20`（:39）/`MAX_HISTORY=100`（:40）/`STALE_LAUNCH_CLAIM_MS=5min`（:41）；`dueReason: "timer"|"run-due"|"manual"`——**到期工作由外部 launcher 调 `run-due` 触发，无需常驻 daemon**。→ heartflow 落点：`hf jobs run-due` 子命令 + 启动时调用一次即获得定时能力；时区是缺口——heartflow 无 Temporal 等价物，先支持本地时区 + UTC（诚实记录：IANA 全量需引 chrono-tz 或自写，属依赖评估项）。
7. **外部 job provider 协议（`src/api/external-job-provider.ts`）**：五操作 `start/followUp/status/result/reattach`（:12/:50-57），把「job」抽象成**可指向外部系统**的句柄（`providerJobId` + `handleUrl` + `blockingJobId`）；校验极严——未知字段拒绝、NUL 拒绝、长度闸门、registry 版本不一致即抛（:98-178）。→ heartflow 落点：未来 bash 长任务、MCP 后台任务、远程 CI 的统一 `JobHandle` trait；§4 表格的 pi-job-listener 条目是它的更简单前身（会话外存活 + adopt 旧 pid）。
8. **排空与容量**：见上节 auto-drain 与 active-async-capacity，job 与多子代理共用同一套治理。

**standalone 纪律（`docs/standalone-background.md`，方法论）**：checksum-pinned 发布物 + 18 模式生命周期矩阵（隔离 namespace 逐模式跑）+ **「结果文件落盘 ≠ 退出证明」——必须观察到进程关闭、验证 PID 已死才收尾**（:34-36）。→ heartflow 对应「线下测试后必须真机验证」：job 的测试不能只断言状态文件，要断言进程真的没了。

**明确不做**：常驻 daemon（run-due 外部触发即可）、分布式编排、workflow DAG（pi 的 scripted workflow 是另一层，记录不搬）。

#### 设计规格：heartflow 队列三件套（排队 / 引导直接发送 / 队列编辑）

**需求回溯（`openmemory.md.bak`，用户原话）**：L226「队列模式,是在运行是发送新聊天,排在队列,等任务完成进行.还有借鉴qoder,引导功能:结合现在的消息,总结之前工作,明确后续任务后发送给ai」；L428「队列(多个队列也要支持和兼容.还有类似qoder的引导机制,但是默认是等上个任务完成,开启后一个)和多窗口会话」；L180「队列模式,当前工作时切换另一个section」。UI 计划侧：L445（T5 回合内输入与多队列——drain 要区分「注入当前回合」与「作为下一个任务开启」）、L446（T6 引导 overlay = 可编辑确认的两栏视图）。

**现状（代码实证，2026-10-21 重新核实）**：

- `FollowUpQueue`（`crates/cli/src/core.rs:19-95`）是**单 FIFO、上限 32**（:26），整队合并成**一条**注入（`merge_injection`，:101-107，`[queued follow-ups, oldest first]` 头）；`cancel_last` 只能撤最近一条（:81-83）。
- `HeartModel`（:116-160）= running 旗 + queue；注释自陈「队列只在回合运行时填充」。
- REPL：运行时入队（`crates/cli/src/main.rs:889-892`，满则提示 `/queue`）；回合边界 `deliver_queued_injection`（:947-976）把整队作为**一个新回合**递送，失败**整队**重排队。
- TUI：另有空闲输入暂存队列（`crates/cli/src/tui.rs:1825`）；回合内 submit 进 `app.model` 队列，`run_one_turn` 在回合边界推送合并注入（:2057 注释）；live turn 守卫（:1889-1891）——回合期间循环被 `run_one_turn` 内联 await 停住。
- Hermes 任务环（`crates/cli/src/plan.rs:249-346`）：串行 for + 每任务 `reset_for_task` 新鲜上下文 + 确定性 verify（:311，turn ok + 0 tool errors + ledger 空）。`.bak:438` 原话：任务环与队列「默认等上一个完成再开下一个」是**同一件事的两面**。

**借鉴 pi steering（源码实证，`control-channel.ts` + `steering.ts`）——递送语义必须一等地步**：

| pi 机制（行号） | heartflow 现状 | 落点 |
|---|---|---|
| `SteerDeliveryMode = "steer" \| "follow_up" \| "auto"`（control-channel.ts:64） | 只有一种语义（合并为下一条） | `DeliveryMode` 进队列项 |
| steer = 注入当前回合；follow_up = 排队为下一回合（revival briefs）；auto = runner 按忙闲定（:276-315 / :374-379） | 「注入当前回合」做不到（在飞回合被 await 停住） | 默认 FollowUp；Steer 挂前置（见 P-D） |
| 投递状态机 `routed/queued/scheduled → delivered/late/failed/recovered` + 六计数 + recent 20 保留（steering.ts:77-81/:56-74/:19） | 进队列后**看不见命运**（静默合并） | 队列项状态 + `/queue` 观测面 |
| 「child completed before consuming steering」诚实命名（:35-39） | 回合先结束 = 静默丢失语义 | 递送失败按**条目**重排 + 明示 |
| 预算结转（剩余 timeout/tool budget 带到替换 run，:217-241） | 无 | 恢复/续跑时结转 |
| FIFO 文本匹配认领（等文本的已接受 steer 认领最旧条目，:27-32） | 无 | 引导草稿回执核对 |

**数据结构（设计，未实现）**：

```rust
/// 递送语义（pi SteerDeliveryMode 同构）。
pub enum DeliveryMode {
    /// 注入当前回合——需要「在飞回合可被事件循环够到」前置，默认关闭
    Steer,
    /// 作为下一个任务开启（= 现行 drain_injection 的逐条精确版）
    FollowUp,
    /// 运行时按工人忙闲决定（默认）
    Auto,
}

pub enum QueueSource { User, Guide, Mission, Subagent }

pub struct QueueEntry {
    id: u64,
    text: String,
    mode: DeliveryMode,
    source: QueueSource,
    state: QueueEntryState,   // Pending | Delivered | Withdrawn | Superseded
}

/// 多队列 = 每 section 一条主队列 + 命名泳道（qoder 式「引导 lane」）。
pub struct QueueSet {
    lanes: BTreeMap<String, VecDeque<QueueEntry>>,
    next_id: u64,
}
```

**决策点（D 编号，待拍板）**：

- **D2.1 多队列形态**：per-section 主队列 + 命名 lane（.bak L428「多个队列也要支持和兼容」），还是全局单队 + 每项带目标 section？倾向前者——多 section（`tui.rs:1103` `MAX_SECTIONS=9`）天然对齐，「每 section 自有队列」即多队列的最小实现，且 L180「当前工作时切换另一个section」要求队列归属可视。
- **D2.2 合并 vs 逐条**：现行 `merge_injection` 整队并一条；pi 是逐条 steer（每条独立状态与收据）。**建议默认逐条**——逐条才能支撑队列编辑与状态可见；合并降级为 opt-in（`/queue merge`），它是模型上下文优化不是语义。
- **D2.3 默认语义**：确认 `.bak:428` 已写明的「默认是等上个任务完成,开启后一个」= `FollowUp` 默认；`Steer` 仅在前置落地后经 `Auto` 可用。
- **D2.4 队列编辑面**：withdraw（`cancel_last` 扩成任意条目）+ edit（取出回输入框回炉）+ reorder（上下移）+ 改派（换 lane/section）。REPL 侧 `/queue` 家族（list/edit/withdraw/merge/send-now）；TUI 侧键位落在 editor + reducer（.bak L655/L704-705 的落点映射仍有效）。
- **D2.5 引导直接发送**：`/guide <TASK>` 三段草稿（`build_guide`，core.rs:175-190，零 token 已就绪）→ **可编辑确认**（.bak T6 两栏视图）→ 确认后「直接发送」= 按所选 mode 入队或立即开跑，绕过暂存。qoder 式「结合现在的消息,总结之前工作,明确后续任务」正是 work_log/state/task 三段的现成实现。
- **D2.6 进度行**：.bak L226「对话栏上留一行显示大进度,但是不要扣减他的进程」= 队列/任务环进状态栏一行，不干扰主 transcript（与 §5 pi-footer 条目合流）。

**推进相**：

- **P-A 多队列数据结构**（core.rs 纯状态、离线可测：lane/entry/mode/source/state + 不变量「条目不丢、withdraw 可还原、递送后状态必终态化」）——零 UI 依赖，先行。
- **P-B REPL 逐条递送**：`deliver_queued_injection` 改逐条 + 失败按条目重排（不再整队）；`/queue` 家族命令。
- **P-C TUI 三件套**：回合内输入路由补 mode 与计数显示 + 队列编辑键位 + 引导 overlay（T6）。
- **P-D Steer 模式（注入在飞回合）**：**前置 = 在飞回合必须能被事件循环够到**——`run_one_turn` 内联 await + live turn 守卫（`tui.rs:1889-1935`）是根因；与 P2 并发模型、§4 kimi 状态机 ReAct、§7.2 优雅停机同源，排在其后。
- **P-E 统一语义**：与 Hermes 任务环合流（.bak L447 T7：任务环进度渲染 + 与多队列统一）；队列项可升级为 §1 job（跨会话存活 + 调度）——**「提交后不必原地等」从队列跃迁为 job 的点**。

**明确不做**：强插打断当前回合（pi 的 steer 也是 runner 在安全点消费，不是抢断 LLM 调用；heartflow 的 abort 边界问题见 §4 状态机条目）；跨机器队列同步；合并为默认（D2.2）。

**落地状态（2026-10-21，P-A/P-B/job MVP 已上线）**：

- **队列三件套（REPL 侧，TUI 的 P-C 另行）**：`FollowUpQueue` 升级为逐条 entry 队列——每条带 id/来源（user/guide/subagent）/状态，逐条递送（D2.2 默认），失败按条目重排队首；终态台账（recent 20，pi steering recent-20）保证「条目不丢、递送必终态化」（测试钉死不变量）。`/queue` 家族：send（手动排队）/edit/remove/move（D2.4 编辑面）/merge（opt-in）/pop/clear。**引导直接发送（D2.5）**：`/guide <task>` 默认把三段草稿**立即作为下一回合发送**，`/guide draft` 保留旧打印流，`/guide queue` 入队。
- **pi job MVP（`runtime::jobs`）**：`JobRegistry` + `JobRunner` trait（执行与治理解耦，离线可脚本化测试）；状态集取上游 async-run 集与 agent 集**交集子集** `queued/running/complete/failed/stopped`（当日网络核验过两集并存）；并发槽位（默认 3）+ 积压上限（默认 20，满则拒绝）；磁盘 `status.json` + `events.jsonl` 追加流（写失败计数不阻断）；进程死亡对账（启动时 stale queued/running → stopped）；**终态附注纪律**（stopped/failed 的 note 明示「任务未完成」，防监工把截断当成功）；**reason 三分法**（Progress 不唤醒监工，Result/失败经队列注入成为下一回合）。
- **job 墙钟超时（2026-10-21 调研批次补全，§8 业绩标准 #1）**：`DEFAULT_JOB_WALL_TIMEOUT`（30 分钟，对齐 counterpoint 的「30 分钟硬顶在启动时刻武装」与 codexmon WallSec 层）；`HEARTFLOW_JOB_TIMEOUT_SECS` 覆盖（`0` 关闭）；看门狗线程在 `Queued→Running` 翻转时武装（排队等待不计费）；`terminalize` 幂等化——**首个终态裁决获胜**，超时 Stopped 不可被协作 runner 稍后 unwind 出的 Ok/Err 覆写为 Complete/Stopped（测试钉死）；超时附注带 "wall-clock timeout … NOT finished"。
- **监工-工人 MVP**：监工 = 主 REPL 会话；工人 = `/jobs spawn` 的隔离会话（独立 Session/client/权限面），默认 **read-only**（`--write` opt-in workspace-write，full 永不下发）；工人无 spawn 面（深度=1 结构护栏）；协作式 stop（在飞调用不中断，结果丢弃 + 附注）。
- **mission 账本（2026-10-22 批次，§1/§4 P-A 落地）**：`runtime::mission`（`MissionLedger`）——四态 `Active/Paused/Blocked/Complete`（kimi `GoalStatus`）+ 三轴预算（token/turn/wall_ms，kimi `GoalBudgetLimits`）+ 判据五型（`CommandSucceeds`/`FileMatches` 机械型完成时**当场重验**，`HumanApproved`/`NoDiagnostics` 须显式 approve 收据，`FreeText` 唯一弱证据型）；**D1.1 反过早完成/反过早放弃是类型错误不是提示词**——complete 全判据过验才放行（弱证据-only 拒绝 `WeakOnly`）、blocked 需连续 3 次声明且 productive turn 清零连击；**D1.2 预算不杀**——≥90% 提醒一次、耗尽打标停提醒不关 mission；落盘 per-mission `state.json`（temp+rename 原子写 + 256KiB 拒写不截断 + 失败计数）+ receipts（上限 50）+ `events.jsonl`；锁污染一律 `PoisonError::into_inner` 恢复（本仓纪律，棘轮零 debt）。REPL `/mission` 家族 + doctor 磁盘级统计段。诚实边界：~~turn 手动记账（自动注入前置 P2）~~（2026-10-23 已补：`turn_reminder` 每回合系统提示注入 + `auto_record_turn` 单活跃自动记账，见 §11.3）、nodiag 暂人工批准（rust-analyzer 集成属另一量级）；落盘已并入 §4 跨进程文件锁。
- **scheduled-runs（2026-10-22 批次，§1 pi-job #6 落地）**：`runtime::schedule`（`ScheduleStore`）——`once`/`interval` 两触发型（pi 九动作的 MVP 子集）、**overlap=skip 唯一重叠语义（skip 记入历史不静默吞）**、`catchUp none|latest`（none 错过即诚实记 skipped-consumed）、`--quiet` 成功不唤醒监工、history 上限 100；`run_due` **先预订 `last_run_ms` 再派发**（调用方崩溃也不无限重 fire）+ `record_spawn_refused`（积压满诚实记 failed，interval 下周期重试）；REPL 三个 drain 时机（启动/回合边界/`/schedule run-due`）把到期 schedule 派为**普通 read-only 工人 job**——调度零新增执行机制；job 终态经链接表对账回写 schedule 历史（「结果落盘 ≠ 退出证明」）；落盘单 `schedules.json`（原子写 + 256KiB + 损坏不崩溃）。诚实边界：once 只支持相对/epoch 毫秒、calendar 不可表达。**chrono-tz 依赖评估（2026-10-22，结论：可行、缓做）**：本地 `HH:MM`/IANA 触发需要「本地时区名 + 规则库」两件——`iana-time-zone`（极小，取本机 IANA 名）+ `chrono-tz`（内嵌全量 IANA 数据库，编译期 +10s 级、二进制 +~1MiB）；本仓无 chrono，引它即连 chrono 一并进树。DST 边界（不存在的时间、重复时间）是 chrono-tz 的成熟处理面，自研 TZif 解析不划算。裁决：epoch-ms + 相对偏移已覆盖调度自动化场景，等真实本地定时需求出现再引，避免为不存在的功能付编译期税。
- **队列命名泳道（2026-10-22 批次，D2.1 数据结构半边）**：`QueueEntry.lane` 标签 + `send_in_lane`/`lane_names`/`items_in_lane`；REPL `/queue send --lane <name>`、`/queue lane <name>`、列表 `@name` 标注。**纪律：泳道是观测与编辑维度，递送仍是全局到达序**——跨泳道轮转规则需要 TUI 侧（P-C）才有意义，离线拍脑袋定轮转属猜测。
**落地状态（2026-10-21 第二批网络核验，Qoder 官方文档对照）**：Qoder 官方「排队 vs 插话」二分（docs.qoder.com conversation-input）与本仓 `FollowUp` vs `Steer`（P-D）**语义同构**——插话「在安全执行边界交给 Agent，不直接停止当前执行」正是本仓「明确不做强插打断」的官方版；排队消息管理面「插话 / 撤回到输入框编辑 / 移除 / 多条重排」= `/queue send/remove/move/edit` 已覆盖；「设置 → 运行中发送方式」= D2.3 默认 FollowUp；composer 在「压缩中 / 有待处理请求」时提示不支持插话 → TUI P-C 待做项。qoder 式「引导 = 结合当前消息、总结之前工作、明确后续任务后发送」= `/guide` 三段草稿 + 默认直接发送，已实现。生态侧：ACP `_session/steering` 扩展（Claude/Codex 已支持，agent-shell 0.78 的 RET=排队 / M-RET=插话）→ 若将来做 ACP server 可对齐；灵码（Qoder CN）的「消息排队 + 全自动执行模式带终端命令禁止名单」中，禁止名单与既有 `is_dangerous_command` 分级确认同族。

- **待做**：~~P-C（TUI 队列编辑键位 + 引导 overlay——本仓铁律：TUI 派发不盲改，需真机冒烟）~~ **已落地（2026-10-24，§11.1）**：队列编辑面板（Ctrl+Q：编辑/撤条/重排/改派）+ guide overlay 两栏可编辑（T6）+ 状态栏 mode 分流计数；REPL 补 `/queue relane`。~~per-section 泳道递送轮转（D2.1 的 TUI 半边）~~ **已落地（2026-10-24，§11.4）**：section 即泳道、跨 section 公平轮转 + TUI 默认逐条递送（D2.2 补全）+ 回合事件按 section 路由、回合中导航解禁。mission 回合自动记账与提醒注入 ~~（D1.3，前置 P2 事件循环）~~ **已落地（2026-10-23，§11.3）**。跨进程文件锁已落地（§4，2026-10-22 批次）。**P-D Steer 已落地（2026-10-23，§11.2）**：`DeliveryMode`（Steer/FollowUp/Auto，默认 FollowUp）+ runtime `SteerMailbox` 迭代边界注入 + TUI Ctrl+S 全链，未消费 steer 回收为 follow-up（条目不丢）。




#### 借鉴点子（ds4 + pi-subagents missions/schedules 深度研读，待落地 §1/§4）

**ds4（`AGENT.md`，antirez）四条工程纪律直接对应「大项目持续运行」**：

1. **正确性先于速度**：「Preserve correctness before speed. Do not keep a faster path with unexplained attention/KV cache/logits drift」（:13）。→ heartflow 铁律：任何「更快路径」若行为有未解释漂移，一律不保留；对应本仓「安全降级 vs 结果变错」判据。
2. **长会话磁盘检查点**：「Make long local agent sessions practical through live KV reuse and disk KV checkpoints」（:14）。→ heartflow 应把长项目的上下文/会话状态做磁盘检查点，使超长会话跨重启/压缩存活（与 §1 mission ledger 同源）。
3. **单写者实例锁**：「Do not run multiple huge model processes concurrently. The instance lock is intentional」（:29）。→ 对应 P2 并发模型「单写者 World」——共享资源用一把有意保留的锁，而非并发。
4. **跨后端回归隔离 + 变更测试矩阵**：「SSD streaming/CUDA/distributed/Metal 互不影响」（:10）；「每主变更必验 Metal/SSD/分布式/CUDA 四路径，CUDA 需向用户要机器真测」（:51-56）。→ 对应本仓「分层边界不可破」+「线下测试后必须真机验证」；跨平台路径必须有真实机验证闭环。
5. **压缩策略（ds4 `misc/COMPACT.md`，直接对照本仓 `compact.rs`）**：
   - **双触发**：软触发 = 当前 transcript ≥ 85% 上下文 或 剩余 ≤8192 token（小 ctx 时阈值封顶为 1/4 ctx，:8-12）；硬触发 = tool result 塞不进时立即压缩并**只重试 append 一次**（:13-14）。→ heartflow `compact.rs` 当前只有「按条数切」的单一触发，缺剩余 token 软触发与「塞不下即压缩重试一次」的硬触发；
   - **重建公式**（:18-32）：用 live session 让模型产出「截至 `BOTTOM` 的 durable task-state 摘要」→ 回滚到 BOTTOM（摘要请求不进用户可见会话）→ 取最近 **verbatim tail**（≤10% ctx、封顶 50k token、对齐 `<｜User｜>` 边界）→ 重建 = system + 摘要 + tail。→ heartflow 当前是「丢弃旧历史」式，应改为「摘要 + 保留近期原文尾」式，最活跃的工作区保持原样采样；
   - **摘要契约**（:38-56）：只保留 durable task state（目标/约束、已读/改文件、已跑命令与关键结果、决策/被拒方案/已知 bug、下一步）；**不编造事实**、可重载大体积数据只记 path/range 供工具再取；摘要提示词明令「总结后停手、不继续用户任务」（:53-56）。→ 直接可抄作 heartflow 的 compact prompt 规范；
   - **硬控制边界**（:58-61）：`</think>` 与 DSML 视作硬边界，压缩时绝不执行工具、绝不把标记写进重建态。→ 对应本仓「流式两路径不按 delta 重解析」的同类护栏；
   - **UI**（:63-69）：显示高强度 `COMPACTING` 标记、流式展示摘要、再显示重建进度。→ heartflow 压缩目前静默，需显式状态标记。
6. **live continuation / 磁盘 KV 检查点（ds4 `misc/RESPONSE_API.md` + `misc/ANTHROPIC_LIVE_CONTINUATION.md`）**：
   - 核心判据：「采样得到的 KV 态是 ds4 最忠实的状态」（`ANTHROPIC_LIVE_CONTINUATION.md:7`）；工具调用由 `tool_use_id` 绑定到 live KV 前沿，续跑只 append 后缀、不重建整上下文；
   - **磁盘检查点按可见 transcript 为 key 还原隐藏 KV**（`RESPONSE_API.md:246-250,305-324`）：跨客户端/会话切换、进程重启后从 `key=responses-visible` 恢复，只补 prefill 新后缀（:355-373 重启恢复实测）。→ heartflow 作为客户端，对应「会话状态做磁盘检查点跨重启/压缩存活」（与 §1 mission ledger 同源）；
   - **拒绝孤儿 tool id 即 400**（:271-272,399-406）：未知 `call_id` 且无同请求内 replay 的先前调用 → 明确 400 要求重放完整历史，绝不冷 prefill 一个裸 tool result。→ 直接对应本仓 `compact.rs` 已知关联债（孤儿 `tool_result` 不剔除，:109）；ds4 的「先查 live 绑定、无则 400、不盲目修复」是正确范式；
   - **反模式**（:70-71）：「不要加 RAM 快照缓存去掩盖 live-continuation 不匹配」——不匹配的根因是协议已用 id 绑定前沿，不是缺回退检查点。→ heartflow 不要为掩盖压缩/续跑不一致而堆内存缓存。
7. **per-provider compat 矩阵（ds4 `docs/CLIENTS.md`）**：Pi 客户端配置里的 `compat` 块（`supportsStore` / `supportsDeveloperRole` / `supportsReasoningEffort` / `thinkingFormat` / `requiresReasoningContentOnAssistantMessages` / `maxTokensField` 等，:27-35）把「各 provider 能力差异」显式成能力标志位。→ heartflow `crates/provider` 已桥 Anthropic/OpenAI Chat/Responses，可同样抽一层 `Capability` 标志矩阵，避免在每个请求构造处打 `if provider == x` 补丁（与 §5 工具面能力判断同源）。**kimi-code 的 `@moonshot-ai/kosong`（源码实证，`packages/kosong`，自述 "LLM abstraction layer"，直接依赖 `@anthropic-ai/sdk` + `openai` SDK）是这层的现成参照实现**——heartflow `api`/`provider` 收口多协议客户端时可对照其抽象边界与 per-model `protocol` 选择（`kosong/src/catalog.ts`）。**§7 deepseek-recipe 同族**：它按请求的 `model` 名解析模型版本选 prompt 编码（`ConversionOptions::with_model_alias` 注册别名），且 V4 不收图片就在转换期替换为 `[Unsupported Image]`——「能力降级在转换层显式完成」正是 compat 矩阵的落地形态。
8. **发布前 QA 纪律（ds4 `QA_BEFORE_RELEASES.md`，145KB 发布 QA 清单 + `RESPONSE_API.md` 每设计附 QA Checklist/QA Log）**：每个协议/行为改动都带「单元/集成/回归」三档检查 + 真实客户端（Codex/Claude Code/Pi/opencode）实测 trace。→ 对应本仓「分层边界不可破」+「线下测试后必须真机验证」；建议把发布 QA 清单落成仓库内可勾选文档（与 P2 并发模型验证同源）。

**pi-subagents `docs/missions.md`（耐久任务账本，待落地 §1/§4）**：

- **durable `state.get/set`**：每 mission 一个 `state.json`，文件锁 + 原子写 + 256 KiB 上限（:24）——跨回合/跨重启的持久小状态，worker 与监工共享；
- **goal mission + token 预算 + needs-attention**：`goal:true` 带 `budget.tokens`，idle 时每回合末发「剩余预算 + 下一就绪动作」通知；到预算转 `budget-exhausted`、停通知但不关 mission（:42-64）——这正是「大项目持续运行」的驱动器：监工用预算驱动，不自己决策启动；
- **schedule.run-due 外部启动（无需常驻 daemon）**：定时任务由外部 launcher 调 `schedule.run-due` 触发到期工作，pi-subagents 本身不必是守护进程（:158）；`quiet` 模式（成功不唤醒父会话，:126-157）、`overlap=skip`、保留上限 200 条（:142-162）。→ heartflow 的「job-listener / 维持大项目」可同样不做常驻 daemon，而由 heartbeat 或外部定时器触发到期任务；
- **压缩/重启后从 ledger 恢复为第一动作**：`mission.list`/`mission.show` 先于一切（:74）——与 §1「会话继承重匹配」同源，都是「恢复优先于新动作」。

**已知关联债（2026-10-19 重新核实，已收窄）**：旧描述「`compact.rs:319` 按条数切 + `conversation.rs:245-323` 只 stub 不剔孤儿 `tool_result`」**部分过期**——孤儿防护已有两层：`compact.rs:329-331` 切割边界回退（尾部绝不以孤儿 `tool_result` 开头，测试 `compaction_never_orphans_a_tool_result_at_the_boundary` 在）+ `conversation.rs:372-410` `repair_tool_pairing` 每请求安全网（丢弃无匹配 `tool_use` 的 result，:549 与 `build_replay_messages` 组合应用于每个请求）。剩余债务 = ①按条数切导致保留尾无 token 预算、②无硬触发、③截断摘要信息损失、④续延句缺省略量声明。完整改造规格见下节，按本仓「先埋点观测，有证据再改」推进。

#### 设计规格：compaction 完整改造（ds4 双触发 + kimi-code recipe 收口，**部分落地 2026-10-21**）

**现状核实（代码实证）**：触发 = `should_compact_with_estimate`（`compact.rs:244-257`）单阈值（`context_window_tokens/2` 或绝对 `max_estimated_tokens` 默认 10k），带 `TokenCalibration`（:59-154）provider 上报 usage 仿射校正（451 turn 实测中位误差 62.4%→12.0%）；切割 = `compact_session_in_place:319` 按**消息条数**（`preserve_recent_messages` 默认 4）+ 边界回退；重建 = 续延 system 消息 + pinned + 保留尾（:354-362），摘要为**确定性截断**（`summarize_messages:379-404`，每消息 80→240 char 近因 ramp）非模型生成；续延句已有「continue from where it left off」+ 可选「preserved verbatim」+ 抑制追问（:275-294）。

**落实状态（2026-10-21 批次，188 runtime 测试全绿 / clippy `-D clippy::all` 干净 / panic 棘轮 debt=0）**：

- **Phase 0 埋点观测 ✅ 已落地**：`CompactEvent` 结构化事件 + JSON 落盘（`set_compact_stats_path`，路径 `RwLock<Option<PathBuf>>` 注入）+ `repair_tool_pairing` 丢弃 warn 带 `tool_use_id` + `hf doctor` compaction 统计段（`repair_dropped > 0` 提示证据门）。
- **Phase 1a 软触发口径（D4.1）✅ 已落地（配置门控）**：`CompactionConfig.soft_trigger: SoftTrigger`（`HalfWindow`（默认 = 现状）| `Ds4`：`calibrated ≥ 85% × window` 或 `remaining ≤ min(8192, window/4)`，按 ds4 原文 `misc/COMPACT.md:8-12` 实测更正——路线图早前写的 `max(8192, window/8)` 与原文不符）；env `HEARTFLOW_COMPACT_TRIGGER=ds4` 启用。默认关闭（回滚规格：新行为挂配置、默认 = 现状）。
- **Phase 1b 硬触发（D4.2）✅ 已落地（2026-10-24，配置门控；前置 cassette 已录，§11.5）**：落点经代码核实定在**错误路径**——provider 以「超上下文窗口」拒绝请求（`AgentEvent::Error` 文本）是会话装不下的唯一真值（估计会漂，400 不会；而软门在估计值上恒先于 100% 触发，预估式硬触发是死代码）。`is_context_overflow_error` 分类器按三方言稳定措辞匹配（OpenAI/DeepSeek「maximum context length」、Anthropic「prompt is too long」/`context_length_exceeded`、Responses「exceed context limit」，测试钉死正反例）；命中且 `hard_trigger` 开（env `HEARTFLOW_COMPACT_HARD_TRIGGER=1`）且窗口模式 → `compact_with(WindowFull)` + **重试该请求恰好一次**（`hard_retried` 每回合一次；第二次拒绝如实失败，毒会话不可能在此循环）；新触发档 `ThresholdKind::WindowFull` 进观测事件与统计轴（`window_full`，旧 stats 文件经 `unwrap_or(0)` 兼容）；重试经 `AgentEvent::Truncated` 明示「N older messages compacted, retrying once」。循环级测试：溢出→压缩→恰好一次重试且第二请求更短；重复溢出→真失败且恰好 2 次调用；未武装→立即失败 1 次调用。
- **Phase 2 尾部 token 预算（D4.3）✅ 已落地（配置门控）**：纯函数 `plan_compaction_cut(messages, config) -> CutPlan { keep_from, tail_tokens }`（条数下界 + token 上界，前移吞消息、成对吞 ad+result、绝不空尾、单条独超预算如实上报）；env `HEARTFLOW_COMPACT_TAIL_BUDGET` 启用，默认 0 = 现状。
- **Phase 3a 省略声明（D4.4）✅ 已落地**：`get_compact_continuation_message` 增 `dropped_token_estimate` 参数，续延句补「Roughly N estimated tokens of older conversation were dropped here during compaction.」（N = 被摘要区域启发式估算，明标 estimate；pinned 排除在外）。
- **Phase 3b 摘要模式（D4.5）✅ 已落地（2026-10-24，配置门控）**：`CompactionConfig.summary_mode: SummaryMode`（`Deterministic`（默认 = 现状，离线可复现——已录 cassette 夹具即此模式）/ `Model`，env `HEARTFLOW_COMPACT_SUMMARY=model`）。`Model` 路径：软门触发时先以 `SUMMARIZER_PROMPT`（ds4 durable-task-state 契约：目标约束/文件/命令与结果/决策与被拒/已知问题/下一步；不编造；大体积记 path/range；**总结后停手、绝不继续任务**）发一次边路请求摘要将丢弃区域（输入截 48K 字符、输出截 16K），摘要文本进续延消息并明标「model-generated from the dropped region」；**任何失败（流错误/空回复/无 stop）降级确定性摘要——压缩本身绝不因摘要器故障而失败**；边路事件有意不进 transcript（非回合输出）。事件吞噬 + 降级路径均有测试钉死（成功注入 / 失败降级两分支）。诚实边界：硬触发路径刻意不用 Model 摘要（恢复要快）；`/compact` 与回合后自动压缩仍走确定性路径（仅回合内软门走 Model）。
- **Phase 4 不变量测试 ✅ 已落地（并当场揪出一个真 bug）**：`compaction_pipeline_preserves_tool_pairing_for_random_well_formed_sessions`——200 例确定性 xorshift 随机良构会话（混合 tool_use 广告/结果、pinned 回合）经 compact + replay + repair 后断言三不变量（尾不孤立、result 必有前序 ad、ad 必有后继 result）。**由 property test 揪出并已修**：`/pin` 若落在带 `tool_use` 的 assistant 消息上，其 result 被摘要后线上会悬空 ad（provider 400）——修复 = pinned 广告拖行紧随的 result 一并 verbatim 存活（`pin_following` 逻辑 + 专项测试）。
- **回滚**：新行为全部挂 `CompactionConfig` 新字段（默认值 = 现状），`tail_budget_tokens` / `soft_trigger` / `hard_trigger` / `summary_mode` 可单独回退；触发口径只影响「何时压」，不影响 transcript 结构不变量。**至此 compaction 完整改造七相全部落地**（0/1a/1b/2/3a/3b/4）。

#### 借鉴点子（kimi-code memory 机制，待落地 §4/§5）

kimi-code 的 memory 是「事件溯源 + 折叠」范式，与 ds4 的「摘要+tail」compaction 互补，两条 compaction recipe 可对照取舍：

1. **事件溯源持久化 + fold/replay（源码实证，`agent/contextMemory/contextOps.ts` + `state/eventDispatcherService.ts` + `wire/journal.ts`）**：`contextMemory` 不直接存，而是对事件 `ContextAppendMessage` / `ContextClear` / `ContextApplyCompaction` 做 fold——`defineState('contextMemory', …)`（`contextOps.ts:79`）挂 `.replayable({ blobs: { dehydrate/rehydrate } })`（:80-89）、`.undoable({ onUndo → resetFold(slice(0, cut)) })`（:90-95）、`.on(…)` 事件折叠（:98-106）；dispatch 顺序 = **先同步 `commit` 折叠进内存态、再由 `IWireService` flush/落盘 durable 事件**（`eventDispatcherService.ts:302-305/:364/:478`），`restore()` 时 `wire.readRestorable()/readJournal()` 重放折叠再注入（:302-305）。→ heartflow 落点：会话/回合应按「事件日志 + fold」建模，使压缩/重启/子代理恢复 = **重放折叠**（与 §1 会话继承重匹配、§4 磁盘检查点同源）；heartflow 已有 `AgentEvent` 流（P1 异步化 + cassette 保真 AgentEvent 而非 wire），`IAgentJournal` 正是「AgentEvent 落盘成可重放单一权威」的现成范式；「先折叠后落盘」保证内存态永远是最新的折叠结果（per-agent 持久化 journal 的具体落盘路径在实现层，粘贴稿的 `wire.jsonl` 字面量未逐字复核）。
   - **会话分叉（`wire/journal.ts` 新增借鉴点）**：`IAgentJournal` 带 `switchBranch(input)` / `branches()` / `nextSeq()` / `settled()` + `AgentJournalRef{ tree, branch }`（:3-30）——git-like 的**对话分支 / 回退到某一 turn**。→ heartflow `store`/会话可借鉴「对话可 fork / 切分支」：undo 是回退，branch 是并行探索，二者互补（对应 §1 监工在多个方案间分叉试探）。
2. **compaction recipe（源码实证，`agent/contextMemory/compactionHandoff.ts`，对照 ds4 `misc/COMPACT.md` 与 `compact.rs`）**：消息形态已逐字核实——`[最老用户原话 head] + [中间省略声明 injection "Some of this conversation's user messages were omitted here during compaction: the messages above this note are the oldest user input, the messages below are the most recent, and roughly N tokens in between were dropped"（:142-153，omittedTokens 由 selection 统计）] + [最近用户原话 tail] + [压缩摘要 origin:compaction_summary（:138）] + [继续提醒 injection "Context compaction is complete — continue the work that was in progress when it began."（:162-168）]`；head/tail 的具体 token 预算数值在 selection 逻辑（粘贴稿称 head≤2000 / head+tail≤20000，未逐字复核）。→ **与 ds4 的分野**：ds4 = durable 摘要 + verbatim tail（只保尾部原文）；kimi = **头尾都保用户原话 + 中间明示省略了多少 token + 摘要 + 继续提醒**。两者都留 verbatim，但 kimi 多两条 heartflow 现缺的关键件：(a) **省略声明**把「丢了多少」显式告知模型，防模型以为没丢而答非所问；(b) **继续提醒**防压缩后 agent 误停。这两条直接可抄进 `compact.rs`（连同 ds4 的「总结后停手」「硬触发」一起，构成完整改造规格——已落为 §4「设计规格：compaction 完整改造」）。
3. **undoable fold（`contextOps.ts:98-107` 的 `.undoable({ onUndo })`）**：会话态 undo = 计算 `computeUndoCut` + `resetFold` 回退到切点，是 fold 的逆操作而非删除文件。→ heartflow 会话无 undo；与 easy-llm-cli checkpointing `/restore` 互补——**undo 是「对话态回退」，`/restore` 是「文件态回退」**，二者合为完整回滚。
4. **blobs 脱水/再水化（`.replayable({ blobs: { dehydrate/rehydrate } })`）**：大 payload 脱水成 blob、按需 rehydrate，不常驻 context。→ 对应 ds4「可重载大体积数据只记 path/range」与 §5 上下文预算：工具结果/附件的大体量内容应脱水、注入前按需还原。
5. **单轮 loop 内「看见」已发生事件**：loop 中状态即全部已折叠事件的结果（`foldAppendMessage`/`foldLoopEvent`），dispatch 同步折叠 + `drainQueue`。→ heartflow 对应记忆既有约束「在飞回合必须能被事件循环够到」（`run_one_turn` 内联 await 是根因）；P2 并发模型应保证事件可见性，勿重蹈覆辙。

#### 借鉴点子（easy-llm-cli / Gemini-CLI 派生 深度研读，待落地 §3/§4/§5/§6）

本地副本 `.workbuddy/easy-llm-cli`（即 Gemini CLI 派生，架构见 `docs/architecture.md`：CLI 前端包 + Core 后端包 + `packages/core/src/tools/` 工具模块，与 heartflow `cli`→`provider/runtime/api`→`tools` 同构）。可借鉴点按落点分：

**§4 持久性 / 可观测性 / 安全**：

1. **Checkpointing（变更前 shadow-git 快照 + `/restore`，`docs/checkpointing.md`）**：批准任何改文件系统工具（write/edit/replace）前，自动在 `~/.gemini/history/<project_hash>` 的**独立 shadow git 仓库**提交项目完整状态（不碰用户自身 git），同时存对话历史与该次 tool call；`/restore` 一键把文件 + 对话 + 原 tool call 全回退，并重提该 tool call 让你重跑/改/弃（:1-19）。→ 这是 heartflow 缺的「安全实验回滚」原语，直接对应 §6 编辑后反馈的「改了能撤」；落点：在 `tools` 写类工具执行前挂 shadow-git 快照，`hf` 加 `/restore`。优先级高——比 §6 的事后诊断更底层。
2. **OTEL 可观测性（`docs/telemetry.md`）**：基于 OpenTelemetry 标准，配置优先级 `flag > env > workspace settings > user settings > default`（:13-34，与 heartflow 既有配置优先级同构）；所有 log/metric 带公共 `sessionId`（:132）；log 含 `config`/`user_prompt`/`tool_call`(function_name/args/duration_ms/success/decision/error)/`api_request`/`api_error`/`api_response`(含 input/output/thought/cache/tool token 细分，:138-192)；metric 含 `session.count`/`tool.call.count`/`tool.call.latency`/`api.request.count`/`api.request.latency`/`token.usage`(input/output/thought/cache/tool)/`file.operation.count`（:196-232）。→ heartflow 当前只有 stderr tracing，无结构化遥测；大项目持续运行（§4 目标）必须有 trace/metric 才能定位「哪一回合卡住/哪个工具慢/哪个 provider 烧钱」，建议引入 OTEL，先本地 `:4317` + Jaeger（`npm run telemetry -- --target=local` 模式）。
3. **扩展系统 + 命令级工具排除（`docs/extension.md`）**：`<workspace>/.gemini/extensions` 与 `<home>/.gemini/extensions` 两处加载，`gemini-extension.json` 声明 `mcpServers`/`contextFileName`/`excludeTools`，同名时 workspace 优先（:7-42）；`excludeTools` 支持**命令级**限制，如 `"excludeTools": ["run_shell_command(rm -rf)"]` 只禁 `rm -rf` 不ban 整个 shell（:40）。→ heartflow §5 工具面可借鉴：`excludeTools` 的「工具(子命令)」粒度比整工具开/关更细，是更安全的默认护栏；扩展的 workspace>user 合并语义与 heartflow 配置合并同源。
4. **沙箱 + Seatbelt 档位（`docs/sandbox.md`）**：macOS Seatbelt（`sandbox-exec`）四档 `permissive-open`(默认,限外写/放行网络)/`permissive-closed`(限外写/无网络)/`permissive-proxied`(限外写/走代理)/`restrictive-closed`(最严)；容器 Docker/Podman；Linux UID/GID 映射；启用优先级 `flag(-s)` > `env(GEMINI_SANDBOX)` > `settings.json`(,62-86)。→ heartflow §6/§4 安全：shell/写类工具可加 Seatbelt 默认 `permissive-open` 隔离，挡住误删系统文件；档位语义与「按目标分流」（§3）正交。

5. **行为控制方法论（ds4 `dir-steering/` + `ds4_engram.c`，推理引擎层，heartflow 作为客户端暂不可直接套用，仅记录方法论）**：`dir-steering` 用 paired target/control prompt 捕获每 transformer 层激活、取 `target−control` 平均归一化成 per-layer 方向向量，运行时做低秩激活编辑（不微调）来控制风格/话题/「简洁↔详尽」（README 验证：同 prompt 在 scale −1/0/2 下 67/136/140 词，:115-152）；`ds4_engram` 是 n-gram token 哈希的 KV 检索增强（header 含压缩词表/分块磁盘读/384KiB 有界临时内存）。→ heartflow 靠系统提示词控风格而非激活编辑，但「paired-prompt → 可提取可控方向」的方法论可启发**系统提示词的风格变体设计**（如抽取「简洁/严谨/详尽」方向做成可切换 prompt 变体）；engram 的「有界内存 + 分块磁盘读 + 不整表分配」是长上下文外存检索的工程范式，与 §4 磁盘检查点同源。

**§3 代理（已在 §3 末补沙箱出口代理正交说明）**、**§5 工具/上下文面（见下节）**、**§6 编辑后反馈（checkpointing 的 `/restore` 已在上文 §4 列）** 不重复。


