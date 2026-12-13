<!-- llms-desc: 活动路线图：工作流落地状态总览、文档地图（研究档案/设计规格/已落地序列的归档位置）与待评估候选。 -->

# 路线图

以下方向已明确规划但尚未实现，仅作路线记录。2026-10-19 批次新增 §1–§6 六条主线，2026-10-21 批次新增 §7（推理引擎生态深研）、§8（bash job 监控 / job 超时 / 挂起检测）并续批扩写 §1（多子代理 spawn 面 / pi 的 job 系统 / 队列三件套设计规格——源自 `archive/pi-research/pi-subagents` 源码实证与 `openmemory.md.bak` 的队列需求回溯），全部来自外部项目调研，本地研究副本均**不入库**：pi-subagents/MergeSearch 在 `archive/pi-research/`；ds4（antirez DwarfStar 推理引擎）、easy-llm-cli（Gemini-CLI 派生 agentic CLI）、kimi-code（`MoonshotAI/kimi-code`，MIT © 2026 Moonshot AI，agent-core-v2 已源码核实）、DeepInfer（deepseek-ai，Apache 2.0）与 deepseek-recipe（deepseek-ai，MIT，纯 Rust）在 `.workbuddy/`。当前**不执行**，只锁定设计判据与借鉴对象。2026-10-22 批次新增 §10（PandaCode / pi / codex / claude 设计借鉴与取舍——源自 `archive/pandacode` 浅克隆源码实证，聚焦 mcp 与 code-mode 升级取舍），聚焦「采纳 / 改造 / 不做」三档结论。2026-11-20 批次新增 §15（zaly / maki / codex 三仓 agent 循环本体借鉴——凭据自动发现、停机保险丝、后台任务+heartbeat、压缩护栏、取消传播、子代理治理；源自 `gitmine/{zaly,maki,codex}` 浅克隆源码实证，全文证据见根目录 `agents.dev.md`）与 §16（自身稳定性重构止血四相 ST-0~ST-4——流中挂断零防护、autopilot 错误不分级、压缩护栏默认关等七项根因，全文见根目录 `stability.md`）。

> **kimi-code 自研度结论（源码核实）**：agent 核心 `packages/agent-core-v2` 是**一方自研包**，**非 gemini-cli / claude-code / codex 二改**（grep 三家零命中）；仅 TUI 层源自外部 `pi-tui`（入库为 `@moonshot-ai/pi-tui`，README 致谢），并采纳行业开放协议 MCP/ACP 与 Agent Skills 约定。另有一方包可对标 heartflow：`@moonshot-ai/kosong`（"LLM abstraction layer"，直接包 `@anthropic-ai/sdk` + `openai` SDK ≈ heartflow `api`+`provider`）、`@moonshot-ai/kimi-telemetry`（一方遥测）、`acp-server`。下面标注「源码实证」的条目均已对照 `.workbuddy/kimi-code` 当前 HEAD 核实行号。

