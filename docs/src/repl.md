# REPL 命令

```text
/help     帮助              /model [NAME] 显示或切换模型
/provider NAME [MODEL] 显示或切换 provider（+可选模型；切换写回 config.toml 跨启动生效）  /models  从端点刷新模型目录
/mode     [NAME] 显示或切换权限模式（read-only/workspace-write/full/plan/spec/loop）
/status   会话状态 + 本会话注入的上下文清单（约束文件与来源层）   /compact      手动强制压缩会话历史（忽略阈值）
/pin      切换末条消息的永不压缩标记（跨 /compact 逐字存活）
/checkpoints 列出 shadow-git 快照（写类工具执行前自动记录）
/restore N 恢复 tracked 文件到第 N 个快照（也可传 sha；/checkpoints 编号）
/focus    切换聚焦模式（隐藏 mascot 伴侣、收窄为最小 chrome）
/web on|off|local  web 工具面三态（local 保留知识库检索 doc_search）  /effort LEVEL  reasoning 深度 none|low|medium|high|max
/summary off|brief|detailed  回合末摘要开关（默认 brief）：确定性摘要先打印再落盘，恢复会话时注入「已完成，勿重做」；detailed 暂等同 brief
/save     立即持久化        /clear        开启新会话
/sessions [F] 列出已存会话（每行以开场消息主题打头；F 大小写不敏感过滤主题）
/open N|TOPIC 跳回第 N 个已存会话（同 /sessions 编号），或按开场消息主题匹配——唯一命中直接打开，多个命中列出编号
/remember T 追加一条长期记忆到 ~/.heartflow/MEMORY.md（自动去重）
/mcp      列出 MCP 服务器与工具
/search Q 全文检索历史      /exit         退出（自动保存并打印 resume 命令；/quit 为别名）
/init     生成 AGENTS.md 骨架  /expand [ID]  展开上次折叠的工具输出
/guide T  本地零 token 组装“前情/现状/下一步”三段引导草稿，供编辑后发送
/queue [SUB]  逐条队列：send [--lane]|lane|edit|remove|move|relane|merge|pop|clear（入队注入随 TUI 事件循环上线）
/jobs [SUB]  子代理工人：spawn [--write]/stop/log（结果作为下一回合注入）
/mission [SUB]  任务账本：create|criterion|approve|complete|pause|resume|blocked|turn
/schedule [SUB]  定时任务：add interval|once / run-due / show / pause / resume / delete
!CMD  不经模型直接跑一条 shell 命令取输出（Windows 走 pwsh，危险命令先确认，输出同工具一样可折叠/展开）
/plan GOAL 规划先行（写仅门禁到 plans/）  /plan approve 逐任务新鲜上下文执行+收尾复盘  /plan end 退出规划
/spec GOAL 设计先行（写仅门禁 specs/）——镜像 /plan：研究先行回合 → 三选确认 → /spec approve 执行
/restart 以全新的配置与 MCP 装载重启进程（链式重启受深度上限约束）
```

每个提示与回合都输出 OSC 133 shell 集成标记（A 提示 / B+C 提交与输出 / D 完成），ghostty、tmux 3.4+、iTerm2 等终端可原生跳转上一条提示、接收回合完成通知。

## 上下文注入清单（§42 可观测性）

REPL 启动行与 `/status` 会列出本会话注入的约束资产与来源层（§42 G3：≤8KB 全文注入的小文件此前常规流程不可见）：`context injected: agents N · rules N · skills N · memory user+project · git repo`，缩进明细逐文件给出路径、字节与真实投影（inline = 全文注入；index (N sections) = §27 P1 节索引，正文按请求命中加载）。清单按会话真实的 `[workspace]` scope 投影——`instruction_scope = "cwd"` 时祖先链文件不会出现，并尾加 `· instruction=cwd` 标签（偏离默认才显示）；`git` 段描述注入快照口径（`repo` / `cwd-subtree` / 无快照 `none`），与漂移检测刻意保持的全仓口径是两本账。清单在每次 runtime 构建时捕获（启动、`/clear`、`/model`、`/effort`、config 热重载），纯观测，永不进权限判定。

## 回合 dock（回合期间照常可输入）

