
# heartflow 1.11.0 - 2026-12-13

## 新功能

- **cli,provider,runtime**: §41 hooks 生命周期面——九事件/信任按来源固定/fail-open 默认空表零成本 (`8de1249`)

- **cli,provider,runtime**: §40 P2 后半记忆晋升管线骨架——三信号源提议面默认关 (`58d5035`)

- **cli,runtime**: §42 可观测性呈现——REPL 启动行与 /status 列出注入的约束文件与来源层 (`e1e8f21`)

- **tools**: §48 搜索引擎实测复判与引擎面增强——bing 国际化/hn 引擎/freshness (`73aae28`)

- **cli**: §46 会话链重构批次 1-3——用户块/思考标题/工具语义摘要与 keep:end (`16a89e7`)

- **runtime,cli,provider**: §42 P0 工作路径隔离——[workspace] 表 git_status_scope/instruction_scope (`336b5dc`)


## 缺陷修复

- **cli**: Acp harness 测试密封化——三选择器断言不再吃 ambient 配置 (`f01acc0`)

- **runtime**: 压缩续传头双前缀去重——输出侧剥模型复读层 (`2a4337d`)

- **provider,runtime,cli**: §24 P3 输出预算链+空流回落+截断文案 (`c831818`)

- **acp**: 权限补强——request_permission 四选项与会话级 always 记忆 (`18ec8f2`)


# heartflow 1.10.0 - 2026-12-10

## 新功能

- **release**: §21 V1 资产命名双写 + V2 linux-x86_64 tar.gz——mise 文档扩充 (`d2c55cb`)


## 缺陷修复

- **ci+ecosystem**: 补提 D1-D3 修复体——CI 占位密钥、llms 回写、binstall 元数据 (`31e3f06`)

- **ci+ecosystem**: 2026-12-10 审计 D1-D3/D5 修复——CI 占位密钥、llms 回写、binstall 元数据、后缀统一 (`4c9c23a`)

- **release**: 补 v1.9.0 bucket manifest（CI 竞态被拒的手工恢复）+ manifest 推送前 rebase 加固 (`067748b`)


# heartflow 1.9.0 - 2026-12-10

## 新功能

- **runtime**: §45 P0——缓存安全压缩 fork、前缀不变式测试与 T3 选节命中账本 (`208e5ff`)

- **acp**: 批次 C 前半——set_mode 反向通知与 mcpServers 会话接线（§43） (`cc73517`)

- **acp**: 批次 B——configOptions 会话选择器与 set_config_option（§43，IDE 下拉切模型/effort/web） (`58b1935`)

- **cli**: 工程日志骨架落地——日结 markdown 写入面与注入面（§41） (`848b912`)

- **acp**: 批次 A——available_commands_update 命令宣布与 slash 分流（§43） (`c73ee0e`)

- **provider,cli**: Usage 行缓存计价与 glyph 紧凑档（§40/§41 纪律：参数化默认关） (`3ff0c0b`)

- **cli**: 回合 dock（§35 P0 + §39 v2）、TUI slash 分发、markdown 渲染完备、预算截停接线、ratatui-textarea 迁移 (`5e33a2b`)

- **cli,runtime**: 会话回溯工具与 journal-only 恢复，修复回合末保存自锁（§18 S1、KI-014） (`ed036c1`)

- **tools**: 联网链路严格化：站点策略表、逐跳重定向、正文体检、解码链、相关性护栏与分页（KI-009~013、KI-016，§38 P0+P1+P2） (`1662d78`)


## 缺陷修复

- **runtime**: §19 P3 压缩摘要与回放占位指向 session_read（§40 P2 前半） (`e8d9729`)

- **runtime**: §40 P1 标题命中降级索引行注入，修标题行二次计分暗账 (`386533b`)

- **runtime**: §40 P0 检索打分——长度下限、停用词、词边界、密度归一化 (`bf294e7`)

- **runtime,provider**: 步数预算软着陆收尾、回合用量改回合增量、输出上限分类（KI-015、turn_usage、§24 P2） (`9512b16`)


# heartflow 1.8.1 - 2026-12-01

## 缺陷修复

- **runtime**: 压缩滞回闸——gate 触发与 compact_with 实际执行解耦，无窗口配置下 preserve 尾巴超阈值不再逐边界重触发（lifetime 27k 事件×均删2.8条的抖动根因） (`b57de38`)