> **结构（2026-11-27 重排）**：本文件只保留**活动面**——状态总览、文档地图与待评估候选。篇幅较大的研究素材、设计定案与已落地执行序列拆入 `docs/history/`，原文逐字搬运、未删减；「先不做」清单在 `roadmap-deferred.md`。旧快照保留在归档文件头部，不在此处堆积。2026-11-28 批次新增 §22（magpie / CC Switch 桥梁适配判决）、§23（GPUI GUI 取舍）、§24（长回答静默截断事故）、§25（系统提示词 v2 复盘）、§26（记忆 / 会话 / 项目上下文根因与摘要闭环）与 §27（分级上下文注入 / 去重 / 主动提醒 / Agent 与系统能力分层）、§28（搜索与网页工具升级：多引擎、去重、站点适配器），全文在 `docs/history/roadmap-designs-pending.md`（§23 GPUI 例外：2026-11-30 用户裁决现在不做，已移入 `roadmap-deferred.md`）。2026-12-01 批次新增 §29（jcode 能力与稳定性借鉴：命令风险两级瀑布、重试输出回滚缺口、压缩数值工程、429 语义分类；源自 `archive/jcode` 浅克隆源码实证）。2026-12-01 第二批新增 §30（分对话 / 侧聊与 subagent spawn 面：btw 语义、分支会话原语、fork 血缘与安全校验、spawn 执行体、队列递送点位；实证源 `archive/{goose,pydantic-deep,opencode,pi-mono,claude-agent-sdk}` 五仓浅克隆 + 本地既有 `gitmine/{codex,copilot-cli,gemini-cli}`——copilot-cli 为发布产物仅 changelog 证据，gemini-cli 仅 checkpoint 面有效；含 heartflow 接入面盘点，见 designs-pending §30）。同日第三批新增 §31（会话中实时调参面与键位设计：调参命令/键位现状盘点、codex/opencode/pi/gemini/Claude Code 五家键位实证、终端安全键位分析、KI-007 修复与新调参键 CycleEffort/CycleModelRecent 设计；见 designs-pending §31）。同日第四批新增 §32（界面折叠与输出详略设计：Claude Code Ctrl+O view modes 三档语义核实、hf fold 基建现状、详略档位=渲染层投影架构、折叠计数与 diff stat 行、键位撞车 Ctrl+O 两案裁决；见 designs-pending §32）。同日第五批新增 §33（memory / rule / role / agent 四件套盘点与记忆生命周期：mem0 四操作裁决 + letta memory blocks 源码实证，role 并入 persona 区，与 §26/§27 三层边界裁决，C 组长期记忆候选改判；源自 `archive/{mem0,letta-archive}` 浅克隆）与 §34（content 清洗与压缩：trafilatura 正文判定判据直译 + reader 清洗规则 + LLMLingua/RECOMP 压缩选型思想 + 20K 硬截断改块级选择；源自 `archive/{trafilatura,reader,LLMLingua,RECOMP}`）——六仓许可证均核实（LLMLingua/RECOMP MIT，mem0/letta/trafilatura/reader Apache-2.0），见 designs-pending §33/§34。同日第六批落地 §27 P5 read ledger（当日会话审计发现 63 次 read_file 约半数为未变更文件复读 → `NativeToolExecutor` 增 `ReadLedger`，同窗未变复读打 `readLedger` banner，四单测 + audit_session.py 计数段；见 designs-pending §27 P5 落地记录）。同日第七批（KI-005/006/007 提交 `535fb0e` + 状态回填）后落地 §15 A2 第二层与 A3 双侧收尾：wall 预算呈现（`/mission` 上限对照 + TUI loop warn-once）/ REPL idle 回调挂编辑器 mascot tick（`editor.rs::read_line` 签名扩展）+ 「会话排队/切换」架构前置定案并入 §30（见 designs-pending §15 A3 前置）。此前未入本段的 §35 与 §36（2026-12-01 批次：REPL 非阻塞化双会话实证、jcode.sh 视觉语言调研）同在 designs-pending；§37（2026-12-03 外部项目扫描候选名录）在 `roadmap-deferred.md`。2026-12-05 批次新增 §38（严格站点处置与搜索链路完备化：站点策略表、正文体检、相关性护栏、重定向逐跳复检、正文解码链；源自 hf 自有路径实测——知乎占中文结果 17%、抓取侧假成功、Bing 离题应答、GBK 乱码、重定向盲区，登记 KI-009 至 KI-013，全文在 `docs/history/roadmap-designs-pending.md`）。同日第二批回溯四个真实会话并用发布版端到端复现，登记 KI-014 至 KI-016（回合结束后保存自锁、64 步上限静默叫停、web_fetch 的 query 对长文档页无效），并更正 §35 的归因。2026-12-06 批次把 KI-009 至 KI-016 八条全部修复：§38 的 P0/P1/P2（站点策略表、正文体检、重定向逐跳、解码链、相关性护栏、Bing 形状）与回合收尾链路（保存自锁加绊线、步数预算、选块分页），journal-only 会话恢复同批落地并找回四个丢失会话；落地记录在 designs-pending §38（六提交按功能分组：ace0fd6/b54fa43/2a816b9/f7ef14b 等，工作区已清零）。2026-12-06 复盘批次新增 §40（提示词与记忆架构复盘：检索打分子串撞车实测——「来个md示范」以 2 字符 token 把接口面整节拉进上下文、压缩占位交付缺口＝§19 P3 兑现点、记忆四本账无晋升路径；2026-12-07 行号复核后入档，全文在 designs-pending §40）。2026-12-08 批次新增 §41（工程日志内置化——workbuddy 日期 md 范式一手实证与社区 skill 验证、`.heartflow/journal/` 全参数化设计、agent 能力全景对标与 hf A/B/C 功能目录：hooks 面、best-of-N 任务档、A2A 出站等；全文在 designs-pending §41）。同日 §42（工作路径专注与隔离——祖先链 git 边界审计、git 快照全域污染实测、[workspace] 参数化设计与 P0-P2 分相）与 §43（ACP 更新计划四批次、15 项能力覆盖矩阵、聊天/编码/IDE/云端四类 agent 特色化谱系与「三入口一本体」叙事）。2026-12-10 批次新增 §44（IronClaw 深读——nearai Rust 个人助理浅克隆源码实证，四设计消化与 A/B/C 判决；全文在 designs-pending §44）。同日 §45（FreeHand 极简 harness 实证——1159 字节提示词+模型可编辑 transcript+单 bash 跑赢重型 harness（弱模型校准警告），REDox token DOM/IR 数据引擎对 hf 数据存储判定为思想对照无可移植增量，hf 追加段+原子快照+FTS5 架构已是合理解；全文在 designs-pending §45）。同日 §47（Luban 深读——构建期配置管线+AI Native 四件套元模式借鉴：hf 配置面 AI Native 化判据 P1/P2 与 golden 就地刷新测试开关；管线本体不移植；全文在 designs-pending §47）。