真机终端上，回合运行期间屏幕底部钉着四行内嵌视口——**空行间隔**、**横线+状态行**（状态段之后以 `─` 填满行宽：spinner 相位、thinking 字符量、queue、steered、todo 完成度、运行中 job 及各自时长、mode、web、effort、model、ctx 百分比）、**输入行**（回合中照常打字）、**提示行**。回合输出经终端滚动区域插到 dock 上方的历史区，dock 行永不被写穿，键盘全程可用。三行结构可用 settings.toml 旋钮裁剪：`dock_enabled = false` 整体关掉（回到纯滚动渲染），`dock_hints`/`dock_status` 各自收行。

- **Enter** 把草稿加入 follow-up 队列（提示行确认 `queued · N waiting`），回合结束后由队列逐条递送；
- **Ctrl+S** 把草稿 steer 进正在运行的回合（下一个迭代边界并入对话）；
- **中断键**（keymap 可重绑）或 **Ctrl+C** 取消回合；
- **`/` 开头的行**不会被当提示入队：截留后在本回合结束后按原样执行。

权限确认与 `ask_user` 提问需要 cooked 终端，出现时 dock 自动挂起（视口抹除、退 raw 模式），结束后恢复。管道与脚本（stdout 非 TTY）自动走旧的 plain 渲染，行为不变。

## 模型与补全

`/model`（无参）打印当前**真实**传输身份，而非写死某一厂商：

```text
provider: deepseek
protocol: openai
base_url: https://api.deepseek.com/v1
model: deepseek-v4-flash
key from: env var DEEPSEEK_API_KEY
known models: deepseek-v4-flash, deepseek-v4-pro, deepseek-flash
switch with: /model NAME
```

`provider` 是目录键（未命中目录则 `custom`，env-anthropic 路径为 `anthropic (env)`），`protocol` 是真实协议（`anthropic` | `openai` | `openai-responses`）。`key from` 是凭据来源（§12 P-A 身份可见）：环境变量名或 `inline [provider] api_key`——只报来源与变量名，**永不打印值**；端点与凭据「各来自哪一层」一眼可辨（config 层端点配 builtin 层 key 环境变量的 401 交叉事故由此直接可见）。`known models` 来自 provider/模型目录（`~/.heartflow/provider.toml` + 内置种子）；`hf models` 自举发现与 `/model NAME` 切换都会把模型回写进目录，下一回合即可补全。切换同时持久化：`/model NAME` 与 `/provider NAME [MODEL]` 成功后把 `name`/`model` 写回用户层 `~/.heartflow/config.toml` 的 `[provider]`（toml_edit 注释保留式，只动这两键，其余表与注释字节不变；项目层 config.toml 带 `[provider]` 覆盖时打印提示），下次启动仍在切换后的 provider/模型上。传输失败时看这里的 `protocol`/`base_url` 就能确认真正在用哪个协议，不会被 "anthropic" 之类字样误导。

补全不止命令名：在 `/model `、`/mode `、`/open ` 后敲空格，会按命令弹出参数候选表格——分别是当前 provider 的目录模型（附上下文窗口与来源）、权限六值（`/mode`）、近期会话序号。↑/↓ 选择，Tab 或 Enter 只补全当前参数位（不整行重置），Esc 取消高亮；候选多时表格随高亮滚动。

## 权限模式

`/mode` 认六值：`read-only` / `workspace-write` / `full`（`auto` 归一为 `full`）三档基础权限，工具级覆盖、REPL 内热切换；另三档是工作模式——`plan` 硬门禁仅可写 `.heartflow/plans/*.md`，审批后进入 Hermes 任务环逐任务在新鲜上下文执行，收尾把复盘写入 `.heartflow/reflections/`；`spec` 仅允许写 `.heartflow/specs/` 下的 Markdown（研究先行、不实现）；`loop` = full + autopilot 自主续跑。`read-only`/`plan`/`spec` 三档自动放行标注为只读的 MCP 工具。

`HEARTFLOW_PERMISSION_MODE` 接受同样的六值。策略归一化白名单覆盖全部取值（`read-only`/`workspace-write`/`full`/`auto`/`plan`/`spec`/`loop`/`acp`，KI-007 已修并有 invariant 测试钉住）：`/mode spec` 与 `HEARTFLOW_PERMISSION_MODE=spec` 直接下发 spec 策略——specs 目录内的 Markdown 写入自动放行，越界写入转人工确认；`/spec` 引导流程的回合另行安装 `SpecPrompter` 硬拒越界写入。`loop` 下发 full 策略。