- **release**: Crates.io 发布拓扑修正——store 先于 tools（§33 P1 后 tools 新增 store 依赖，v1.8.0 实测在 tools 重试 5 次耗尽） (`d19944a`)


# heartflow 1.8.0 - 2026-12-01

## 新功能

- **search**: §28 P2 首批站点适配器五件（arxiv Atom/github/crossref/wayback/wikipedia[:lang]，官方零认证端点挂 RRF 融合链，quick-xml 0.42 GeneralRef 实体拆段实证） (`6267225`)

- **web**: §28 P1 抓取护栏（429/5xx 指数退避尊重 Retry-After、robots.txt UA 组解析 fail-open、TTL 磁盘缓存 refresh 可绕、每主机 ≥120ms 限速） (`939e461`)

- **memory**: §33 P1 四操作裁决集齐 + history 审计表（memory_delete 新工具、FTS5 相似候选冲突提示、更富者胜检查、store SCHEMA v4 memory_history mem0 同构字段） (`07e40e0`)

- **tools**: §33 P0 记忆 block 化（persona/human/project + memory_append/replace 两工具，Prompt-gated）+ §34 P0 web_fetch 硬截断改块级选择（query 偏置/首尾保底） (`92945b0`)

- **cli**: §15 A2 第二层 wall 预算呈现 + A3 REPL idle 调度（mascot tick 挂 drain）+ 会话排队前置定案并入 §30 (`5464709`)

- **tools**: §27 P5 read ledger——同窗未变文件复读打 readLedger banner（当日会话审计：63 次 read_file 约半数复读）；audit_session.py 增计数段 (`a21be8d`)

- **bash**: Timeout moves commands to background; TUI shows per-tool timing (`215189a`)

- **cli**: 方向键 pwsh 风格历史浏览与前缀搜索（空箱整体回溯/草稿前缀幽灵匹配） (`bd3331b`)

- **runtime**: §29.1 命令风险分级器落地（jcode 借鉴，爆炸半径两级瀑布） (`d87db8d`)

- **runtime**: 落地 §27 P1-P4 分级上下文注入与能力分层（竞品源码实证驱动） (`8569c2f`)

- **runtime**: 落地 §26 P2 摘要闭环离线部分与既有批次改动 (`9f5b97b`)

- **tools**: 修 web_search 代理分叉并定案搜索升级路线 §28 (`fc6d017`)

- **runtime**: 落地 §26/§27 P0 上下文保护与请求分区 (`dad8298`)


## 缺陷修复

- **cli**: KI-005 TUI 调度 tick 臂 + KI-006 流式块缝/标题样式 + KI-007 mode 归一化白名单 (`535fb0e`)

- **cli**: Pwsh-style prefix history search on Up/Down (`5442ee2`)

- **provider**: Drop wall-clock runtime_ms from cassette replay assertion (`a166096`)

- **acp**: EOF 宽限传输 + Plan 接线 + 摘要账本补链（审计驱动的第二批加固） (`07ed83a`)

- **acp**: 对照 codex-acp/SDK 源码加固 §20 P1+P2（cancel 可达/上下文单源/图像回放/EOF 退出） (`1756fed`)


# heartflow 1.7.0 - 2026-11-27

## 其他

- 会话持久化取证、诊断毒锁降级与设计文档定稿 (`1112a1f`)

- :rendered_system_prompt过滤内部标记，cassette回放比较仍用原始分段不受影响，新增回归测试 (`3fed8b6`)

- Other @ _ → other（redundant_pattern） (`580185d`)


## 新功能

- **cli**: 会话活跃段写端与全链计时(P1)：段格式v2带毫秒时间戳与撕裂尾修复、SessionJournal/DiskJournal 回合内追加、工具/回合/会话耗时入 usage 行与 doctor (`3af1eee`)

- **runtime**: 会话压缩归档(P0)：丢弃区随 CompactionResult 返回、runtime 缓冲审计、archive/<id>/ 记录+manifest、调用点先归档后存快照、doctor 统计 (`29b9eb2`)

- **editor**: Ctrl+R 增量子串历史搜索——FuzzySearch{query,draft,idx} 状态机(fuzzy_ctrl_r/handle_fuzzy_key/fuzzy_show/fuzzy_restore):草稿暂存 Esc 还原,输入即时增量匹配,↑/↓ 或重复 Ctrl+R 新旧遍历,其余键退出搜索保留命中行进正常处理;History 补 search_contains_backward/forward(大小写不敏感子串,空查询不命中);不带 nucleo(500 条上限线性扫描足够,免依赖) (`49138e8`)

