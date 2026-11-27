# 路线图活动节原文存档（2026-11-27 拆分）

源文件 docs/src/roadmap.md，内容为主文件改写前的三节正文：§1 现状与设想（原 27-46 行）、§4 现状正文（原 226-255 行）、§6 编辑后反馈全文（原 329-341 行），逐字搬运、未删减。
主文件把这些节的落地状态提炼进状态总览；本文件保留其代码实证与设计判据原文，供回溯。研究素材见 roadmap-research-archive.md。

---

### 1. 双 Agent 架构：监工 / 工人

**现状（代码实证）**：全仓 grep 无 `subagent` / `supervisor` / `delegate` 任何概念，工具面是单会话单循环（`crates/tools/src/lib.rs:137` 固定注册 + `execute_tool` 分发）。这是绿地设计。交互面已有单 FIFO 跟随队列（`crates/cli/src/core.rs:19`）与 Hermes 任务环（`crates/cli/src/plan.rs:249`），但**无 job 系统、无多子代理 spawn 面**——本节末尾三节（多子代理 / pi 的 job / 队列三件套）分别补齐。

**设想**：监工全权负责项目——项目方向、搜索文档、清理信息、得出 API、可行性判断、工程管理、取舍；**默认等候，收到工人消息才工作**。工人持有上下文隔离的子会话，遇决策点才上报。

**与 pi-subagents（nicobailon，本地副本 `archive/pi-research/pi-subagents`）监管协议的对应关系**：

| 维度 | pi-subagents 既有设计 | heartflow 落点判断 |
|---|---|---|
| 唤醒 | `parent-wake.ts`：父会话 idle 才触发 turn（`PARENT_WAKE_TEXT`），busy 时只 append 不启动；10s pending 上限，用户 abort 后挂起 | 同构：监工循环 = 现有 agent loop + 一条「消息到达才唤醒」的门 |
| 上报 | `contact_supervisor` 三 reason：`need_decision` / `interview_request` / `progress_update`（`native-supervisor-channel.ts:102`） | 照单全收，三 reason 就是最小充分集 |
| 通道 | 文件邮箱：`requests/` + `replies/` 目录，per (runId, agent, childIndex)；64 KiB 消息上限；500ms 轮询 + 5s 安全轮询；原子写 JSON 0600 | heartflow 是 Rust 单体：进程内 `mpsc` 优先，跨进程（bash 长任务）才需要文件邮箱 |
| 角色 | scout / researcher / evidence-auditor / worker / reviewer / oracle / delegate | 工人 = worker + scout 合并；监工 = reviewer + oracle 合一，但**允许不同模型**（pi 的监工就是父会话本身，同模型） |
| 上下文隔离 | 子会话独立 context；`subagents_enable` 懒加载保护 prompt cache | 天然成立；注意 heartflow 的 compact 现状（见 §4） |
| 预算与护栏 | `maxSubagentSpawnsPerRun` 默认 64；递归护栏；watchdog 对抗审查 | 必须自带 spawn 计数与深度上限，否则监工-工人互派会指数爆炸 |
| 耐久记录 | missions：durable record + delivery receipts + goal mission（token 预算 + needs-attention 通知）；**纪律：扩展永不自行启动或重规划 goal 工作** | 监工「全权负责项目」= mission owner；「不自行启动」这条纪律直接继承——监工只在收到消息或用户输入时行动 |

**不同点（不要照抄）**：pi 是 TS 扩展 + 独立 runner 进程，heartflow 应在 `runtime` 层加「子会话 + 消息总线」，工人可以是同进程 agent loop 实例（快、可流式）或子进程（隔离、抗崩溃），由任务类型决定。**明确不做**：不做通用多 agent 平台、不做跨机器编排。



### 4. 工程稳定性与持久性（大项目持续运行）