## Hermes 任务环

`/plan approve` 之后进入任务环。任务的逐条执行与验证遵循以下纪律。

- 逐任务在新鲜上下文里执行。复用同一 runtime，仅重置会话消息，绝不重连 MCP。
- 验证是确定性的，不设 judge。判据只看工具错误与完成标记。
- 失败按三级处理：先重试，再换策略，仍失败则询问用户升级。

新鲜上下文的构造细节与复盘落盘已见于权限模式节和会话文档，此处不重复。

## 检查点（shadow-git 快照）

写类工具（`write_file` / `edit_file` / `apply_patch`）执行前自动把整个项目提交进一个**独立影子 git 仓库** `~/.heartflow/checkpoints/<项目哈希>`——你自己的 git 仓库不会被触碰。影子仓库始终以 `--git-dir` + `--work-tree` 显式寻址，强制 `core.autocrlf=false`（防恢复时改写行尾），身份/签名/hook 全部覆盖，项目自身 `.gitignore` 照常生效，`.heartflow/` 会话数据永不入库。

- `/checkpoints` 列出最近 50 个快照（新→旧编号）；
- `/restore N`（或 sha）把 tracked 文件恢复到该快照；**快照之后新建的文件默认保留**（不自动跑 `git clean` 类操作）；
- `/restore N --purge` 显式要求把快照之后新建的文件一并删除：先对当前状态做一次**兜底快照**（输出其编号，`/restore <兜底编号>` 可撤销整个 purge），再按「磁盘可见集 − 目标快照树」的精确差集删除——`.gitignore` 里的文件（如 `target/`）永不触碰，也不递归清空目录。
- 快照失败不阻断写入（warn + 计数，`hf doctor` 可见）——检查点是安全网不是闸门。

## 队列（逐条递送 + 编辑面，§1 P-A/P-B）

队列是**逐条**语义（pi steering 模型）：每条有 id、来源（user/guide/subagent）与生命周期状态，回合结束按到达序**一条一回合**递送；失败只重排**该条**到队首（不再整队重排）。整队合并注入保留为 opt-in（`/queue merge` 切换）——它是上下文体量优化，不是语义。

- `/queue` 列出 pending（含 id 与来源）+ 最近终态台账（delivered/withdrawn/failed，上限 20 条，不丢条目）；
- `/queue send <text>` 手动排队（空闲时也能入队，等当前回合完成后按序执行）；
- `/queue send --lane <name> <text>` 打上**命名泳道**标签（D2.1，qoder 式引导 lane）：泳道是**观测与编辑维度**——`/queue lane <name>` 按泳道查看、列表里以 `@name` 标注；**递送顺序不变**（仍是全局到达序，跨泳道轮转等 TUI P-C 落地再定）；
- `/queue edit <id> <text>` 改文本、`/queue remove <id>` 撤回任意条、`/queue move <id> up|down` 调序；
- `/queue pop` 撤回最后一条（兼容旧语义）、`/queue clear` 清空（进台账可查）。

**队列耐久化（§4 停机安全）**：pending 与台账同步落盘到 `~/.heartflow/sessions/queue.json`（temp+rename 原子写，每次变更即写）——排队消息是用户亲手输入的工作，崩溃/断电/重启**不丢**。恢复规则：`next_id` 从条目重建（防 id 回退碰撞）、limit 钳制到 1..=4096、pending 超限诚实截断（保留最老）；**投递中途崩溃 = 重投**（at-least-once，快照在 take 时仍标 pending），绝不 at-most-once 丢失。损坏的 queue.json 降级为空队并明示（`hf doctor` 也会报），绝不拒绝启动。

## 引导（/guide 三态，§1 D2.5）

`/guide <task>`：从 transcript 与 todo 台账零 token 组装三段草稿（prior work / current state / next task），**默认直接作为下一回合发送**——qoder 式「结合现在的消息、总结之前工作、明确后续任务」的直接发送版。`/guide draft <task>` 只打印草稿供编辑（旧行为），`/guide queue <task>` 入队为下一回合。

## 子代理 job（§1 双 Agent 的工人面）