> **状态总览（2026-11-30）**：
> | 工作流 | 状态 | 下一动作 |
> |---|---|---|
> | §1 双 Agent 架构（队列 / mission / steer / job / 泳道） | 已落地（核心） | 真机陪测；竞态编辑保护见 §17 |
> | §4 工程稳定性与持久性（compaction 七相 + 停机矩阵） | 已落地 | 压缩前归档 P0 已实施，余相见设计规格存档 §19 |
> | §6 编辑后反馈（pi-lens 借鉴） | 未排期 | — |
> | §11 硬骨头序列（11.0–11.5） | 已落地（陪测卡在用户手上） | push 发版 |
> | C-1 模式系统（spec/loop 档、/web 三态、/effort、键位） | 核心落地 | spec overlay 确认流 + loop 自动续跑已接；KI-007 已修（535fb0e，invariant 测试钉住） |
> | C-2 本地小模型赛道 | 设计定案 | Ollama embeddings 先行实验 |
> | §12 Provider 身份链 | 设计定案（混线 401 事故已解剖） | 三条判据裁决后实施 |
> | §13 提示词内参数自举 / §14 TUI 视觉体系 | §14 现状复审完成（2026-11-30 文档审计，锚点已刷新，见 designs-pending §14 复审节） | 排期待用户：P-A 开工先裁决 surface 走中性暗阶（.design 资产现成）还是 Kurosawa 同 hue 派生 |
> | §15 Agent 循环本体借鉴 | 调研定案；S3+S5 部分（A1 前台超时转后台 + A2 TUI 工具行计时 + A2 第二层 wall 预算呈现 + A3 双侧调度不堵：TUI KI-005 tick 臂 `535fb0e` / REPL idle 回调本批，2026-12-01） | 凭据发现/保险丝/取消传播待排期；「会话排队/切换」REPL 在飞输入并入 §30 批次（两路线物理层障碍定案见 designs-pending §15 A3 前置） |
> | §16 稳定性止血四相 | 非流式部分已落地；流式路径已补 idle timeout + blocks 落盘 | TUI autopilot S2 真机冒烟（KI-005/006 已修 535fb0e，冒烟待陪测） |
> | §17 子 agent 竞态编辑保护 | 三层设计定案 | E1 文件锁基建 → E2 接入三写工具 |
> | §18 会话回溯 / 自动命名 / 调度治理 | S1 落地（2026-12-05：`session_search` / `session_read` 只读回溯工具，检索覆盖现行转录与压缩归档，见 designs-pending §18 末） | 余 C1 自动标题、B3 的读面（`memory_read`，写面已由 §33 落地）、C2 / C3；真机验收「上次怎么改的一问能回溯」待陪测 |
> | §19 压缩可恢复性 | P0 压缩前归档已实施；回溯接口已通（§18 S1）；P3 摘要指针已落地（2026-12-08：压缩续接消息与回放占位都指向 session_read archive，见 designs-pending §19 末） | P2 运行中落盘（可顺带让历史库保留被压消息） |
> | §20 ACP / 终端状态协议 / 结构化输出 | P1+P2 落地 | `hf acp`（ACP v1，客户端裁决权限 + acp 权限模式）与 `hf prompt --jsonl` 已落地（2026-11-30，见 designs-pending §20 末）；2026-12-01 两批加固：cancel 在飞可达、回合上下文五 host 单源、prompt 图像+内嵌资源、EOF 宽限传输（GracefulStdio，修管道客户端丢响应竞态）、Plan 接线（todo 账本上屏 plan 能力客户端）、摘要账本全 host 补链；P3 OSC 7501 → P4 `--json` 补齐 → P5 观察项 |
> | §21 发布资产命名统一 | V1 双写已落地并于同日提前收束 + V2 第一格已落地 + 并行依赖图（2026-12-10，9509b2c 后续：资产名一律 target triple，旧名 win-amd64 当日下线不再随新版本产出；release.yml 依赖图改 plan → publish → windows-zip ‖ linux-gnu 并行 → checksums 聚合 job，SHA256SUMS.txt 由独立 job 单一写入者，总时长 ≈ plan+publish+max(两平台)，实测 v1.9.1 全串行 17 分钟 → 并行约 12 分钟） | V3 余项按需（WinGet 清单/aqua 条目/mise 官方 registry 上游条目；cargo-binstall 元数据已提前落地） |
> | §22 外部 agent 桥梁与接口统一 | 事件接缝已通 | 配置/传输两条接缝零代码；事件接缝（ACP+JSONL）随 §20 P1+P2 落地（2026-11-30），magpie/Orca/T3 的被驱动面全通 |
> | §24 长回答静默截断 | **P1+P2+P3 全落地** | 四条路径映射 finish_reason/stop_reason → Truncated（2026-11-30）；P2 usage 显示 out N/上限（2026-12-03）；**P3 落地（2026-12-10）**：内置默认 4096→8192（4096 截断 tool_use 参数报废整回合的实锤，按量计费天花板不影响实际计费）、catalog max_output_tokens 预算链（模型真实上限>config max_tokens>默认，resolve_selection 覆盖全宿主同口径）、Anthropic 优雅空流（message_stop 零内容）回落非流重试（旧 `if saw_stop` 提前返回放走了该形态——会话 1796892796422-28896 实锤；OpenAI 方言本已覆盖；本地 TCP 假端点集成测试端到端钉住）、tool_use 参数截断时 tool_result 附加预算提示（EOF 形状判定）。落地记录见 designs-pending §24 末 |
> | §25 系统提示词 v2 | 复盘+调研定案；同行提示词对照已实证（2026-12-05：hf 静态段 4,327 B 约为 Claude Code 1/3、Codex 1/5，问题不是冗余而是结构缺口；收尾自查清单为四家共识、hf 独缺；信任分层 hf 领先，见 designs-pending §25 末） | P1 信任边界/完成判据/去冗余（P1.6 目标建议由「降 20%」改为「硬约束条数不增」，新增第 7 点「解释关键命令」待裁决）；P2 八场景回放验证 |
> | §26 记忆 / 会话 / 项目上下文 | P0-P2 落地 | P0 当前请求保护 + 任务归请求 + mission 让位（`dad8298`）；P1 cwd/provider 元数据 + 任务账本落盘恢复 + 项目上下文刷新（2026-11-30，见 `roadmap-designs-pending.md` §26 末）；P2 摘要开关与复用落地（`/summary` 三态 + 恢复注入 ≤5 条）；余 detailed 模型润色（当前等同 brief）与压缩摘要升级（compact 仍 Deterministic 默认，env 可切 Model）；压缩续传头「Summary:/Conversation summary:」双重前缀已修（2026-12-10：输出侧剥复读层 strip_summary_label，模型摘要与确定性摘要两路共用，断言钉住）；真机冒烟待陪测 |
> | §27 分级上下文注入与能力分层 | P0-P5 落地 | P0 manifest+hash 去重（`dad8298`）；P1 章节索引+请求命中加载（实测 -84%）；P2 deferred schema+search_tools；P3 提醒封顶+冷却；P4 能力矩阵+权限不变量（2026-12-01，见 designs-pending §27 末）；P5 read ledger 复读去重（同日，源自当日会话审计：63 次 read_file 约半数复读，同窗未变文件打 `readLedger` banner，见 designs-pending §27 P5）；真机陪测待做 |
> | §28 搜索与网页工具升级 | P0+P1+P2 首批落地 | P0：URL 归一去重 + 多引擎 RRF（ddg 与 bing 默认，searxng 可选）+ 每引擎冷却闸门 + 字符预算（2026-11-30）；P1：web_fetch 抓取护栏——429/502/503/504 指数退避尊重 Retry-After、robots.txt 按 UA 组解析（Allow 平局胜出、Crawl-delay 并入限速、fail-open）、TTL 磁盘缓存（SERP 30m/docs+API 7d/默认 6h，refresh 参数可绕过）、每主机 ≥120ms 限速（2026-12-01）；P2 首批：站点适配器五件——arxiv/github/crossref/wayback/wikipedia[:lang]，走官方零认证结构化端点（Atom 用 quick-xml、其余 serde_json），作为 SearchEngine 挂进同一 RRF 融合链，`HEARTFLOW_SEARCH_ENGINES` 点名启用，零 HTML 硬闯（2026-12-01）；余下：capability 注册表 / 有界 BFS crawl / 正文 SimHash；2026-12-05 实测暴露的链路缺口（搜索不感知可读性、假成功、离题应答、重定向盲区、GBK 乱码）由 §38 承接，登记 KI-009 至 KI-013 |
> | §29 jcode 借鉴（命令风险瀑布 / 重试回滚 / 压缩数值） | 29.1 已落地；29.3 已核对（无缺口） | 命令风险分级器已落地（2026-12-01：runtime `command_risk.rs` 双语法分级 + `authorize` 风险阶段，Catastrophic 全模式绝对拒、Confirm Allow 也问，见 designs-pending §29.1 末）；29.3 图像 token 计费已核对（2026-12-03：图像块 1500 定额估算非 len/4、陈旧图像回放折占位、工具结果无 base64——连环压缩风险不存在，见 designs-pending §29.3 末）；29.2 重试输出回滚（hf 已确认 UI 重复缺口）待做 |
> | §30 分对话 / 侧聊（btw）与 subagent spawn 面 | 调研定案（六源深读 + hf 接入面盘点） | 设计裁决 D30.1–D30.6 后实施（分支原语/侧聊面板/subagent 工具，见 designs-pending §30） |
> | §31 会话中实时调参面与键位 | 盘点定案；P0 已完成（KI-007 修于 535fb0e） | P1 CycleEffort/CycleModelRecent 键位（D31.1 待拍板）→ P2 状态常驻 |
> | §32 界面折叠与输出详略 | 调研定案（Claude Code view modes 语义 + hf fold 基建现状） | D32.1–D32.3 裁决后实施（详略三档渲染投影 / transcript 覆盖层 / 折叠计数 / diff stat 行） |
> | §33 记忆生命周期（block 化 / 四操作 / 审计） | P0+P1 落地（2026-12-01：P0 MEMORY.md 三区 persona/human/project 解析 + memory_append/replace 两工具注册为 Prompt-gated writers；P1 四操作集齐——新增 memory_delete，ADD 附 FTS5 trigram 相似候选冲突提示，UPDATE 附更富者胜检查，全部写入 heartflow.db memory_history 审计表 mem0 同构字段；store SCHEMA v4，NOOP=不调用） | P2 条目化 top-K 注入 + 变更回放；C 组长期记忆候选已改判 |
> | §34 content 清洗与压缩（正文判定 / 块级选择） | P0 落地（2026-12-01：web_fetch 硬截断改块级选择——首尾块保底 + query 词频交集偏置 / 无 query 均匀步进，省略处打标；三单测） | P1 DOM + link density + metadata → P2 fallback 择优 |
> | §35 REPL 非阻塞化与流式可见性 | 部分落地（2026-12-01：压缩抖动根因已修；2026-12-05 更正归因为 64 步软着陆加保存自锁，见 KI-014/KI-015；2026-12-06：P0 输入落地——回合 dock v2（§39），常驻输入区/队列/steer/状态行，DECSTBM 滚动区域三区分离，thinking 计数在状态行，真机陪测待用户） | 剩余：P1 分析类输出契约 → P2 读取粒度 + subagent 合流 |
> | §39 回合 dock v2：三区分离与折叠设计位 | 落地（2026-12-06，三源研究定案：codex DECSTBM insert_history 同机制实现、crush/opencode 只读设计；v1 同位覆盖 bug 当日返工——输出/状态/输入三区分区 + 批序保真 + settings 三旋钮定制面；折叠（Ctrl+O/工具组 Disclosure，沿 §32 合流）留设计位未实现） | 折叠实现位次：§35 P1 → §32 详略档位 → §39 折叠位 |
> | §36 jcode.sh 视觉语言（等宽极简站点/界面） | 调研入档（site.css token 一手提取：六阶灰阶 / 860px 单栏 / 60ch 正文 / 渐隐分隔线） | P3 待评估——官网或 GPUI GUI（§23）立项时作视觉基准，不单独排期 |
> | §37 2026-12 外部项目扫描（未入册候选名录） | 调研入档（2026-12-03 网络批次：Windows agent 沙箱 [Codex AppContainer/MXC]/SDD [spec-kit/OpenSpec]/抓取 [Crawl4AI/Firecrawl]/记忆对照 [cognee/Zep/MemOS]/压缩补遗 [LLMLingua-2]/harness 新面孔 [Crush/Plandex]/本地未入册仓 [system-prompts 合集等]；除 system-prompts 合集已于 2026-12-05 升级实证 [GPL-3.0，仅结构参照，见 §25 行] 外，全部未克隆未源码核实，许可证除 LLMLingua 外未核实，见 roadmap-deferred §37） | 各条目独立排期——升级为深研批次前先克隆并按 §33/§34 流程核实 |
> | §38 严格站点处置与搜索链路完备化 | 已落地（2026-12-06，P0+P1+P2 一批：站点策略表、搜索剔除与 `excluded`、抓取先拒、正文体检与 `unreadable` 不缓存、重定向逐跳手动跟随（策略/SSRF/robots 三道前置）、正文解码链、相关性护栏、Bing 请求形状与追踪链接解包；测试 161 个 tools 离线用例全绿，联网面真机冒烟待陪测；P3 带密钥引擎与自建指引未动） | 定案与依据见 designs-pending §38；缺陷 KI-009 至 KI-013 全部回填已修复，D38.1–D38.7 待裁决项保留 |
> | §40 提示词与记忆架构复盘（检索打分 / 压缩占位交付 / 记忆晋升路径） | **P0-P2 全落地**（P0+P1 2026-12-08：标题命中降级索引行 + read_file 契约，顺带修掉标题行被二次计分的暗账（×3 权重实为 ×4）；停用词表/词边界/密度归一化 DENSITY_SCALE=4096，「来个md示范」0 命中而对题请求正常命中。P2 前半＝§19 P3 占位指针交付。**P2 后半记忆晋升管线骨架落地（2026-12-12）**：[memory.promotion] 五键默认关（enabled/min_repeats=3/window_turns=20/per_turn_proposals=1/mode=notice），三信号源纯函数（plan_pitfalls 收编 record_pitfalls 静默写特例——enabled 走管线挂 pending，关闭保持原行为逐字节不变；read_ledger_hot 经 SessionState 共享 Arc 读账本；summary_repeats 复用 FTS5 trigram + query_keywords 停用词过滤防 OR 词连簇），提议面 notice/agent 两档挂 optional_reminders 第四源（§27 封顶兜底），冷却账本键与计数解耦，decide_layer 落层单点纯函数；管线只提议永不写盘，写入永远过 §33 审批与 memory_history 审计；cli 10 + provider 1 单测；落地记录见 designs-pending §40 P2 后半骨架落地段） | 余=真机陪测（开 enabled 观察提议面）；journal 作信号源（§41 后续）、memory_read（§18 B3）
> | §41 工程日志内置化 + agent 能力全景与功能目录 | **骨架+hooks 面已落地**（journal 骨架 2026-12-09：[journal] 表四参数默认关、回合摘要 bullet、start/exit 事件、inject_today_head；**A 级 #2 hooks 生命周期面落地 2026-12-13**：[[hooks]] 数组表两层拼接、九事件枚举埋点七个（tool_pre/post 在执行器门禁全宿主生效、turn 三事件在 run_turn_interactive_in 单漏斗、session 起止与 journal 同埋点两消费者）、信任分层按来源固定（§44 P1 ironclaw 判据：installed 层 observe+deny 两 sink）、fail-open 纪律+权限输入不变量双测试钉住、spawn 复用 resolve_shell/超时 kill/stderr 排水/56KB payload 上限；permission_denied 与 compact 留枚举不埋（runtime 侧可见点后续小批）；hooks 9+executor 1+权限不变量 1+provider 1 单测；落地记录见 designs-pending §41 A 级 #2 落地段。原调研入档 2026-12-08：workbuddy 范式一手实证、能力全景对标 Claude Code hooks~30/`/sandbox`/Codex best-of-N+A2A 1.0；A 级目录四件——工程日志✅、hooks 面✅、best-of-N 任务档、晋升管线骨架✅（§40 2026-12-12）） | 余项=坑/偏好信号源、ACP/prompt 宿主 journal 接线、FTS5 检索联动、permission_denied/compact 埋点（需 runtime 事件面）、best-of-N 任务档 → A 级余项；hooks 真机冒烟待陪测（装一条 tool_pre 规则看拦截与通知）
> | §42 工作路径专注与隔离 | **P0+可观测性呈现落地**（2026-12-10 [workspace] 表两档一并 + 2026-12-11 可观测性：runtime `WorkspaceContextBrief` 接收 WorkspaceScopeParams 投影**真正注入的**资产集（与漂移清单刻意保持的全仓口径分账），`classify_instruction_file` 共享分类器防呈现/注入分叉；cli `SessionState.workspace_brief` 纯内存捕获于 build_runtime_with_mcp（所有 runtime 重建点自动刷新），REPL 启动行与 `/status` 双呈现——`context injected: agents/rules/skills/memory/git` 摘要 + 逐文件路径·字节·投影缩进明细，§42 G3 ≤8KB 小文件来源路径缺口补上；runtime 三单测 + cli 四单测，门禁全绿；落地记录见 designs-pending §42.3）。审计入档（2026-12-08：三泄漏面 G1 git 快照全域/G2 意外巨型仓/G3 读无边界+不可见） | 余=depth:N → read_scope（P2，须钉权限不变量）；漂移提示上屏另行立项；真机冒烟待陪测 |
> | §43 ACP 更新计划、能力覆盖与 agent 特色化 | 批次 A+B+C（前半）已落地（A 2026-12-09：SDK 5.7.0、ACP_COMMANDS 11 条白名单+分流，harness 含「不触模型」证明，AcpSession 增 selection；B 同日：session/new 与 session/load 响应声明 configOptions 三选择器 model/effort/web、session/set_config_option 应用为会话级值——model/effort 重建会话 runtime、永不持久化，SDK 开 unstable_session_options；C 前半 2026-12-10：G-ACP4 set_mode 成功后向客户端广播 current_mode_update（面板/双窗重同步依赖此通知）、G-ACP5 initialize 声明 mcpCapabilities http+sse、session/new 与 session/load 的 mcpServers 三形态（Http/Sse/Stdio）转换为 McpServerConfig 经 connect_mcp_servers_with 与本地配置合流（同名客户端胜出）、build_runtime_with_mcp 转 pub(crate) 供 acp 复用）；计划定案（2026-12-08：四批次——A=available_commands_update（零依赖，slash 白名单入 IDE 面板）、B=Config Options/model_config（SDK v2 类型现成，IDE 下拉切模型，set_mode 废弃轨道收尾）、C=current_mode_update+mcpServers+ask_user 经 elicitation 复活（ACP 面 ask_user 现直接报错）、D=HTTP transport 随 v2；15 项能力覆盖矩阵（v1 核心对话面已全覆盖）；agent 特色化=四类谱系+方向排序（工程日志/回溯/晋升管线/IM 桥/hooks/best-of-N），「三入口一本体」叙事） | 批次 C 收尾=ask_user 经 elicitation（需 scope/schema 构造与客户端支持验证，单独成批）→ D 随 v2 |
> | §44 IronClaw（nearai）深读：个人助理对标与借鉴判据 | 调研入档（2026-12-10：浅克隆 b0b999d v1.2.0 MIT OR Apache-2.0；Rust 本地优先个人助理+IM 通道+WASM 沙箱+自扩张工具——与 hf 互为镜像（重服务 vs 单二进制）；四设计消化=hooks 信任分层按来源固定+密封 sink、记忆接缝写安全词汇、safety 对抗重排检测与 URL 脱敏、架构边界测试 crate）。**P1 第一半已兑现（2026-12-13）**：hooks 面按「信任等级按来源固定」判据落地（installed=配置文件安装，observe+deny 两 sink，规则不可自声明更高信任，见 §41 落地记录） | P1 余=架构边界测试 crate（把「runtime 不引用协议类型」写成编译期测试）；P2=safety 深招与 journal 写安全词汇（观测后立项）；不做=WebUI/常驻/WASM |
> | §45 FreeHand 极简 harness + REDox token 数据引擎深读 | 调研入档（2026-12-10：FreeHand 1159 字节提示词+模型可编辑 transcript+单 bash 五基准胜重型 harness（自带弱模型校准警告）；hf 回合遥测/结束语义/快照三项已领先；新判据=模型可编辑当日笔记 P2 实验。REDox token DOM/IR+jump 链接+组合件转换器——对 hf 写主导负载判定无可移植增量，追加段+原子快照+FTS5 已是合理解；「组合大于继承」经 DataConverter/DataReader 与 hf TurnSaver/Sink/Provider 抽象同构验证） | P2=模型可编辑当日笔记实验（先手工试用）+harness 对比方法论；数据存储本体不动 |
> | §47 Luban（focus-creative-games）深读：配置管线与 AI Native 打包借鉴 | 调研入档（2026-12-10：浅克隆 MIT v5.x；构建期静态配置管线（定义/数据分离→DefAssembly→ref/range 校验→数据+13 语言代码生成）+ 5.0 AI Native 四件套（schema-json/--errorFormat json/六官方 Agent Skills/Luban.Mcp）+ golden 套件 LUBAN_UPDATE_GOLDEN 就地刷新） | 元模式判据：P1/P2=hf 配置面 AI Native 四件套（hf config schema+JSON 报错+官方 skills 教安全编辑 config/provider.toml）、P2=HF_UPDATE_GOLDEN 测试开关；管线本体不移植（hf 是运行时状态非构建期策划表） |
> | §48 搜索引擎实测复判与引擎面增强 | **批次落地**（2026-12-10：用户 9 次实测——ddg 全挂 bot challenge（TLS 指纹判据，reqwest 无解，searxng 靠 curl_cffi impersonate）、出口 302 落 cn.bing.com 英文查询锁中文索引、site:/短语被中文市场改写、时效为零；调研 searxng（mkt 是官方主信号+HTML 无时间过滤）/opencode（五家 API 型引擎=主流路线）/spider/stract。落地：bing mkt+setlang 随查询脚本 + cn 落域 ensearch=1 重试、hn.algolia 官方 API 引擎（日期+分数前置 snippet，Ask-HN 回退 item 页）、web_search freshness 参数（searxng time_range/hn numericFilters 消费，HTML SERP 显式忽略）、工具描述加事实核验路由教诲；tools 167 绿，落地记录见 designs-pending §48） | 余项=Brave API 引擎（待 key）、ddg 移除待裁决、searxng 依赖自建实例 |
> | §45 架构升级调研：记忆/上下文/安全/思考智能与内存换性能 | 调研入档+P0 落地（2026-12-10：四轴并行调研——学术（CoALA/HippoRAG2/CaMeL/StreamingLLM/AgentFold 等）+ 大厂工程（Anthropic context engineering/Claude Code microcompact/KV 缓存纪律/Codex 沙箱）+ 开源（Letta/mem0/Zep）；35 项四轴成表 A1-A8/B1-B9/C1-C9/D1-D9。**复核改判**：C1 熔断/C2 错误分级/C3 git 快照/B1 replay 占位符四件源码复核确认已存在（stop.rs/classify_stream_error/§6 checkpoints/build_replay_messages）——初判系勘察深度不足；P0 实际落地三件：B2 缓存安全压缩 fork（摘要请求重用父对话全前缀+指令作末尾消息，缓存价摘真对话且预热主请求前缀）、B3 前缀不变式测试钉住、B4 T3 选节会话命中账本（先验只强化已正相关节）） | P1=A1 条目化+A3 衰减合流 → A4 经验库 → A2 双时态 → D1 verifier → D2 plan 二次审 → B5 mmap → C5 污点 → P2 观测项；详见 designs-pending §45 |
> | Tool Choice / Response Format | 已贯通 | — |
> | KI-003/004（粘贴截断 / eza ANSI） | 已修 | 实机复验 |
> | §46 会话链显示重构：用户消息块 / 思考标题 / 工具智能折叠 | **批次 1-3 落地**（2026-12-10：User 条目型——Item::User tinted 块（theme user_bg+markdown 管线+❯ gutter，多行保真永不折叠；span 级底色是宽度无关投影下的实现偏差，整行补宽留位）；Thinking 标题化——折叠行带首句 gist（40 cell CJK 安全）与墙钟时长；Tool 语义摘要（tool_summary 按名取字段 60 cell）+ keep:end 尾 3 行预览+more lines hint；running 态由状态行承担、同类计数留位——两处裁剪已在落地记录说明）；调研入档（pi/omp 浅克隆留档 %TEMP%） | 批次 4 可选（状态嵌输入框 border、follow:end 边界）；真机验收=探路任务回放看「用户块→思考标题→工具摘要」 |
> | KI-005/006/007 | 已修复（2026-12-01，`535fb0e`） | TUI 两条（005 调度 tick / 006 块缝）真机冒烟待陪测；详见 `known-issues.md` |
> | KI-009 至 KI-013（搜索与抓取链路实测缺陷） | ✅ 已修复（2026-12-06，已提交 ace0fd6；按 §38 P0→P2 全部落地，联网面真机冒烟待陪测） | 修复内容与测试见 `known-issues.md` 各条目的「修复」段 |
> | KI-014 至 KI-016（回合收尾链路：保存自锁 / 64 步静默叫停 / web_fetch query 失效） | ✅ 已修复（2026-12-06，已提交 b54fa43 + 2a816b9）：KI-014 单语句守卫 + 带超时回归测试 + debug 取锁绊线 + journal-only 会话恢复（四个丢失会话 477 条消息已真机找回）；KI-015 步数预算四件（模型侧预警 / 无工具收尾请求 / 界面一等状态 / `[turn] max_iterations` 与 env 可配）；KI-016 选块粒度加级 + offset 分页 + 零命中明说 + 缓存命中宣告 | 详见 `known-issues.md` 各条目的「修复」段 |