- **cli**: /sessions 过滤与 /open 主题匹配——新增 session_topic(首条用户消息折叠截断 96 字符,坏文件降级 None);/sessions [FILTER] 大小写不敏感过滤主题,列表行改为「N. 主题 (路径)」(裸 id.json 不可读);/open N|TOPIC 非数字参数按开场消息匹配,唯一命中直接打开、多个命中列出编号;同步 AGENTS REPL 清单/README/docs repl.md/bucket notes,重新生成 llms (`6a3ae08`)

- **cli**: 回合失败兜底 hint——error.hint() 缺省时补一行通用分诊提示(查 API key/代理 hf doctor,或 /provider 换端点),失败不再死路 (`1e6a2ef`)

- **provider**: /provider 与 /model 切换跨启动持久化——persist_selection 用 toml_edit 注释保留式写回用户层 config.toml [provider] name/model(只动两键,其余表/注释/键序字节不变;缺文件建表;非表 [provider] 归一化为 io 错误不 panic);/provider 成功分支补 catalog record(对齐 /model)+config 写回,/model 同步 config 写回;项目层 config.toml 带 [provider] 覆盖时打印提示;带注释保留/坏 TOML 拒绝两测试 (`b70055b`)

- **bash**: TTY 依赖 bypass——inject_headless_env 注入 PAGER/GIT_PAGER=cat 与 GIT_TERMINAL_PROMPT=0(操作员显式值优先),分页器不再阻塞、凭据交互确定性快败;ConPTY 正式不采(deferred §11 定夺记录);SLSA 文档偏差澄清——provenance 经 attestations API(gh attestation verify)而非 release asset (`fbd16e3`)


## 缺陷修复

- **cli**: 双光标与 CJK 错位——caret 停靠列用 tui-textarea 字符数而非显示宽,宽字符(中文/emoji)光标落在文本中间反色格(读作第二个光标)且 IME 锚点漂移;REPL/TUI 两路径统一走 display_col(显示宽换算,参照 maki input/layout.rs 的 char_width 映射);edit_loop 帧包 Begin/EndSynchronizedUpdate(maki present.rs 纪律),WT 下 diff 写入的中间光标位置不再闪现为第二光标 (`2570f37`)

- **editor**: 双参数命令补全吞掉第一个参数——apply_completion 重建缓冲区丢弃 prior,补全第二个参数后 '/provider zhipu' 退化成 '/provider <model>',首个参数被删且第二个参数顶到第一位;补上 prior 段并加回归测试 (`649f6b7`)


# heartflow 1.6.1 - 2026-11-21

## 缺陷修复