`/jobs spawn [--write] <task>` 启动**上下文隔离的工人会话**（独立 Session 与客户端，跑完后即弃）：默认 **read-only**（侦察/研究角色，与监工并行写文件是隐患），`--write` 显式 opt-in workspace-write，**full 永不下发给后台工人**。

- 监工-工人唤醒纪律（pi reason 三分法）：工人 `progress` **不唤醒**监工（只在 `/jobs log` 里）；**result 与失败**会作为一条 subagent 队列项注入，成为监工的下一个回合——「监工默认等候，收到工人消息才工作」；
- `/jobs` 列出（queued/running 在前，终态最近 20 条）、`/jobs stop <id>` 协作式停止（在飞调用自然结束、结果丢弃、终态附注明示「任务未完成」）、`/jobs log <id> [n]` 看事件流；
- 记录落盘 `~/.heartflow/sessions/jobs/job-<id>/`（status.json + events.jsonl 追加流）；上次进程死掉时仍标 queued/running 的记录，启动时对账为 stopped（进程死了不等于活在干活）；
- 槽位：并发默认 3（`HEARTFLOW_JOB_SLOTS`），积压上限 20（`HEARTFLOW_JOB_MAX_PENDING`），满则拒绝而非静默堆积；工人不能再派工人（深度=1，结构性护栏）；
- 墙钟超时：单个 running job 默认 30 分钟（`HEARTFLOW_JOB_TIMEOUT_SECS` 覆盖，`0` 关闭）——到期协作式停止，终态附注明示「wall-clock timeout … NOT finished」；计时从排队进入运行开始，排队等待不计费；首个终态裁决获胜，超时裁决不会被稍后 unwind 的工人结果覆写。

**诚实边界**：对话回滚、工人侧 spawn 面、`partial`/`paused` 状态（需回合预算）暂不做。Steer 注入在飞回合已落地：键位 `steer_submit`（默认 Ctrl+S，见配置文档 `[keymap]`），把当前输入送入运行中的回合；前置条件「在飞回合可被事件循环够到」由 §11.2 P-D 满足。

## mission 账本（§1/§4 P-A，监工的耐久任务单元）

mission = pi-subagents mission + kimi goal 的合体：一个带**显式完成判据 + 三轴预算（token/回合/墙钟）+ 四态（active/paused/blocked/complete）**的耐久任务单元，落盘 `~/.heartflow/sessions/missions/mission-<id>/`（state.json 原子写 + 256KiB 上限 + receipts 收据流，上限 50 条 + events.jsonl 全量）。反纪律不靠提示词靠代码：

- **反过早完成**：`/mission complete <id>` 只有当**全部判据**过验才放行。机械判据（`cmd <命令>` 退出码 0、`file <路径> <正则>`）完成时**当场重验**；人工判据（`human`、`nodiag <scope>`）必须先 `/mission approve <id> <判据号> [证据]` 拿到收据；`free <主张>` 是唯一弱证据判据——**只有弱证据（或零判据）的 mission 永远拒绝完成**；
- **反过早放弃**：`/mission blocked <id> <原因>` 连续 **3 次**（`BLOCKED_STREAK_NEEDED`）才翻转 blocked 态；中间任何一个 productive turn（`/mission turn <id> [tokens]`）都会清零连击；resume 也会清零；
- **预算不杀**：任一轴 ≥90% 回合末提醒一次（`/mission turn` 的返回里）；耗尽后打上 `budget_exhausted` 标记、**停提醒但不关 mission**（大项目跨多次会话续命）；
- 其余面：`/mission` 列表、`/mission show <id>`（判据勾选态 + 最近 5 条收据）、`/mission pause|resume <id>`、`/mission criterion <id> cmd|file|human|nodiag|free ...` 加判据。机械判据不许 approve（会自验，收据是伪证据）。

**诚实边界**：turn 记账目前是手动面（`/mission turn`），每回合自动记账与提醒注入前置 P2 事件循环；`nodiag` 判据暂为人工批准（rust-analyzer 集成属另一量级）。state.json 与 events.jsonl 的落盘已并入跨进程文件锁（见停机安全章）。

## scheduled-runs（§1 pi-job #6，到期工作外部触发）