## 文档地图

路线图拆为四份，原文逐字保留、无删减：

| 文档 | 内容 | 何时读 |
|---|---|---|
| 本文件（docs/src/roadmap.md） | 状态总览、活动面摘要、轻量候选 | 每次开工先读 |
| `../history/roadmap-active-sections.md` | 原 §1/§4/§6 正文（代码实证与设计判据，状态已提炼进本文件总览） | 需要原文依据时 |
| `../history/roadmap-research-archive.md` | 原 §1/§4 的外部项目借鉴研究（pi-subagents / kimi-code / ds4 等） | 需要设计依据时 |
| `../history/roadmap-designs-pending.md` | 原 §12–§28 未落地设计定案 | 裁决是否实施时 |
| `../history/roadmap-hardbone-archive.md` | 原 §11 已落地执行序列 | 回溯历史决策时 |
| `roadmap-deferred.md` | 先不做清单与研究借鉴 | 评估候选时 |

注意：四份归档在 `docs/history/`，不在 mdBook 的 `docs/src/` 树内，故不进 `llms-full.txt`（档案不喂给 AI 一次性读入）；仓库内直接可读。

## A. 执行路线图（要改 heartflow 代码的硬骨头，按依赖排序）

> A 组为落地任务：双 Agent 架构（§1）、工程稳定性与持久性（§4）、编辑后反馈（§6）三方向的设计规格与已落地状态，以及把「要动大代码」条目抽出的执行序列（§11）。B 组调研是 A 组的依据来源。2026-10-24 批次追加 §12–§14 三份设计规格（provider 身份/凭据链、提示词内参数自举、TUI 视觉体系）：细节与边界已想透，尚未落地，落地与否由用户裁决。