- Linux 测试/门禁修复批——proxy system::read 桩、file_ops 越界写防线、jobs pid 复用 flake、plan 模式与 pwsh 测试平台门控 (#25) (`8813be5`)

- **file_ops**: Linux 越界写防线失效——resolve_existing_prefix 用 file_name()(对 .. 结尾返回 None)泄漏未解析 ..,改 components().next_back() + 尾段词法归一; fix(jobs): 死外国 pid 改固定不可达值防并行 pid 复用 flake; fix(cli): plan 模式反斜杠断言挂 cfg(windows)+usage_line checked_div; fix(bash): pwsh 管道测试挂 cfg(windows) (`bd9941a`)

- **jobs**: Stopped 分支刻意丢弃结果——Ok(result) 改 Ok(_),过 CI 的 -D warnings (`5eb105f`)

- **jobs**: Not(windows) 测试分支 unused_mut + let_and_return——直接构造 true 子进程 (`9bc3f51`)

- **proxy**: 改用非 Windows 测试桩——保留原 cfg(any(windows,test)) 调用点,system.rs 增 cfg(all(not(windows),test)) 的 read() None 桩,消除 Linux 测试构建 E0425 且不引入 dead_code (`2d51344`)

- **proxy**: Linux 测试构建编译回归——cfg(any(windows,test)) 的 test 肢引用 windows-only 的 system::read 致 E0425,删之(Windows 测试构建已由 windows 肢覆盖) (`e12f805`)


# heartflow 1.6.0 - 2026-11-20

## 新功能

- **provider**: Builtin 表扩至 7 家(zai 智谱国际端点入列) + {NAME}_BASE_URL 基址重定向环境变量族(显式 config > env 重定向 > 内置默认) + AGENTS/docs/bucket/wiki/llms 接口面同步 (`0cce2bf`)

- **st-3/w5/d4**: Mission resume 自动重启 loop 驱动(ST-3) + ToolError hint 字段与政策拒绝 hint(W5) + doctor 含密文件/inline key 检查(D4/D8) (`69c8af5`)

- **provider**: Builtin 表扩至 6 家(zhipu/kimi/qwen/openai 入列,/provider 可切+两段补全) + deepseek 默认模型换代 deepseek-flash + REPL /models 在线刷新模型列表进 catalog + roadmap 收编 DeepSeek 全家桶/Harness 接线 (`8aec613`)

- **repl**: /provider [NAME] [MODEL] 命令——列出/切换 provider(读 config.toml+env,轻量同 /model 契约) + 两段式补全(第一段补 provider 名,选定后第二段按该 provider 的 catalog 补 model 名) + editor 双参数 site 机制 (`cd62328`)

- **w1-w4**: Shell 工具面小批——Windows shell stderr/进度治理前缀(W1) + 工具 description 退出码/2>&1 指导(W2/W3) + nushell 一等 shell 支持(W4) (`efc38f5`)

- **st-2**: 步级传输重试(≤2线性退避,可禁用) + 压缩两级降级(overflow 二连夹具)——传输类流故障回合内恢复,溢出残留两级递进 (`c6f47bc`)

- **st-1**: 流 idle timeout(S1) + 流错误已收 blocks 落 transcript(S7)——夹具先行纪律兑现 (`147fb41`)


## 缺陷修复

- **security**: D9 收口——runtime::private_fs 权限加固(Unix 0600/0700, Windows no-op)钉满六类 save 写点(会话快照/SQLite/影子 git/jobs/mission/cassette) + 诊断子进程 cargo --color=never 防 ANSI 污染解析 (`aee76c6`)

- **security**: D2 收口——jobs 持久化面(events.jsonl/status.json)接 redaction——set_job_redaction_secrets 全局集,spawn 源头 label/prompt_head 脱敏,worker 写盘前过滤,测试钉死 (`336ad46`)

- **security**: 代理凭据脱敏进日志/doctor(D1) + MCP stdio 子进程凭据清洗(D3) + image key 注册(D5) + 4xx body 截断(D10)；security.dev.md 安全面审计 (`0ed240f`)

- **cassette**: Replay 匹配按 DYNAMIC_BOUNDARY 切分——静态段严格、动态段只比块数；.gitignore 忽略 fixtures/；新增动态漂移/静态漂移两测试 (`be28cd7`)

- 稳定性批次——错误分级 R2/退避 S2/压缩护栏 R4/循环熔断 S6/热重载保态 S4/steer 落录 S5/锁污染收口 D4/SlotGuard J1/ReplPlanState 聚合 D1/桥接统一 D3；调研文档 agents/ai-rust-hygiene/stability 收编 (`f1a9391`)


# heartflow 1.5.0 - 2026-10-26

## 其他

- **toolchain**: 撤回 rust-analyzer 组件——用户裁决不装非必需/旧工具，IDE 警告属外观性质接受 (`d6aca29`)


## 新功能

- 新增 spec 模式并实现迭代限制软终止 (`3c62a8d`)

- **tui**: C-1 下相——cycle_mode(Shift+Tab)/toggle_web(Ctrl+O) 键位 + 联网三态共享原子即时生效（roadmap C-1） (`49cf7fd`)

- **cli**: C-1 模式系统核心落地——spec/loop 权限档 + /mode 六值 + /web 三态 + /effort + 模式提示段（roadmap C-1） (`491b0db`)

- **api,provider**: Tool Choice + Response Format 贯通（采样战役两补遗收口） (`8cf0276`)

- **provider**: 采样参数全链贯通收尾——SamplingParams 六键 config→profile→三协议 adapter（790 测试） (`d7a1b97`)

- **cli**: /bootstrap DeepSeek 特殊优化——flash 自动选择 + 余额请求 + 上下文自动填入（真机验证） (`7b65d04`)

- **cli**: 模型自举落地——/bootstrap <provider> [model] [--reorganize]（用户点名，roadmap §C） (`1034d80`)

- **runtime**: 基准套件第一片——零依赖 hot-path harness（真实夹具输入，roadmap §9） (`eecc72b`)

- **cli**: 启动横幅加「心狭」中文像素 wordmark——同源 half-block 管线 (`f127bfc`)

- **runtime**: Compaction 改造收尾——Phase 1b 硬触发 + Phase 3b 摘要模式（roadmap §4 D4.2/D4.5） (`0989631`)

- **tui**: Per-section 泳道递送轮转落地（roadmap §11.4）——跨 section 公平轮转 + 逐条递送 + 回合中导航解禁 (`1303294`)

- **tui**: P-C 三件套落地——队列编辑面板 + guide 两栏可编辑 + mode 分流计数（roadmap §11.1） (`e98e98e`)

- **runtime**: D1.3 mission 续跑驱动器——每回合提醒注入 + 单活跃自动记账（roadmap §11.3） (`bde7a43`)

- **tui**: P-D Steer 落地——在飞回合迭代边界注入（roadmap §11.2） (`e9d63cf`)


## 缺陷修复

- **tui,jobs**: 审计修复——轮转守卫臂条目丢失 + 对账写锁纪律（复查 6156912/1303294/3294c42） (`f0e8ece`)

- **jobs**: 跨进程 job 互踩修复——pid 命名空间 + 探活对账（roadmap §4 遗留/§11.5） (`3294c42`)

- **tui**: KI-001/002——多行续行键对齐 REPL + 打断提示状态派生持久化 (`b9d2f9a`)

- **runtime**: 修复 compact 统计损坏测试的并行竞态 + clippy 未使用绑定 (`0f3ecf5`)

- **ci**: 修复发布流水线因二进制 git 依赖导致的空壳 Release (`5554faa`)


## 重构

- **cli**: 质量审计——/compact 语义修正 + 死代码清除 (`5ce7335`)

- **tui**: 三相事件循环重构(roadmap §11.0 根因锁) (`4b4e67c`)


# heartflow 1.4.0 - 2026-10-21

## 新功能

- Thiserror 2 错误类型迁移——11 枚举/2 结构体样板消除 + 跨边界 stringly 错误修复 (`43b8c9a`)

- 依赖治理——终端栈收敛至 ratatui 0.30 / crossterm 单拷贝 + dependabot 裁决 (`9ea2636`)

- 跨进程文件锁——sidecar <data>.lock + OS 建议性锁（路线图 §4 批次） (`1aeffe3`)

- 停机安全 + 长期运行稳定性（路线图 §4 批次） (`5d6f4c3`)

- Mission 账本 + scheduled-runs + 队列命名泳道（路线图 §1/§4 三项落地） (`3069a7d`)


## 重构

- 全项目代码考究审计 + u64 边界混沌测试（§4/§9 纪律落地） (`844f165`)


# heartflow 1.3.0 - 2026-10-21

## 新功能

- 落实路线图 §4/§6/§1 三批次并新增 §8 bash job 监控调研批次 (`b31983d`)


# heartflow 1.2.0 - 2026-09-25

## 新功能

- 新增聚焦模式、错误提示优化及多工具步骤展示 (`fda2515`)

- Md 渲染收窄到基本能力子集，修掉会改写命令的智能标点 (`4f61264`)

- 移除代码块语法高亮并补表格投影测试，syntect 依赖退场 (`1cb47d5`)

- 落地写入路径约束与权限门理由，修复六处静默失败 (`fa1e4e9`)

- 新增 -p 短命令与离线回放夹具，修复锁污染降级并加固质量门 (`a3227ee`)

- 新增模型目录与补全系统，重构配置与会话流程 (`197acf4`)

- 落地panic预算棘轮机制，新增脚本与8处合理panic标注 (`9573bc9`)

- 新增多配置面导出、热重载拆分与token校准能力 (`e4bfeee`)


## 重构

- 重构路径规范化逻辑以处理跨符号链接的父目录跳转 (`2e4dae6`)


# heartflow 1.1.0 - 2026-09-20

## 性能优化

- Vectorized ASCII fast path for token estimation (`82593c2`)

- Compact the session in place without full rescans (`fd6d541`)

- Glob_search honors .gitignore via ignore+globset, add tool benchmark (`6da8811`)

- Switch hf to the mimalloc global allocator (`a5bbfa1`)

- Cache syntect globally and parallelize MCP HTTP requests (`c1d1d26`)

- **runtime**: Amortized-O(1) session token estimation (`22b988f`)

- **runtime**: Cache compiled JSON-Schema validators (`2eabe38`)

- **runtime,api**: Parallel grep crawler, atomic writes, wire compression (`e9e12a6`)

- **runtime**: Serialize mutating tools; run read-only batches in parallel (`712ae6c`)

- **cli**: Mirror history incrementally under a stable conversation key (`7070b57`)

- **store**: Reuse prepared INSERTs in save_session hot loop (`2888c6f`)


## 新功能

- Geometric heart companion and incremental redaction on save (`43ff2ad`)

- Reshape attachments down to the vision grid (`71f13d7`)

- Restore sessions from snapshot plus append-only segment (`326daad`)

- Add performance regression gate script (`31a719c`)

- Suggest the closest snippet when old_string misses (`1b8f2b1`)

- Cap execute_bash output streams at 512 KB (`b6f7cf9`)

- Fold oversized diffs returned by edit tools (`f2f315b`)

- Background bash tasks log to a file; extend the tool benchmark (`dce5dad`)

- Glob_search accepts multiple globs in one crawl (globset) (`8d2de7f`)

- Export rga_available for conditional tool registration (`954219e`)

- Register search_documents only when rga exists, update search guidance (`f4f6f72`)

- Add search_documents tool backed by external rga (`ebca401`)

- **api,provider,runtime,tools,cli**: Image attachments end to end (`a984f4f`)

- **cli,runtime**: Half-block mascot, Kurosawa theme, transcript redaction (`ef7d5ac`)

- **tools,cli**: Add web_search, structure-preserving web_fetch, geometry golden tests (`a932933`)

- **cli**: Render mascot as braille dot-matrix blob, faster tick (`e8ef72f`)

- **cli**: Add ASCII/geometric mascot companion (Route A, spring-driven) (`a449b9a`)

- **store**: Add append_messages incremental tail-write fast path (`1b0d7fc`)

- **cli**: Make terminal palette overridable via theme.toml (`a8eb4c9`)

- **cli**: Unify terminal colors/layout into a single Theme source (`682c840`)

- **cli**: Replace reedline with a ratatui + tui-textarea inline input editor (`94fed8c`)

- **cli**: Add ! shell pass-through running the shared bash tool off the async reactor (`64b3dfb`)

- **cli**: Add session core state layer with follow-up queue and local guide assembly (`26c165c`)


## 缺陷修复

- Doc_search timeout-thread drain and honest truncation flag (`2e8dcd9`)

- Retry idempotent file reads once on transient OS errors (`a315239`)

- **cli**: Grok-bot mascot redesign, cursor flicker and anchor drift (`54d2979`)

- **cli**: Embed windows version resource in hf.exe (`15a3e9c`)


## 重构

- **workspace**: Extract heartflow-provider crate (`5e0c1b4`)


# heartflow 1.0.1 - 2026-09-19

## 缺陷修复

- **scoop**: Hash extraction field is find, not regex (`bb45a6b`)


# heartflow 1.0.0 - 2026-09-19

## 其他

- Harden memory clamp + replay view found in review (`69dbb52`)

- Make Ctrl+C a reliable, discoverable turn interrupt (`b464c75`)

- Make permission, todo-threshold and Design-ranking lines actionable (`f2a9da8`)

- Redact secret-named config values before injecting into the system prompt (`2b72c1e`)

- Tunable replay tail + Ctrl+D saves session and prints resume hint (`fa29cdc`)

- Lean replay view + fair memory clamping on resume (`bdc4bc3`)


## 新功能

- **cli**: Document interaction contract, exit codes, add explicit chat alias (`d60d9fc`)


## 缺陷修复

- **release**: Touch CHANGELOG before git-cliff prepend (missing on first release) (`c69a443`)

- **release**: Git-cliff prepend rejects same-file output, drop -o from CHANGELOG (`599a47e`)

- **scoop**: Checkver github expects user/repo, not full url (`a21fe06`)

- **cli**: Make --resume enter the REPL with the restored session; add -v version (`99e7760`)

- **prompt**: Align tool names to specs and advertise openmemory L79 tools (`a575181`)


## 重构

- **prompt**: Rewrite system prompt in layered natural language, drop markdown scaffolding (`6f1bdc3`)

- **cli**: Collapse resume positionals into --resume[=PATH] plus --run (`e2dd5eb`)

- Replace bounded schema checker with jsonschema crate; dedup helpers (`43192b2`)