**部分落地（2026-10-22 批次：停机安全 + 长期运行）**：
- **队列耐久化**：pending + 终态台账同步落盘 `sessions/queue.json`（原子写、每次变更即写）；恢复时 `next_id` 从条目重建、limit 钳 1..=4096、pending 超限诚实截断保最老；**投递中途崩溃 = 重投（at-least-once）**，绝不 at-most-once 丢失；损坏降级空队 + 明示 + doctor 告警，绝不拒绝启动。混沌测试钉死（roundtrip/损坏/防回退/重投/钳制/截断 6 条）。
- **退出即对账**：EOF/`/exit`/`/restart` 三路径统一收口 `JobRegistry::finalize_on_shutdown`——非终态 job 立即 Stopped + 「宿主退出，输出为部分」note 落盘，首个终态获胜不可被 late completion 覆写（测试钉死）；不必等下次启动 reconcile。
- **抗损坏台账闭环**：mission load/summarize 对非 UTF-8 state 文件从「静默跳过（永久不可见）」改为「计入 corrupted 台账」——混沌测试抓出的真缺陷；垃圾/截断/错类型/错形状/缺文件五类损坏全部跳过计数、健康邻存不受染、`next_id` 不回退、doctor 可见。
- **跨进程文件锁（2026-10-22 批次）**：`runtime::filelock`（`with_exclusive` + `lock_path`）——sidecar `<data>.lock` + OS 建议性锁（Windows `LockFileEx` / Unix `flock`，经 `fd-lock` 封装：本仓 `unsafe_code = forbid`，平台 unsafe 收在实战检验的依赖内，锁语义自持）。**为什么必须锁**：temp+rename 只保证单次写原子，两进程交错 `写 tmp → 截断 tmp → rename` 会把对方的字节 rename 成自己的名字；**为什么锁 sidecar**：rename 会替换数据文件本体，锁在旧文件对象上等于没锁。设计纪律：bounded 等待 5s（1ms→50ms 退避）超时**跳过写并计数**（绝不无锁裸写）、锁失败与写失败同入 `DISK_WRITE_FAILURES`（doctor 可见）、读者不取锁（rename 快照读本就原子，陈旧快照优于启动阻塞）、**同线程禁止嵌套**（内层无法区分自持与外占）。接入面：schedules/mission `state.json`/job `status.json`/queue.json 四处 persist + mission/job 两处 `events.jsonl` append；顺带把 job `status.json` 从裸 `fs::write` 升级为锁内 temp+rename（裸写崩溃留撕裂文件，破坏启动对账）。测试 7 条含**真跨进程互斥**（重执行测试二进制为持锁子进程，父进程 bounded 尝试必超时、子进程退出后内核释放锁可获取）与双线程 RMW 序列化（无锁必丢更新）。诚实边界：这只序列化写，不是多写者数据库——各进程内存仍是事实源，并发写世界仍是「最后落盘者胜」；真正的单写者 World 仍是 P2。**遗留记录**：~~job id 是进程本地序号，两进程共用 `JOBS_ROOT` 会逻辑互踩~~（2026-10-24 已修：job 目录 `job-<pid>-<id>` 命名空间 + `JobRecord.pid` + 对账三分法——自己的/遗留的照旧停；外来 pid **探活**（Windows `tasklist`/Unix `ps`，不确定视为活），活则不动（第二进程不再误停第一进程的在飞 job）、死则停并注「owning process N exited」；残留：pid 复用可致死主 job 滞留 running，pi 的 process-terminal proof 是后续答案）。
- **依赖治理：终端栈收敛 + dependabot 分支裁决（2026-10-22 批次）**：4 条 dependabot 分支按「最优工程取舍、依赖尽量最新」裁决——**采纳 2、结构化采纳 1、否决后超越 1**。① `actions/checkout v4.4.0→v7.0.1`（release.yml 三处钉 SHA，与 ci.yml/docs.yml 对齐）；② `jsonschema 0.57→0.59`（使用面仅 `validator_for`，编译即验证）；③ **ratatui 0.29→0.30.2 结构化迁移**：dependabot 机械 bump 实证是错的（lock 里 ratatui 0.29+0.30 双拷贝），正确路径 = tui-textarea 钉上游 main rev `0ce5d4b`（crates.io 0.7.0 仍钉 ratatui ^0.29；其 `no-backend` feature 弃掉自带 crossterm 0.28 模块）+ 自写 `editor::tui_input`（crossterm 0.29 KeyEvent → tui-textarea `Input`，逐行镜像上游语义含 Release 事件吞咽防 Windows 双写）+ `Backend::Error` 关联类型适配（0.30 新增；`CompanionTerminal` 收紧 `Error = io::Error`，测试新增 `IoTestBackend` 把 TestBackend 的 `Infallible` 抬升）。**成果：crossterm 双拷贝收敛为单 0.29（与 inquire 0.29 天然同源），比升级前少一个拷贝**；`unstable-rendered-line-info` 移居 ratatui-widgets（umbrella 不再转发，直连开启）。④ crossterm 单独 bump 0.28→0.29 的分支**否决**（ratatui 0.29 钉 0.28，单独升是错）。防再犯：dependabot.yml 对 ratatui/crossterm 加 ignore（解除条件 = tui-textarea 0.7.1 发布）。全树 `cargo update` 刻意不做（brotli 8→9 等无关 major 会破坏可归因性，另列任务）~~已执行（2026-10-24，9209aa8）~~。
- **soak 压缩水位（2026-10-24 落地，`cargo bench -p heartflow-runtime --bench soak`）**：400 回合（工具往返+回复各一次=800 请求）穿越真循环——小窗口使多次压缩与校准重拟合真实发生。三探测：每回合中位耗时 **0.14→0.17→0.15→0.16ms 无漂移**（3x 界内，算法性泄漏无）、保留 184 消息/72KiB（压缩设计生效）、全程零 panic。unsafe_code=forbid 排除分配器钩子，三探测（漂移/保留/结构）皆可移植。小时级真机 soak 仍属陪测面。
- **实验构想（2026-10-24，全部可真测、按长期收益排序，欢迎与用户陪测）**：① **夹具回放即基准**——criterion 片的热点输入直接用已录真实夹具（估计器/markdown/渲染缓存），合成数据会漂、真实形状不会，基准与回归网共用同一事实源；② **Steer 吸收延迟遥测**——Ctrl+S 时间戳 → 下一个请求携带该文本的时间差，聚合进 `hf doctor`（Steer 全链的第一性可测质量指标，若 p95 超 2 个工具步即暴露调度问题）；③ **自托管 dogfood 冒烟 ✅ 已完成（2026-10-24）**——`hf prompt` 读 `release-qa.md` 回答结构三问（节数/末节标题/未勾项数），**三问全对**（真机对照核验）：自托管实验成立，每轮发版前可跑；同时以实证关闭 brotli 残留（见 QA 清单）；④ **fuzzer 种子真实化**——reducer/queue fuzzer 的初始状态从真实会话 jsonl 播种（真实形状 > 合成分布，bug 在真实数据形状上聚集）。本地克隆仓库七批次的可采面均已挖掘入库（§1/§4/§7/§10），`.workbuddy/memory` 为用户工作日志（非外部仓库），`_study/breutil/edit` 为空——**外部研读面已采尽，下一阶段增量来自实验与真实使用**。
- **关节打磨战役（2026-10-24 开工）**：架构关节逐边核验——分层边界零违规（runtime 不触 provider/api、api 不触 runtime、外围 crate 无 cli 反向引用）、错误类型面同构（per-crate thiserror 枚举 + RuntimeError(message,hint) 收口）、持久化纪律 6/6 全走锁内 temp+rename（裸 fs::write 全在测试）、锁纪律三模式一致（前轮已验）。**最大量化缺口 = `# Errors` 文档段**：已发布 crate 公共 API 计 235 处缺失（provider 57 / store 53 / tools 44 / runtime 37 / commands 37 / mcp 7 / cli+proxy 0），pedantic 提示级。战役模式：逐 crate 全清（每段写**真实失败模式**，禁样板谎话——先读实现再写），mcp 已打样清零（7→0）。剩余按 crate 依序推进，优先 provider（对外公共面）。**进度（2026-10-24）**：mcp 7→0、tools 7→0、runtime 37→0、store 53→0（四路全清，子代理逐实现核实）；provider 57 子代理进行中；commands 经代理核验为**基线即零**（早期 per-crate 计数把 clippy 连带重放的 runtime 告警误记到 commands——其唯一导出函数返回 Option，lint 本就不覆盖）。**provider 清零后该战役即完成——2026-10-24 全战役收口**：工作区级计数归零（工作区复验同时揭穿基线虚高——早期 per-crate 计数把连带重放的依赖告警重复计入，真实清单 = mcp 7 + tools 7 + runtime 37 + store 16 + api 15 + provider 5 ≈ 87 段，全部以真实失败模式写就）。
剩余按 crate 依序推进，优先 provider（对外公共面）。
- **停机矩阵（2026-10-24 系统化，缺口审计结论：片断覆盖已齐，补映射文档 + 两个残留判决）**：{回合中/压缩中/落盘中/启动对账} × {崩溃/取消/退出} 的持久化仲裁逐点已有机制与测试——回合中取消仍落盘（TUI `double_interrupt_cancels_the_live_turn`）；落盘中崩溃=锁内 temp+rename（`filelock` 跨进程测试含进程死亡释放）；队列/mission/schedule/job 撕裂文件各自降级测试在（corrupt→空队/计入台账/不崩溃/skip 计数）；会话对（快照+jsonl）撕裂矩阵全覆盖（`drops_torn_segment_tail`/`rejects_...broken_interior`/`base_moved`/`unknown_version`/BOM）；段→快照回退带 stderr 注记（`load_saved_session`）。**残留判决**：① 回合中**硬崩溃**（非取消）丢失在飞回合——设计取舍（回合边界快照 = agent-loop 惯例），ds4 磁盘 KV 检查点式的高频检查点是可选升级、待真实丢失事故再议；② 撕裂快照 → `--resume` 响亮报错拒绝——快照有原子构造、损坏即外部损伤，诚实拒绝正确，不加静默降级。矩阵文档化于此，后续新增持久化面必须在此表登记行。
- **异步/并发/懒加载面审计（2026-10-24，结论：不需要优化，一项记录在案）**：锁纪律三模式逐点核验一致（恢复 `into_inner`：storage lock_state 等七处；降级显式 Err：MCP transport/折叠展开表——污染即拒绝，结果不变错；`if let Ok(guard)` 反模式零命中）。懒加载面：OnceLock 三处（theme/config 覆盖/log filter）+ 条件注册（rga），无双重初始化路径。async 面：spawn_blocking 承载全部阻塞泵（crossterm/bash），TurnStream Drop-abort 有测试，unbounded 通道生产端皆用户速率。**唯一候选记录在案**：jobs 槽位获取是 200ms 轮询（非 Condvar）——正确性有测试，代价 ≤200ms 派发延迟 + 积压×5 次/秒唤醒；不换 Condvar 的理由：触碰首终态获胜仲裁的最敏感同步面，换来的延迟改进对长任务不可感知。**触发条件**：job 变亚秒级任务或积压上限上调时重议。
- **抗冲击测试战役（2026-10-24 开工，第一片落地）**：三路 fixed-seed property fuzz 钉住核心不变量——① queue 全操作面 fuzzer（400 步随机操作序 × 镜像对照：id 不重用、pending 唯一、每 id 恰在一处、**盘上台账恰为终态史最新 ≤20 条**——fuzzer 过程把「台账=有界窗口」从注释升格为断言）；② TUI reducer fuzzer（2000 步随机 Msg：全键族/全事件变体/含控制字节与超长 paste/越 section 流量，无 panic + transcript 单调 + 队列不超限）；③ 配置面敌意文件 fuzz（300 例随机字节/错型 TOML/深嵌套/超长串进 keymap+settings 装载器，永不 panic、风暴后干净文件满功能恢复）。种子固定，任何失败精确复现。**后续片**（按序）：criterion 基准 harness（§9 已解锁：estimate/markdown/渲染缓存三热点先量化）、停机矩阵（回合中/压缩中/落盘中各断点 × 崩溃/退出/取消的持久化仲裁）、soak（长会话内存/句柄水位）。- **依赖树重复版本审计（2026-10-24，`cargo tree --duplicates`）**：17 族重复，逐族裁决——transitive 解析现实（getrandom/syn/winnow/hashbrown/toml/windows-sys 等，Cargo 只统一 semver 兼容版本，跨 major 重复是上游发布节奏所致）**不强钉**（`--precise` 反向钉制造升级摩擦，违长期收益）；我方仅 **base64 双拷贝**（tools 直依 0.23、reqwest 链带 0.22）——裁决：不反向降钉，reqwest 上游跟进 0.23 时自然收敛。长期机制（业界 2025-26 组合，按本仓「作者自推本地跑」CI 纪律适配为**本地门禁**）：`cargo deny check`（bans duplicates/unused + CVE + license）、`cargo machete`（未用直依）、`cargo semver-checks`（发版前 API 破坏面扫描，本仓 9 crate 公共面发 crates.io 的直接保障）——命令已入发布 QA 清单第 1 段，**已启用（2026-10-24：machete 0.9.2 + deny 0.20.2 装机，首跑 advisories/bans 全绿、无 CVE；machete 唯一命中 ratatui-widgets 为特性承载误报——文本匹配看不到 feature 接线，已加 metadata.cargo-machete ignored 并注释）**。
- **待做**（依赖排序）：在飞回合取消 ~~（double-Ctrl+C，前置 P2 事件循环可够到在飞回合）~~ **已落地（随 §11.0，2026-10-22）**、cassette 录制扩展为 ds4 式「模型加载/提示渲染/工具调用/会话状态」集成测试 ~~已落地（2026-10-24，§11.5：两真实夹具 + 离线回放套件）~~、发布 QA 清单落成仓库内可勾选文档 ~~（ds4 `QA_BEFORE_RELEASES.md` 纪律）~~ **已落地（2026-10-24，docs/src/release-qa.md，含历史坑登记）**、全树 `cargo update` ~~（无关 major 的传递刷新，独立小步验证）~~ **已落地（2026-10-24，§11.5）**：126 包传递刷新（brotli 8→9 / rand 0.9→0.10 / shlex 1→2 / windows-sys 0.60→0.59 收敛等，全部传递依赖、仓内零直接引用），更新前后全门禁 + doctor 冒烟仲裁。诚实边界：brotli 9 的真实网络解压路径不受离线测试覆盖，下次真机会话顺带即验。