各节现状与下一动作见状态总览；研究素材、设计定案与执行细节按文档地图取用。新增条目先追加到对应归档文件的节末，再回本文件更新状态总览一行。

## B. 研究存档与先不做清单

已整体迁出至 [roadmap-deferred.md](roadmap-deferred.md)——外部调研（§2/3/5/7/8/9/10 含 Edit 深挖与 CLI 全景）、「不做」判决（beam search/LSP/ds4 引擎/对抗绕过等）与次级待评估项。以下原 C 组活动候选保留：

## C. 功能增强候选（轻量，待评估）

> C 组为轻量功能候选，待评估是否纳入路线。

### 原有小项（保留）

- **Browser use / computer use**：驱动浏览器与 Windows 桌面操作（点击、输入、截屏、表单填充）的原生工具。
- **长期记忆**：基于向量/embedding 检索的跨会话持久记忆，区别于当前的 FTS5 全文检索（2026-12-01 §33 改判：先走「FTS5 关键词候选 + LLM 四操作裁决」，embedding 候选生成待 C-2 Ollama embeddings 实验结果再评，仍不引向量库）。
- **DeepSeek 服务端原生联网搜索**：Responses 方言已可用（`protocol = "openai-responses"`），尚未接的是 DeepSeek 服务端内置的 web search。
- **`hf logs` 子命令**：当前日志仅按 `HEARTFLOW_LOG` 走 stderr、不落盘；要支持一条命令直出历史日志需先引入文件 sink（`tracing-appender`）+ 存储目录 + 轮转策略。
- **全局开关 `--no-confirm` / `--color`**：非交互危险命令的确认策略已在 `--help` 的 INTERACTION CONTRACT 文档化；显式开关会改变安全/渲染语义，按需再评估。
- **REPL 流式双写**（自 list.md #74 收编）：流式期间逐段原样打印 markdown 原文（只上 muted 色），回合结束 `MessageStop` 再把整段 assistant_text 重排一次——用户先看到 md 源码、结束时整块跳动（`.bak` T1）。候选修法：(a) 按块边界（空行、未闭合代码围栏）切分，已闭合块渲染一次不再重绘，重排限于最后一个未闭合块，需行数记账 + 光标上移重画；(b) 流式阶段不打印原始 md、改印进度指示。同类未修项：TUI 流式尾部每帧 clone、表格列宽不按终端宽度封顶（list.md #73/#75）。