`/schedule add <name> interval 30m <prompt>` 或 `/schedule add <name> once +1h <prompt>`（相对）注册定时任务；**无常驻 daemon**——REPL 启动、每回合边界与 `/schedule run-due` 三个时机把到期 schedule 作为**普通工人 job** 派发（read-only，与 `/jobs spawn` 默认同级）。

- `overlap: skip` 是唯一重叠语义：上一个没跑完的周期这一跳直接 **skipped 且记入历史**（不排队、不并行、不静默吞）；
- `catchUp`：错过的 once 默认 `none`（诚实记一条 skipped-catch-up 并消费掉，不会早上 9 点补跑凌晨的活）；`--quiet` 表示成功不唤醒监工（结果去 `/jobs log`，失败仍唤醒）；
- `run_due` 先预订 `last_run_ms` 再派发——调用方中途死掉也不会导致同周期无限重 fire；spawn 被拒（积压满）记入历史为 failed，interval 下个周期重试；
- `/schedule` 列表（含 due 标记）、`/schedule show <id>` 看运行历史、`/schedule pause|resume|delete <id>`；落盘 `~/.heartflow/sessions/schedules/schedules.json`（原子写 + 256KiB 上限，单文件损坏不崩溃、空表起步 + doctor 告警）。

**诚实边界**：once 只支持相对（`+30m`）与 epoch 毫秒两种写法——本地 `HH:MM`/IANA 时区的依赖评估已完成（`iana-time-zone` + `chrono-tz`，可行但编译期/二进制成本待真实需求再付，见路线图），calendar 触发因此暂不可表达。

## 停机安全（§4，长期运行三保证之一）

- **退出即对账**：EOF（Ctrl+D）、`/exit`、`/restart` 三条退出路径都会立刻把仍在 queued/running 的 job 终态化为 Stopped 并附「宿主退出，输出为部分」note 落盘——**首个终态裁决获胜**，稍后 unwind 出的工人结果不可覆写；不必等下次启动的 stale reconcile 才知道真相。
- **协作式停止的边界**：在飞回合不可中断（double-Ctrl+C 取消属 P2 前置项，见路线图）；job 的 stop 在工具调用边界生效，LLM 调用期内天然等待。
- **崩溃面**：队列落盘（见队列章）、mission/schedule 单文件损坏不崩溃（corrupted 计数 + doctor 告警）、job 记录启动对账。混沌测试钉死：垃圾/截断/错类型/错形状四类损坏全部跳过计数、健康邻存不受染、`next_id` 不回退。
- **诚实边界**：非 UTF-8 的 state 文件按损坏计数（曾修复过「静默跳过导致永久不可见」的真缺陷）。

## 跨进程文件锁（§4，多 `hf` 进程共存的基础卫生）

所有耐久 store（`schedules.json`、`mission-*/state.json`、`job-*/status.json`、`queue.json`）的写入都经 `runtime::filelock::with_exclusive`——sidecar `<数据文件>.lock` + OS 建议性锁（Windows `LockFileEx` / Unix `flock`，平台 unsafe 收在 `fd-lock` 内，本仓 `unsafe_code = forbid`）：

- **为什么必须锁**：temp+rename 只保证单次写原子；两进程交错「写 tmp → 截断 tmp → rename」会把对方的字节 rename 成自己的名字（双方还共用同一个 `.tmp` 路径）；
- **为什么锁 sidecar 而非数据文件**：rename 会替换数据文件本体，锁在旧文件对象上等于没锁；
- **失败语义**：bounded 等待 5s（1ms→50ms 退避），超时**跳过写并计入磁盘失败**（doctor 可见）——绝不无锁裸写；锁在持有者进程死亡时由内核释放，无 stale-lock 问题；
- **读者不取锁**：rename 快照读本就原子，陈旧快照（at-least-once）优于启动阻塞；
- **同线程禁止嵌套**：内层无法区分「自己进程持有」与「别的进程持有」；
- 顺带修复：job `status.json` 从裸 `fs::write` 升级为锁内 temp+rename（裸写崩溃留撕裂文件，破坏启动对账）。

诚实边界：这只序列化写，不是多写者数据库——各进程内存仍是事实源，并发写是「最后落盘者胜」；真正的单写者 World 仍是 P2。job id 是进程本地序号，两进程共用 `JOBS_ROOT` 会逻辑互踩（schema 级遗留，见路线图）。测试含真跨进程互斥与双线程 RMW 序列化两条硬证明。