目标：让 heartflow 能**维持大项目的持续运行**，现在只记录设计，不执行。

| 借鉴源 | 机制 | heartflow 落点 |
|---|---|---|
| pi-job-listener | job 注册表跨 `session_shutdown` 存活；adopt 旧 pid+log；Windows kill 不可验证时诚实报 `KILL UNVERIFIED` 而非假装杀干净；作者自陈未用 Job Object（`CreateJobObject` + kill-on-close）是正解 | bash 长命令的会话外存活 + 退出码诚实降级；Job Object 是 Windows 侧标准答案 |
| rpiv-todo | branch replay 让 todo 跨 compact / `/reload` 存活；blockedBy 环检测 | `todo_write` 状态的压缩免疫 |
| pi-subagents missions | durable mission + receipts + goal token 预算 + needs-attention 通知 | §1 监工的耐久账本 |
| ds4（antirez DwarfStar） | session KV 快照 `/save` `/list` `/switch` `/del` `/strip`（剥掉大 payload 只留文本）；**cooperative interruption**（Ctrl+C 协作式中断） | 会话存储经济性；工具执行取消语义 |
| ds4 | `/hints on\|off`——让 agent 附带「编程选择背后的理由」 | 监工-工人汇报协议的原型：工人上报必须带理由链 |
| ds4 | 「模型加载/提示渲染/工具调用/KV 状态/HTTP 服务/编码 agent 一起集成测试」 | 对应本仓 cassette 离线回放夹具的扩展方向 |