KI-006 已登记块缝粘连与标题文本无样式。

---

### 国内 provider 面与 DeepSeek 全家桶接线（2026-11-21 收编，来源：官方 api-docs.deepseek.com + docs.bigmodel.cn + therouter.ai 横评，均已核实）

**已落地（同日 commit）**：builtin provider 表从 2 家扩到 6 家（deepseek/zhipu/kimi/qwen/openai/anthropic），`/provider` 可切换、`/provider NAME <Tab>` 两段补全吃 catalog seed（12 家国内主流端点已 seed）；deepseek 默认模型换代 `deepseek-v4-flash` → `deepseek-flash`（V4.1-Flash；旧名退役但仍服务，deepseek-chat/reasoner 已于 2026-07-24 死亡）；REPL `/models` 命令在线拉取当前 endpoint 模型列表并缓存进 catalog，`/model` 补全即刻可用。

**续接落地（同日，接手批次）**：builtin 表扩至 7 家——新增 `zai`（智谱国际端点 `https://api.z.ai/api/paas/v4`，`ZAI_API_KEY`，默认 `glm-5.3`，catalog 同步 seed）；新增 `{NAME}_BASE_URL` 基址重定向环境变量族（`DEEPSEEK_BASE_URL`/`ZAI_BASE_URL`/`ZHIPU_BASE_URL` 等，仅内置名生效、空值忽略），优先级位于显式 config `base_url` 之下、内置默认之上——插在既定优先级链的 env 位，显式配置不被陈旧全局变量静默劫持（本机 `DEEPSEEK_BASE_URL` 误配为完整端点路径曾实证此风险）。docs/AGENTS/bucket/wiki 四面同步，llms 重生成。