**ds4 对 heartflow 的总体判断**：它是本地推理引擎（Metal/CUDA/ROCm），heartflow 是远程 API 客户端，**引擎层无可借鉴**；可指导的是 agent 形态四件——原生 agent 循环（状态同置）、会话快照经济、协作式中断、集成测试纪律——以及它的发布哲学：软件是「供用户用 coding agent 自行改造成工作模板」，而非覆盖一切setup 的成品。



### 6. 编辑后反馈（pi-lens 借鉴）

pi-lens（apmantza/mattgmak）：编辑后即时 LSP 诊断、impact cascade（连带文件诊断）、ast-grep/tree-sitter 结构规则、`symbol_search` 热索引 discovery funnel、诊断分诊（false-positive / suppress / defer / flag 四态）、**degradation ledger**（静默降级行为的有界账本）、read-guard + edit-autopatch。

heartflow 落点：`edit_file` / `apply_patch` 后回注诊断（Rust 项目先接 `cargo check` / rust-analyzer，与 §4 集成测试纪律同向）。degradation ledger 的思路与本仓「安全降级 vs 结果变错」判据同源。

**与 easy-llm-cli checkpointing 互补（§4 已列）**：§6 是「改后诊断」，checkpointing 的 `/restore` 是「改后能撤」——两者合起来才是完整的安全编辑闭环：先 shadow-git 快照（写前）→ 执行 → 回注诊断（写后）→ 异常则 `/restore` 一键回退。优先级：checkpointing 是 §6 的更底层原语，应先于事后诊断落地。