**待接线（按价值排序）**：

1. **DeepSeek 全家桶应用 API**（2026-11-13 开放）：服务端完成工具调用与上下文拼接——对话内开 `deepseek_web_search`/`deepseek_read_url` 参数即得联网搜索/读链接（V4.1-Flash 在 Messages/Responses/ChatCompletions 三协议下支持）；独立接口 Search/Fetch（¥5/千次）、OCR（¥1.5/千页）、ASR/TTS 可单独调用包装成 MCP 工具或 heartflow 原生工具。与既有 web 工具面的关系：heartflow 自有 web_search/fetch 保留（跨 provider 通用），DeepSeek 服务端工具作为 deepseek transport 下的可选增强（参数开关，Token+工具费另计）——**接法**：openai-responses 协议请求体加 `tools` 服务端工具声明 + 流事件解析服务端工具输出块。
2. **DeepSeek Harness**（developer preview，agent harness）：与 heartflow 定位重叠度待评估——先读 Harness Guide 判断其 loop/工具编排设计是否有可借鉴处，而非直接集成。
3. **DeepSeek Anthropic 兼容端点**：`https://api.deepseek.com/anthropic`——可作为 deepseek 的第二 transport 形态（Anthropic protocol），价值有限（OpenAI 格式已全覆盖），仅记录。
4. **模型名录维护机制**：各家改名频繁（DeepSeek 2026-07-24 大退役、DashScope 2026-10-10 sunset 30+ 旧 id）——现状 catalog seed + `/models` 在线发现已够用；若再加，考虑 `hf models --all-providers` 批量刷新而非逐家手更 seed。
5. **peak/off-peak 计费感知**（DeepSeek 忙时 01:00-04:00/06:00-10:00 UTC 加价，已宣布未生效）：usage 记账已有时段信息，待 surcharge 实际生效后评估是否在 usage 报告标注忙时请求占比——先埋点不动。