**checkpointing 落地状态（2026-10-21，MVP 已上线）**：`runtime::checkpoint`（shadow-git bare 仓库 `~/.heartflow/checkpoints/<FNV-1a(项目路径)>`，全程 `--git-dir`+`--work-tree` 显式寻址、强制 `core.autocrlf=false` 防行尾改写、身份/签名/hook 全覆盖、`info/exclude` 排除 `.heartflow/`、项目 `.gitignore` 照常生效）；`write_file`/`edit_file`/`apply_patch` 执行前自动快照（失败不阻断写入：warn + 计数 + `hf doctor` 可见——安全网不是闸门）；REPL `/checkpoints`（列 50 条）+ `/restore N|sha`（read-tree + checkout-index 恢复 tracked 文件）。**MVP 刻意不做**：① 对话回滚（只回滚文件）；② 会话内快照隐私治理。**快照后新建文件的清理已落地（2026-10-21 补全）**：`/restore N --purge` 显式 opt-in——先做兜底快照（purge 本身可逆），再按「git 可见集（tracked+untracked，尊重 .gitignore/info-exclude）− 目标快照树」的精确差集删除，永不跑 blanket `git clean`、永不碰 ignored 文件、不递归清目录。**顺带修复真 bug**：`snapshot()` 的 "nothing to commit" 检测只看 stderr，而 `git commit -q` 把该信息写 stdout——无变更快照一直静默走错误路径（被 `maybe_snapshot` 的 Err→None 吞掉伪装成正常）。

**写后诊断回注落地状态（2026-10-21，MVP 已上线，安全编辑闭环补全）**：`runtime::diagnostics`——写类工具改动 `.rs`/`Cargo.toml` 后，向上找 `Cargo.toml`（限 8 级）定位项目根，跑 `cargo check --message-format=short --quiet`（默认 60s 超时，`HEARTFLOW_DIAGNOSTICS_TIMEOUT_SECS` 覆盖；`HEARTFLOW_POST_EDIT_DIAGNOSTICS=0` 总开关），short 格式解析（`file:line:col: level[CODE]: msg`；无位置的 cargo 级错误落 `file="<cargo>"`），结果以 `postEditDiagnostics` 字段**回注进同一工具结果**——模型当轮就能看到编译裁决，省一轮 read→bash→check 往返。**degradation ledger（有界可观测）**：按原因分桶计数（no-manifest / no-cargo / timeout / spawn），`hf doctor` 分级展示（no-manifest 属非 Rust 项目的正常态只展示；timeout/spawn 计入 problems）。**刻意不做**：rust-analyzer 集成（进程寿命管理与 LSP 通信属另一量级）、非 Rust 语言的诊断（等真实需求）、诊断驱动的自动回滚（判断权留给模型与人）。