### 本地/自托管模型一等适配（2026-12-02 收编，来源：beat-ai→bookchain 翻译管线实战 + huggingface/pi-llama 调研）

**现状代码实证**：provider 层 `{NAME}_BASE_URL` 重定向族（`config.rs::env_base_url_override`）已能零改动挂本地 llama-server——`DEEPSEEK_BASE_URL=http://127.0.0.1:8080/v1` + 任意假 key 即通（OpenAI 兼容端点，模型名任填）。2026-12-02 以 Qwen3-8B Q4_K_M（RTX 4060 8GB，-ngl 99）实测该链路：37 tok/s 生成 / 910 tok/s prefill，显存 6.9/8GB。

**缺口（若要做一等适配，按价值排序）**：

1. **非 agent 批量管道**：`hf prompt` 走完整工具循环，agent 系统提示 + 工具协议在 8B/12k ctx 上开销占比过高——批量翻译/清洗/标注类任务是纯 completion 管道活（实战：bookchain 66 篇 471 块直接调 API 每块 ~25s、全程 3.5h，专用脚本优于 agent 驱动）。候选：`hf batch` 子命令（stdin 分块 → completion → 输出，无工具协议、支持断点续跑与并发槽）。
2. **本地端点发现**：借鉴 pi-llama（已弃用，功能并入 pi 1.7+ 内置 llama.cpp，env 约定 `LLAMA_BASE_URL`/`LLAMA_API_KEY`）——从 llama-server `/props`/`/v1/models` 动态发现 n_ctx 与模型清单，而非手填 context window。
3. **本地 provider 内置**：`llama-cpp` 作为 builtin provider 名（base_url 默认 `http://127.0.0.1:8080/v1`，api_key 免验），与 `{NAME}_BASE_URL` 族共存。

**不做**：内置推理运行时（模型加载/GPU 管理）——llama-server 独立进程 + OpenAI 兼容端点已是正确解耦面。
