# 路线图设计规格（未落地）

源文件 docs/src/roadmap.md，2026-11-27 拆分。内容为原 §12-§21（434-791 行），逐字搬运、未删减。
本节收录设计定案与调研结论，均未按排期实施；落地状态以 docs/src/roadmap.md 的状态总览为准。

---

### 12. Provider 身份与凭据链完备化（2026-10-24 批次，设计规格，未落地）

**实测事故（本机，2026-10-24）**：`/bootstrap deepseek` 返回 401「令牌已过期或验证不正确」。链路还原：用户级 `config.toml` 的 `[provider]` 指向 `https://open.bigmodel.cn/api/coding/paas/v4`（model `glm-5.3`，inline api_key 在），同时 `DEEPSEEK_API_KEY` 在 User/Process 两层非空。`resolve_spec` 是**逐字段合并**：base_url 取 config 层、protocol 取 builtin、`api_key_env` 取 builtin 的 `DEEPSEEK_API_KEY`（`config.rs:544-562`）；`materialize` 里 env 优先于 inline（`config.rs:622-627`）。于是「智谱端点 + DeepSeek 环境键」被交叉成对，401 由 bigmodel 的方言返回。**key 没过期，是三件身份各自漂移**。

**现状（代码实证）**：
- 逐字段合并，builtin 只提供四个默认值（protocol/base_url/api_key_env/model，`config.rs:108-124` 与 `512-584`）；config 任意一层可静默覆盖任一项。
- 凭据二来源 env > inline（`config.rs:597-654`），但**来源信息在合并后丢失**——`ProviderProfile` 不带来源字段，调用方无法说「这把 key 来自哪个变量」。
- 预检只报模型数量（`main.rs:2608-2613`）；401 的 hint 却指向 model id 与 web search（`main.rs:2678-2684`），对 auth error 是错向。
- 分类能力已存在：`ApiError::kind()` 把 401/403 归为 `auth error`（`error.rs:57-62`）。
- 身份展示面已存在：`/model` 已打印 provider/protocol/base_url（`main.rs:2916-2937`），不必新造命令。

**设计判据（三条需裁决）**：
1. **名字即身份**：显式点名 builtin 时锁定 protocol/base_url/api_key_env 三项；config 覆盖只允许显式旗标（`--base-url`/`--api-key-env`）或自定义 `[provider] name`。逐字段静默覆盖正是混线根因。这是 breaking change，代理/网关场景必须留出口，故走「配置门控 + 版本化默认」，不硬切。
2. **凭据来源是身份的一部分**：`CredentialSource` 进 Profile，所有展示面（启动一行、`/model`、bootstrap 预检、doctor、错误分类）都打印「来源 + 变量名 + 掩码」，绝不打印值。
3. **诊断按失败轴分流**：auth error（401/403）→ 端点 host + 凭据来源 + `--token/--token-stdin` 出路；connect/timeout → base_url 可达性；404/400 → 协议或模型；网络类不再提 model id。

**数据结构（设计，未实现）**：

```rust
struct ProviderIdentity {
    name: String,
    protocol: ProviderProtocol,
    base_url: String,
    model: String,
    credential: CredentialSource,
}

enum CredentialSource {
    Env { var: String },
    Inline { file: PathBuf },
    Prompt { scope: SessionId }, // 见 §13
    Missing,                     // env 空且 inline 空，独立类型而非空串
}
```

**推进相**：P-A 身份可见（Profile 增 source 字段，启动/预检/`/model`/doctor 打印，纯加法零语义变更）→ P-B 诊断分流（按 `kind()` 重写 401 分支，补 `--base-url`/`--api-key-env`/`--token-stdin`）→ P-C 语义收敛（builtin 锁全量，`HEARTFLOW_PROVIDER_STRICT=1` 先行，下一主版本默认；旧配置由 doctor 报 override 行）→ P-D 回归矩阵（builtin × config × env × inline 的组合表测试 + 401 文案快照）。

**P-A 落地记录（2026-11-27）**：`ProviderProfile` 增 `credential_source: CredentialSource`（`Env{var}` | `Inline` | `Missing`，`materialize` 按二来源守卫填充——env 赢则 `Env{var}`、否则 `Inline`；`Missing` 仅测试/手工构造可达），`/model` 状态行新增 `key from:` 行（`describe()` 只报来源与变量名，永不打印值）。三个 materialize 语义测试钉住（env 赢/inline 兜底/inline-only 空名不泄入 Env 变体）。启动一行与 doctor 的接入留待 P-B 一并做（同一诊断文案面）。

**回退**：P-A/P-B 纯加法；P-C 挂 env 开关，关掉即回逐字段合并；`config.toml` 结构不变。

**明确不做**：不扫 keychain / 浏览器 / 其他工具 dotfiles（沿 `config.rs:598-604` 纪律）；不自动改写 `config.toml`；不做跨供应商自动择优；错误里不回显 key 的任何片段。

### 13. 提示词内参数自举（in-prompt provisioning，2026-10-24 批次，设计规格，未落地）

**需求**：一条消息内带 provider/base_url/api_key/model 即完成自举，不改 `config.toml`、不重启。既有能力边界：`/bootstrap ... --token <key>`（`main.rs:2569-2579`、`2600-2608`）与各 provider 的 env 变量。

**威胁模型（代码实证，四条泄漏路径）**：
1. **会话落盘**：保存时脱敏有两层——结构形规则（URL userinfo / Bearer / 标注 `api_key` / `sk-`、`ghp_`、`AKIA` 前缀，`redact.rs:33-96`）与启动时已知凭据的精确字面量（`main.rs:4378-4392` → `storage.rs:199-222`）。**新粘贴、未登记且不匹配前缀的 key（如智谱 `32hex.16+` 形）不被覆盖**。
2. **cassette**：`RecordedEntry` 保存 system_prompt + messages（`cassette.rs:126-143`），回放逐字比对（`:410-438`）；夹具扫描只查 `sk-` 形（§11.5）——智谱形会入库。
3. **系统提示词通道**：key 一旦进 system prompt，会随每次请求发送并被录制；§11.3 的 mission reminder 正是**追加到 system_prompt 末尾**的通道，任何 key 进该通道等于永久随行。
4. **日志/遥测/argv**：`--token` 进 shell 历史与进程参数；stderr tracing 无脱敏层。

**设计裁决**：提示词**携带**，客户端**截获**，永不上线。新增输入边界解析：`/connect <provider> [model] --base-url <url> --key <secret>`（或同义结构化围栏）在 REPL/TUI **提交前**被本地消费；命中后该行不进 messages，transcript 只留 `[connect: provider=X base=Y key=#N masked]`；key 进内存 `SecretStore`（session 作用域，进程退出即失），并在消费点立刻 `register_secret` 参与落盘脱敏。
- 语义：prompt 是命令解析面，不是上下文面。模型看不到明文；cassette / compact / 日志零暴露。
- 与 §12 合流：`CredentialSource::Prompt{scope}` 参与身份展示，bootstrap 预检复用同一套 diagnostic。
- 残余风险：用户把裸 key 粘进普通聊天行时只能靠形扫描兜底——新增智谱形（`[0-9a-f]{32}\.[A-Za-z0-9]{16,}`）与「≥32 字符、字母数字混合、无常见词」的高熵保守规则；误报以 doctor 计数呈现；漏报仍可能，故 `/connect` 路径强制「只用结构化入口」。

**推进相**：P-A 离线解析器 + 掩码投影（纯函数，可测）→ P-B 接 REPL/TUI 输入边界 + 消费点立即 `register_secret` → P-C `--token-stdin`（不经 argv）与 §12 身份展示合流 → P-D 真机冒烟（粘贴 key 后 transcript / 日志 / 会话文件 / cassette 四处零明文）。

**回退**：整条挂 `HEARTFLOW_PROMPT_PROVISION=1`，默认关；`/bootstrap --token` 旧语义不变。

**明确不做**：不把 key 写任何磁盘文件；不持久化进 mission/session；不让模型看见原文；不做 keychain；不做跨会话复用。

### 14. TUI 视觉体系（nvim 借鉴，2026-10-24 批次，设计规格，未落地）

**现状（代码实证，回答「色块都一样」）**：Theme 只有 10 个前景语义色（`theme.rs:90-101`），无背景/表面/边框/选中 token；所有 `Block` 边框走默认前景（`tui.rs:1411`/`1808`/`1968`/`2039`/`2119`/`2190`），仅权限浮层给了 accent（`:1967-1970`）；顶栏一行 spans（`:1644-1682`）、状态栏一行 spans（`:1823-1900`），都没有分区底色；banner 是三分色平面调色（`mascot.rs:272-283`）。即系统里只有「文字该是什么色」，没有「窗口/面板/状态分区是什么层」——换色相解决不了层次问题。

**nvim 三件可借鉴（机制而非配色）**：
1. highlight group 分层：Normal / StatusLine(NC) / TabLine(Sel) / Pmenu(Sel) / WinSeparator / FloatBorder——主题是「角色 → 样式」的映射表，不是散落常量。
2. 模式即颜色：状态栏底色随 mode 变，不看文字也知道处于什么态。
3. 主次与边框语法：活动/非活动分区明暗差 + 边框字符集（rounded/single/double）区分容器、浮层、分隔。

**设计**：
- Theme v2 增 surfaces：`bar_bg` / `panel_bg` / `popup_bg` / `border` / `border_focus` / `selection_bg` / `tab_active_bg` / `tab_inactive_bg`；保持「一角色一色 + 亮度阶梯」纪律，surface 由现有 Kurosawa 调色板同 hue 暗阶派生，不引第二套色相。
- ModePalette：Normal / Insert / Plan / Approval 四态映射状态栏底色与提示字形（复用现有 `●/○` 语义）。
- BorderGlyph：`rounded`（容器）/ `plain`（分隔）/ `heavy`（焦点浮层），与 `border_focus` 成对使用。
- 降级链：truecolor → 256 → 16，按 `COLORTERM` 探测；无 truecolor 时禁用 bg 色块，退回「前景 + 边框字形 + 主次明暗」三件（nvim termguicolors 同款判据）。
- 兼容：`theme.toml` 新字段全可选，缺省从现有 10 色派生并随 `hf config export theme` 输出，旧文件零改动可载。

**测试（无 TTY 可验）**：样式投影纯函数返回 `Style` 矩阵做快照断言（角色 × 状态），并断言前景/背景相对亮度差 ≥ 阈值；真机只验观感，不验逻辑。

**推进相**：P-A surfaces/border token + 派生默认 + 快照测试 → P-B ModePalette 接状态栏与权限弹层 → P-C 边框字形三档 + tab 主次 + 浮层底色 → P-D 真机陪测（四态 × 三档边框截图对照）。

**回退**：新字段默认派生自旧 10 色，等价旧观感；单项 token 可单独回退。

**明确不做**：不做 GUI/图片渲染；不做主题市场；不引第三方配色库；不改 markdown 语义色的既有映射（REPL 与 TUI 同源纪律）。

**三节执行顺序**：§12 P-A 与 §13 P-A 可并行（都是纯加法 + 纯函数）；§14 P-A 独立；P-C 语义收敛与 P-D 真机均须用户裁决/陪测。


#### §14 现状复审（2026-11-30 文档审计，未动代码）

设计稿的代码实证是 2026-10-24 的，一个多月来 TUI 结构与视觉面都有演进。逐项复核结论如下，行号以本次审计为准；原诊断的核心判断**全部仍然成立**，但锚点与清单需要整体换血。

**结构性漂移（原锚点全部失效）**：`tui.rs` 单文件已拆为 `tui/` 目录（`mod.rs` 状态与事件、`render.rs` 全部绘制、`stream.rs` 驱动循环、`fold.rs` 折叠、两个测试文件）。原稿引用的 `tui.rs:1411/1644-1682/1808-1900/1968/2039/2119/2190` 无一存活；mascot 的锚点（`mascot.rs:272-283`）也因 banner 重写失效——现为 `draw_banner`（REPL 启动时 14 帧动画，`main.rs:1147`）。

**Theme 复核（`theme.rs:93-135`）**：字段已从 10 个扩到 **15 个**——原 10 语义色之外新增 5 个语法 token（`syntax_kw/str/comment/num/type`，围栏代码高亮在 10-24 后落地）。全部仍是前景语义色，**零 surface/border/背景 token**；默认仍是 Kurosawa 单调色板字面量。§14 的核心诊断——「只有文字色，没有分区层」——在 token 层面未变。`Theme::load`/`reload`/`generation`（热重载）与 `theme_file_paths`（双层覆盖）与设计稿假设一致。

**边框与浮层清单（`tui/render.rs`，2026-11-30 实点）**：六处 `Block`——输入编辑器 `input_block`（:6，默认前景边框 + 键位提示标题）、transcript（:408-412，muted 边框）、四个浮层 permission（:576）/guide（:646）/queue（:727）/help（:797）全部 accent 边框。全仓无 `BorderType`/边框字形使用（默认直线），无任何 `bg(` 背景使用。原稿只点名权限浮层有 accent——现在是**四个浮层长得一模一样**，P-C 的「焦点/常态区分」有了明确的目标清单。

**10-24 之后新增的视觉面**（原稿不存在，P-A token 清单需覆盖）：多 section 的 `Tabs` 条（accent+BOLD 高亮、muted │ 分隔，无 active/inactive bg）；顶栏 `render_header`（身份行 + 右对齐 context budget，单行 spans 无底色）；guide/queue/help 三个新浮层；`frame_budget_ms`（`stream.rs:91`，绘制合帧预算——任何更重的视觉层必须尊重它）；focus 模式（`/focus`，`editor.rs:821-844`，REPL 专属：藏 mascot + 最小 chrome，TUI 无对应面）。mascot 伴侣在 REPL 编辑器提示行（`editor.rs:1545`），TUI 不渲染 mascot。

**Markdown 双投影（KI-006 锚点刷新）**：ANSI 投影 `HeadingStart` 在 `markdown.rs:387`（前缀 bold+heading 色，**标题文本保持素色**），ratatui 镜像在 `:832`（前缀 BOLD，文本素色）——「标题文本无样式」仍准确，两投影注释约定未变。REPL 流式块缝的 `trim_end()` 在 `render.rs:251`（原 248-253）。KI-006 修复方向①②的机制描述无需修订。

**`.design` 资产盘点（`gitmine/heartflow-ui-optimization.design/`）**：`colors_and_type.css` 已带验证报告（validation-report.json passed），token 与现有 Theme 语义色**一一吻合**（success #8FBF6A=苔、error #E14B63=绯、warning #E8B44A=金箔、info/accent #5588EE=乱・蓝旗），并提供了现成的 surface 阶梯——background #0D0F12 / card #16191D / popover #1A1D22 / border #2A2E35。**一处需用户裁决**：这套 surface 是中性暗灰，而 §14 纪律写的是「surface 由 Kurosawa 调色板同 hue 暗阶派生」（带暖色调的暗阶）。两条路都通：直接采纳中性阶梯（更冷静、与资产一致、零设计成本），或按原纪律派生 Kurosawa 暗阶（保色彩世界观，需设计一步）。P-A 开工时定即可。

**相位修订建议**：P-A 不变形（token + 派生 + 快照测试），但 token 清单按上面新增面补全（tabs 两态、浮层底色、header 底色），并把「中性 vs Kurosawa 暗阶」作为第一个决策点。P-B（ModePalette）新增一个前置：TUI 状态栏**今天不显示 mode**（mode 只经回合上下文注入提示词），要「模式即颜色」得先把 mode 上状态栏。P-C 目标明确为四浮层分档 + tabs 主次 + 边框字形三档。P-D 不变（真机陪测）。全部离线可测的边界不变：样式投影纯函数快照 + 前景/背景亮度差断言，真机只验观感。
#### C-1. 模式系统四态 + 采样参数面（2026-10-24 用户点名设计，采样管道实现中，模式分相落地）

用户要求的四模式（Tab 切换）、采样参数、强度显示、联网开关，分层设计如下。

**采样参数**（实现中，子代理执行）：config `[provider]` 新键 temperature/top_p/top_k/frequency_penalty/presence_penalty/seed → `SamplingParams` 共享体 serde(flatten) 进 MessageRequest/ChatRequest → 三协议 adapter 贯通（responses 仅 temperature/top_p）。全 None 时请求 JSON 逐字节不变（cassette 夹具仲裁）。**beam search 不适用判决**：chat API 解码在服务端，num_beams 是本地推理概念——如实记录不实现。**补遗（2026-10-24 用户核对发现的遗漏，并入采样战役）**：① **Tool Choice**（auto/required/none）——API 基础设施已在（ChatRequest.tool_choice + ChatToolChoice，当前硬编码 Auto），缺 config 键 `[provider] tool_choice` 贯通；② **Response Format**（json_object/json_schema 强制输出）——ChatRequest 尚无该字段，需加 `response_format` 贯通；两者与 SamplingParams 同战役补齐。③ **强度级别集更正**：/effort 取值按用户点名扩为 **none（关）/ low / medium / high / max（深推理）**——模型相关映射（DeepSeek/GLM 各自支持子集，不支持的态度诚实降级），非早前写的固定三档。**第二个 TUI 判决：不需要**——参数属配置面（config + `hf config export`），TUI 加参数浮层是界面税；强度用状态行显示（见下）。

**四态模式**（同构复用：全部建立在现有 permission-mode + 系统提示段 + 工具过滤三件套上，不造新机制）：
- **agent** = 现默认（workspace-write/full）——已存在。
- **plan** = 现有 plan 权限档（写门禁到 `.heartflow/plans/*.md`——正是「不能动已有文件但可写想法」）；「省 token 强约束」补一段 plan 系统提示（禁读大文件、答案直给）。
- **spec（自研新范式）**：网络搜索先行（web 工具保留）→ 产出 spec 文档（写门禁到 `.heartflow/specs/*.md`）+ task/todo 列表（todo_write）→ **不实现**。落点 = plan 档的姊妹权限档 + 「先搜后写」系统提示段 + spec 模板。与 §1 的 `/guide` 三段草稿同族。
- **loop（hermes/harness 闭环，按研究定案）**：网络研究定案 = Anthropic generator-evaluator 循环 + Hermes 闭环（持久记忆→执行→自纠→避坑）。**本仓积木已全**：mission 账本（四态+判据+预算）+ 自动记账（§11.3）+ 续跑 nudge + full 权限 + MEMORY.md 避坑注入 + 停机守卫（double-Ctrl+C 仍可达）。loop 模式 = full 权限 + mission 自动续跑驱动（判据未满足即自动下一回合）+ blocked 三连检测停机。**分相**：等当前批真机测试后再建（它是权限最高的模式，需要测试过的基础）。
- **Tab 切换判决**：Tab 已绑 toggle_fold——模式轮换用新 keymap 动作 `cycle_mode`（默认 **BackTab/Shift+Tab**，可重映射），折叠保持 Tab。轮换序 agent→plan→spec→loop。**✅ 已落地（2026-10-24）**：keymap 动作 `cycle_mode`（BackTab）+ `toggle_web`（Ctrl+O）入默认键位与可重映射面；drive_loop 消费（mode 走 `set_section_mode_policy` 泛型策略热切换 idle-only，回合中按键诚实提示完成后再切；web 走共享 AtomicU8 即时生效）；App 暂存→loop 消费的两段式与 take_submit 同构。**✅ 已落地（2026-10-24 C-1 末相）**：`/spec <goal|approve [path]|end|status|list>` 镜像 `/plan`——预留 `.heartflow/specs/` 路径、研究先行 brief、`SpecPrompter` 硬门禁、三选确认 overlay（立即执行→复用 plan 任务循环 `run_task_loop` + 反射沉淀；取消→留盘后可 `/spec approve <path>` 再执行；添加修改→`inquire::Text` 回收修订回合再审）；loop 自动续跑驱动 `crates/cli/src/autopilot.rs`——单一 active mission 判据未满足即自动下一回合（`complete` 前置门禁：机械判据复验/WeakOnly 停机），失败回合计 blocked claim（`mark_blocked` 三连翻 Blocked 停机），Ctrl+C 中断停机，硬上限 64 回合防失控。`TurnOutcome` 增 `interrupted` 区分 Ctrl+C 与真错误。
- **思考强度**：reasoning_effort 已在 profile 贯通到请求；补 `/effort [low|medium|high]` REPL 命令（镜像 /model 重建）+ TUI 状态行显示（chrome 扩展一字段）+ keymap `cycle_effort`（默认 Ctrl+E）。
- **联网开关（开/关/本地，2026-10-24 用户细化）**：工具面过滤——开=web_search/web_fetch 正常；关=从工具集剔除；本地=web 剔除但保留 doc_search（rga 本地文档/知识库检索，clone 仓库研读属本地读）。**plan 可搜索**（用户更正：plan 也保留 web）。shape = build_runtime 时的工具注册过滤 + 模式默认值（spec 开、loop 开、plan 开、agent 开；用户可 `/web on|off|local` 覆盖）。**界面显示**：联网态与思维强度一起进状态行（如 `web:local · effort:high`），并配 keymap 动作（联网建议 Ctrl+O、强度轮换 Ctrl+E，均可重映射；Tab 已被补全/折叠占用不参与）。
- **spec 执行确认流（用户细化）**：spec 文档写好后**展示在界面上**（overlay 预览全文），并询问三选：**立即执行 / 取消 / 添加修改（type something）**——用户可改文档或附加内容，agent 结合情况合理修订 spec；已完成的 spec **不必立即执行**，可留在 `.heartflow/specs/` 由用户后续在 spec 模式选择执行。**模式纪律**：其他模式（agent/plan/loop）下要求做 spec 工作时，agent 须提示「这是 spec 模式的工作」并拒绝越界执行（模式职责不串）。
- **粘贴截断缺陷**：见 known-issues.md KI-003（bracketed paste 已启用仍截断——终端未回传粘贴标记假设，待实机复现）。

#### C-2. 本地小模型赛道 + 工具输出清洗（2026-10-24 用户构想批次，取舍归位）

用户构想六束，逐束取舍（网络检索定案）：

- **ONNX/小模型赛道（新开，评估项）**：用户构想——hf 可调用**大模型 + 非 LLM 的 ONNX 小模型**（翻译/OCR/NLP/图像语义），场景样例：一个英文词 + 几个候选翻译，小模型做语义优选、JSON 规范输出、直接替换执行，大模型只做监督。**取舍**：① **Ollama 接口零新代码**——其 OpenAI 兼容端点 + 本仓 openai-compatible provider + 回环防代理保护天然齐备，`/bootstrap ollama http://localhost:11434/v1` 即用（文档化即可）；② **ONNX 直连（ort crate）是评估项**：绑定重、模型分发（OCR=检测+识别双模型、embedding、NER 各一套）与「翻译优选」场景的收益需先以单实验验证（用 ollama 跑 embedding/翻译小模型替代 ort，零绑定成本先试场景价值）；③ **大小模型协作模式**（小模型快速分类/评分出 JSON、大模型监督裁决）记为模式设计资产，与 spec/loop 同族——小模型做「快而糙」，大模型做「慢而对」；④ **ds4 引擎本体不采维持**（Metal/CUDA 重栈判决），但其「引擎内部压缩与洗涤」的方法论已在 §4 compaction 七相落地。
- **向量/重排序接入设计（2026-10-24 网络研究定案，用户点名「不堵塞」为第一约束）**：
  - **两条接入路**：① **Ollama REST**——embeddings 端点原生（nomic-embed-text/mxbai-embed-large/Qwen3-embed），重排模型覆盖不全（上游 issue #17129 活跃）；② **fastembed-rs**——进程内 ONNX（dense/sparse/multivector + TextRerank cross-encoder），HF tokenizers，重依赖评估项。裁决：**先 ① 后 ②**——零绑定成本试场景，fastembed 的 TextRerank 作重排补位候选。
  - **非阻塞架构（本仓积木直配）**：小模型推理走 spawn_blocking/专职 worker **旁路通道**——与 JobRegistry + SteerMailbox 同构，结果以注解/工具结果落回，**大模型热路径永不等待**。2026 业界收敛趋势正是此形态。
  - **五用例（映射已录项）**：① 长期记忆语义检索（C 组「向量记忆」具体化：MEMORY.md/sessions 建 embedding 索引，语义召回增强/替代 FTS5 trigram）；② 翻译优选（用户点名场景）；③ §2 搜索结果 embed-then-rerank 两段式（Cursor 同款）；④ C-2 双轨清洗的相关性打分；⑤ 代码库语义索引——Cursor 架构（AST 分块 + Merkle 增量同步 + embeddings）与 §10.8 tree-sitter 判决联动。
  - **vendor 特色借鉴**：Cursor（AST 分块 + Merkle 增量同步 + 两段式重排）、Continue（embedder/reranker 全可配置全本地最彻底）、本地 RAG 作 **MCP 工具**暴露（检索旁路通道的工具化形态，与 §10.3 MCP host 判决合流）。
- **工具输出清洗（双轨制，采纳）**：省 token 清理 vs 保障原始——**呈现层/上下文层清洗、原始层保底可回取**（本仓 expand/fold 工具输出折叠机制已备双轨骨架）：① ✅ `!CMD` 与 bash 捕获输出统一 **ANSI 剥离 + NO_COLOR=1 注入子进程**（KI-004，防御性净化；2026-10-24 落地：`strip_ansi` 剥 CSI/OSC/charset 序列，前台捕获边界净化，后台 sidecar 存原始，真机验证）；② ✅ 网页内容正文提取（去导航/标签/脚本——readability 层；2026-10-24 落地：`html_to_markdown` SKIP 扩容 nav/header/footer/aside/form/iframe 整块剔除 + `collapse_link_runs` 链接簇折叠（≥4 连续链接主导行→单行标记，句法标点判据保护正文带链接句），零新依赖；真机验证 DeepSeek 定价页无导航残留）；③ md 过度符号压缩（表格/链接转紧凑形，原始可展开）；④ 剥离仅进上下文，磁盘 transcript 恒存原始（后台日志已保原始，前台工具边界的完整双轨待 ContentBlock 双版，现阶段原始保底 = checkpoint + 后台日志）。
- **其他 AI 调用 hf**：判决已录（§10.3 loopback MCP host 按需采纳）+ **现状已可用**：`hf prompt --json`/pipe 模式即 CLI 工具形态（rg/edit/diff 同类），MCP host 是把「全套工具面」暴露给外部 agent 的升级路径。
- **LSP/tree-sitter/ast-grep**：§6 写后诊断（cargo check）已落地；**LSP 不采维持**（进程寿命+误报治理是另一量级，用户对误报污染上下文的顾虑正是当年判决依据）；**ast-grep 轻采纳**——已装则经外部工具注入机制（prompt.rs render_external_tools）天然可用，零代码；**tree-sitter 自研集成缓**（依赖评估，等结构定位真实需求）；语法高亮（edit 工具）缓——markdown IR 管线可扩展非核心。
- **nushell 借鉴**：轻采纳——工具输出的**结构化形态**（JSON mode 可选）与表格渲染可取；nushell 语言本身不实现。
- **搜索/爬虫/正文提取**：§2 已有判决（MergeSearch provider 链 + crawl 工具），本轮补：readability 正文提取并入 web_fetch 清洗双轨。
- **测试异常自动分析**：§6 写后诊断已是雏形（cargo check 失败自动回注）；扩展 = loop 模式相（测试失败 → 自动分析回合）。
- **管道能力**：已具（`hf prompt`/pipe/`--json`/cassette 录放），增强随 §2。

### 15. Agent 循环本体借鉴：凭据自动发现 + 停机保险丝 + 后台任务 + 压缩护栏（2026-11-20 批次，设计规格，未落地）

**来源**：`folke/zaly`（folke，TS 终端 agent）+ `tontinton/maki`（Rust）+ `openai/codex`（Rust），本地克隆 `gitmine/{zaly,maki,codex}`（浅拷贝，不入库）。**全文（含 文件:行号 证据、B/C 档判决、长任务四层保险丝汇总）见根目录 [agents.dev.md](../../agents.dev.md)**，此处只锁方向与落点。

**A1 · 环境变量自动发现凭据（零配置启动，用户点名）**：builtin 表 `api_key_env: &'static str` 升格为复数名单 `api_key_envs: &[&str]`（对齐 zaly `provider.env: string[]` 语义，`auth/manager.ts:242-249`）；`resolve_spec` 的无显式配置分支改为按固定文档化优先级扫描名单、首个非空命中构造 Resolved spec；`CredentialSource::Env{var}` 进 Profile（与 §12 P-A 合流）；doctor 报「检测到 X 凭据但 provider 配置为 Y」（§12 混线 401 的预防面）；抄 codex `env_key_instructions`（`model-provider-info/src/lib.rs:171-175`）给 builtin 加凭据缺失指引文案。落点 `crates/provider/src/config.rs`。**不做**：keychain/其他工具 dotfiles 扫描（沿 `config.rs:598-604` 二来源制）、`!command` bash 凭据求值（第三来源破坏可审计性）、跨供应商择优。

**A2 · StopPolicy 停机保险丝（zaly `stop.ts` 全表）**：token 预算、连续工具错误熔断（成功清零）、同参重复调用检测（`name\0params` 哈希：连续 3 次 + 窗口 10 内重复 4 次双臂）——补进 §4 停机矩阵；现有 loop 64 回合上限只是第一根。

**A3 · 后台任务 + heartbeat（zaly `tasks.ts`）**：工具超 grace（10s）转后台注册表、占位符结果、`task_poll/stop/list` 工具面、task-done 注入 system 消息、心跳注入 running 清单。是 §1 监工-工人的前置件；`bash` 工具率先 Streamable 化。

**A4 · Wakeup hint 不蒸发（zaly `agent.ts:396-430`）**：被提前唤醒取消的 wakeup，hint 折叠为 `status="cancelled"` system 消息随下一注入落地；取消时机精确到 idle/paused→streaming 外部迁移。适用于 loop autopilot 续跑与 `/queue` 泳道。

**A5 · 压缩护栏补强（三仓合流）**：保护尾按字节预算 64KiB 而非条数（maki `compaction.rs:29-32`，条数制被单个巨型 MCP dump 打爆的教训）；背景压缩先行 0.9/同步 0.95 双阈（zaly `agent.ts:479-503`）；同会话同尾消息压缩尝试去重 + ≤N 上限；摘要附确定性文件/bash 使用表直拷（`compactions.ts:98-108`）。全部在 §4 七相内做，不动存储层。

**A6 · 取消传播（maki `cancel.rs`）**：Drop 触发 + TOCTOU 双检 + Weak 子链传播（无后台任务、子 drop 自然出链），对接 P2 并发模型的 token 取消传播。

**A7 · 子代理治理**：深度达上限**滤掉 spawn 工具**而非报错（zaly `agent.ts:176`，模型看不见工具就没有错误路径）；总量与深度分开计（codex `registry.rs`）；子→父转发只带纯文本不带 reasoning/工具轨迹（`swarm.ts:234-245`）。

**A8 · 会话事件上下文化**：统一 notify 队列，模型切换/凭据来源/压力档位折成一条 system 消息注入（zaly `agent.ts:372-378`），是 §12 身份可见在对话内的投影。

**落地顺序建议**：A1（函数级，最高性价比）→ A2 → A5①（一行常量级）→ A6（对接 P2）→ A3（§1 前置件）→ 其余按需。**明确不做**（C 档全文见 agents.dev.md）：双运行时测试矩阵、Lua 插件层、强制单一 wire 协议、daemon/cloud 产品面。

**批次二补录（2026-11-20 晚，goose / gemini-cli / aider，证据见根目录 agents.dev.md 批次二节）**：
- **随既定相顺手带**：retry 指数退避加 ±30% 抖动（gemini `utils/retry.ts`，ST-2 落地时一行）；`hf prompt` 管道模式按 `ErrorKind` 派生退出码（goose `ExitOnError` 思路，R2 已有分级）。
- **新增候选方向（只记录不执行）**：StopPolicy 第三臂——纯文本诵经检测（gemini `ContentChantingDetector`，hf 现在只盯工具调用）；scheduler 启动时清理崩溃遗留的 stale running job（goose `crates/goose/src/scheduler/`，长任务崩溃恢复，ST-5 候选）；keyring 双后端 + env 覆盖通道（goose `config/base.rs`，随 A1）；写类工具前 checkpoint 覆盖审计（gemini；hf checkpoint.rs 已有基建）；用户仓库自动提交纪律（aider，需显式开关，侵入性高）；fallback 模型链（gemini 429 切备用，随 A1/§12 有 provider 池后评估）；压缩自校验轮（gemini，D4.5 后评估）。
- **大件只记录**：repo map（aider `repomap.py`，tree-sitter 符号图 + PageRank + token 预算，长任务跨文件全局视野，需独立批次）。
- **不投入**：LLM 循环裁判（多模型基建成本不符）、多级编辑格式梯子（hf 工具协议单一）、压缩双阈值（HalfWindow 已等价，goose `context_mgmt/mod.rs:29,136-141` 佐证）。
- **§1 子代理素材补充**：goose lead-worker 的 `AbortOnDropHandle`（tokio-util 现成件）+ spawn 信号量并发闸 + 独立 Session 模型，落地时采纳。

### 16. 自身稳定性重构：回合循环止血四相（2026-11-20 批次；R2/R4/S4/S5/S6 非流式部分**已落地**，ST-0/1/2 流式部分仍待夹具）

**背景**：用户实测「任务进行中不能长期稳定运行，会意外重置」。**全文（含代码实证、已排除嫌疑清单、重构方案、验收标准、落地记录）见根目录 [stability.md](../../stability.md)**，此处只锁根因与分相。

**根因清单（源码实证）**：S1 流中挂断零防护（`api/client.rs:263` `chunk().await` 无 idle timeout、无 mid-stream 重连，`drive_stream` 任一错误 → 整回合死）；S2 autopilot 停机判据无错误分级（`autopilot.rs:106-127` 任意失败计 blocked claim，3 连 → mission 持久 Blocked——瞬时网络抖动即可杀死长任务）；S3 压缩护栏默认全关（`hard_trigger: false` / `tail_budget_tokens: 0`，`compact.rs:481-484`，二次 overflow 无降级路径）；S4 config 热重载清 planning/speccing 标志（`main.rs:1036-1040`）；S5 steer 静默蒸发（每回合新 mailbox drop 未消费 steer，`conversation.rs:560-565`）；S6 无 StopPolicy 三保险丝（token 预算/连续工具错误/loop 检测）；S7 流错误丢弃已收 blocks（error 分支不进 transcript，`conversation.rs:717-743`）。

**重构方案**：R1 传输层韧性（idle timeout + 步级重试 ≤2 + blocks 落 transcript）→ R2 错误分级贯通（`RuntimeError.kind` 替换字符串嗅探，autopilot 按类分级 + 退避续跑 + Blocked 恢复路径）→ R3 输入零丢失（steer 回收 + 模式标志单一事实源）→ R4 压缩默认值翻转（窗口模式默认启用 tail budget + 硬触发两级降级）。

**分相路线（依赖排序）**：ST-0 先录三个流故障 cassette（断流/idle 超时/overflow 二连——**先录夹具再动流式路径**是既有铁律）→ ST-1 错误分级 + idle timeout + blocks 落 transcript → ST-2 步级重试 + 压缩两级降级 → ST-3 autopilot 分级 + 退避续跑 → ST-4 steer 回收 + StopPolicy。验收 = 夹具全绿 + 真机长任务 soak。

**落地进度（2026-11-20 第二批，非流式路径，clippy 零 error + workspace 测试全绿）**：R2 已落地（`ErrorKind` + `classify_stream_error` 唯一字符串匹配点 + `TurnOutcome.error_class`，turn.rs 嗅探已删）；S2 已落地（transport 类退避 30s→2m→8m 不计 blocked streak，3 次耗尽记 1 claim）；R4 已落地（窗口模式 tail budget `min(32k, window/8)` + hard trigger 默认开，env 双向覆盖）；S6 已落地（新模块 `runtime/src/stop.rs` 双臂 loop 检测 + 连续 8 批全错工具熔断，端到端测试钉死）；S4 已落地（热重载重放 policy 交换，不清标志）；S5 已落地（终回合 drain steer 入 transcript）。**未动**：S1/S7/R1（流式，夹具铁律——注：第三/四批已补 idle timeout 与 blocks 落盘，见 stability.md §7/§8）、Blocked 恢复路径（`/mission resume` 已有，2026-11-21）。

**续批（2026-11-27，长任务韧性治理，全部离线可测、TUI 项挂冒烟清单）**：
- **错误分类结构化（§12 P-B 提前落地）**：`AgentEvent::Error` 增 `kind` 字段（serde default 保旧夹具回放），三 adapter 从 `ApiError` 变体直接映射（`structured_error_kind`），runtime 优先结构化、`classify_stream_error` 退化为兜底；兜底层同时三层化（重试耗尽 → 权威状态码 → 文本标记 → 独立数字，排除 line/column 序数与 ID 内数字误判）。消除「新 provider 措辞不识别 → 误分类 → autopilot 误计 claim」事故面。
- **悬空 `tool_use` 毒化会话修复（P0）**：熔断/流错误/取消收尾点补记 `[not executed]` 结果 + `repair_tool_pairing` 双向安全网——此前一次熔断后该会话每回合被 provider 400 拒绝。
- **D1.2 双半边补齐**：① 驱动半边——`budget_stop`（REPL/TUI 三处）预算耗尽停 autopilot（mission 保持 Active 供提额）；② 回合半边——`set_turn_token_budget` 回合内软着陆保险丝，双宿主从账本武装（`mission::turn_token_budget`），自主驱动超支钳制在单次软着陆内。**StopPolicy 的 token 预算臂就此结案**（以 mission 预算为口径，非全局常量）。
- **台账清账**：C1（流错误已收 usage 入账）、C3（被拒/无效批次计入熔断）、C4（摘要边路响应取消）全部落地；reflection 回注闭合学习环（任务环 fresh context 注入最近 2 份复盘，`plan.rs::reflection_seed_note`）。
- **TUI autopilot S2 补齐**（挂真机冒烟）：传输退避定时臂 + 真失败 blocked claim + nudge 走 section 队列轮转；三层重试叠加维持现状并记录最坏墙钟（≈1.75h 到 Blocked，全程可停，见 stability.md §9）。KI-005 登记 TUI schedule 永不触发的缺口（待与 S2 同批陪测修复）。

**明确不做**（本批）：后台任务注册表/wakeup/子代理（属扩容，等止血四相验收）；不重写 run_turn 为状态机（P2 一并做）；不动分层边界、不新增依赖。


### 17. 子 agent 竞态编辑保护（2026-11-21 批次，调研定案，未落地）

**背景**：并发审计（2026-11-21）确认跨执行体编辑竞态缺口。jobs 的 `JobRunner` 各建独立 conversation（own session、own client，jobs.rs:145-159）与前台 turn 并发跑，最多 `slots` 个 worker 同时工作；单 turn 内写工具虽已串行（`execute_tools` 读写分组），但**跨执行体零防护**——前台 turn、多个 job worker、甚至两个 hf 进程可同时编辑同一工作区文件。

**根因清单（源码实证）**：E1 `edit_file` 是 read→modify→write_text_atomic（file_ops.rs:347-402），读改写窗口无锁，并发时 last-writer-wins **静默丢编辑**，且 `old_string` 唯一性检查基于可能已过期的读取；E2 `write_file` 全量替换语义，并发即丢更新（语义上可接受，但需知会模型）；E3 `apply_patch` 多文件批量同理；E4 `filelock.rs` 明确只护 durable stores（schedules.json/mission/job status/queue.json），不覆盖工作区文件；E5 `checkpoint::maybe_snapshot_cwd` 在每个写工具入口触发，并发写时两线程可能同时拍快照（次级）。

**方案（2026-11-21 网络调研后修订为三层设计，业界对齐：Claude Code subagent `isolation: worktree` 官方机制、CAID 论文 arxiv 2603.21489 的 per-engineer worktree+merge、社区 blockedBy 任务依赖排序、agenthold/agent-coherence 的 write_cas 乐观并发）**：

1. 第一层（始终开启，E1-E2 落地）：悲观逐文件 advisory 锁。`edit_file`/`apply_patch`/`write_file` 的整个读改写临界区套 `filelock::with_exclusive`，锁文件集中放 `.heartflow/locks/`（目标路径哈希命名，避免工作区散落 `.lock`）。OS advisory 锁天然覆盖双 hf 进程与非 git 目录（worktree 隔离做不到这两点，故此层不可省）。`apply_patch` 批量按排序顺序逐文件加锁避免死锁，绝不嵌套批锁。
2. 第二层（可选增强，随 E2 落地）：锁内写前重验内容 hash（CAS），捕获绕过协调面的写入（用户编辑器、git 操作、其他工具）——锁与 worktree 都探测不到的盲区。mismatch 返回类型化冲突「文件已被并发修改，请重读后重试」，由模型侧重读重试，不自动合并。
3. 第三层（独立演进项，E3 后评估）：git worktree per-job 隔离。git 仓库下 jobs 可选 per-job worktree（对齐 Claude Code `isolation: worktree` 语义），编辑冲突从静默丢失变成 git merge 冲突，由集成点收编。代价：分支生命周期管理、checkpoint 语义按 worktree 变化、untracked 文件不共享（node_modules 级目录需重建）、非 git 目录自动降级回第一层。重度并行（slots 多、任务粗粒度）时收益才显著，属扩容项。
4. 明确不入工具层：blockedBy 式文件所有权分区属提示词纪律（模型自守），非强制机制；`write_file` 保持全量替换语义不引入合并。

**分相路线**：E1 锁基建（locks 目录 + 包装函数，纯函数可测）→ E2 三工具接入临界区 + hash 重验 + 竞态测试（两线程同 edit 同文件，断言两次编辑都生效且无静默丢失；外加绕锁写入的 CAS 冲突测试）→ E3 checkpoint 去抖 → E4（评估后决定）per-job worktree。验收 = 竞态测试在 `--test-threads` 下稳定全绿 + 双 hf 进程手工编辑验证。

**明确不做**：不做多文件原子事务、不做 CRDT/内容合并、不锁读工具（读脏页由 checkpoint + 重读兜底）。


### 18. 会话回溯、自动命名与任务调度治理（2026-11-27 批次，网络调研定案，未落地）

**背景（用户提出三课题）**：① 任务要有计时/并行不阻塞——等待并行任务时不得堵死主流程；② 历史会话、用户输入、之前的回答要不要以轻量接口暴露给 agent 自行调用回溯；③ 会话像豆包一样取大标题命名，子任务可存档/调取，以轻量方式提供给 agent。

**现状盘点（源码实证）**：
- 检索后端**已存在**：`heartflow-store`（SQLite + FTS5 trigram，CJK 免分词）已覆盖全部历史会话的全文检索、token 用量分析（`store/src/lib.rs`）；`hf search` CLI 子命令已接——**但只是操作者命令，不在 `mvp_tool_specs` 工具面**，agent 自己无法调用。
- 会话：快照 + 活跃段 + 压缩归档（`sessions/<id>.json` / `<id>.jsonl` / `archive/<id>/`；段写入端待 P1）+ `/sessions [F]`/`/open N|TOPIC`（以**开场消息主题**截断为名，无生成式标题）。
- 任务：jobs 已有 wall-clock watchdog（默认 30min）+ slots 并发 + timeout 事件（jobs.rs:488-527）；bash 工具有 `timeout` + `run_in_background`；mission criterion 有 `CRITERION_COMMAND_TIMEOUT`。~~缺：前台命令超时**转后台**语义、任务耗时在 UI 的显式呈现~~（2026-12-01 S3 批补齐，见 A1/A2 ✅ 标注）、TUI 的 schedule drain（KI-005）。
- 记忆：reflections 是 plan 环专属自动注入；无 agent 自主的跨会话 memory 工具。

**外部对标（2026-11-27 调研，官方文档优先）**：
- **Claude Code**：前台命令到 timeout **自动转后台**而非终止（`CLAUDE_CODE_DISABLE_BACKGROUND_TASKS=1` 可关），后台完成后通知主循环；`parallel()`/`pipeline()` 工作流中单个 agent 失败置 `null` 续跑不阻塞整体；MCP 请求双层超时（连接 + 首字节，取 60s/tool timeout/`MCP_TIMEOUT` 最大值）；subagent `isolation: worktree` 并行隔离。
- **Cursor Cloud Agents**：每 agent 独立 VM 并行无人值守；planner/worker 角色分离流水线（planner 探索并出任务，worker 只管完成不协调）；生产编排用 Temporal（持久化、超时、重试、断点恢复）。
- **Manus**：文件系统是终极上下文——外部化记忆层，压缩必可恢复（URL 留、正文可丢）；todo.md 持续重写把目标推进到注意力末段；工具用 **masking 不增删**（保 KV cache，避免中途改工具定义打爆缓存）。
- **Anthropic Memory tool**（官方 API 工具）：客户端 `/memories` 目录，agent 跨会话 CRUD 记忆文件；新会话开局自动读记忆恢复完整状态，不用重探重推。
- **Claude Agent SDK**：会话 JSONL 自动落盘 + `SessionStore` 接口（append/load + 4 可选方法）+ 官方 session browser cookbook——会话管理是「产品的另一半」。
- **会话自动命名**（豆包/ChatGPT 同型，pi-session-rename 实现可考）：首条用户消息 → **独立 best-effort 后台小模型请求**生成 3-8 词短标题；请求退出 prompt caching，不污染主对话缓存，不阻塞主回合。

**设计定案（三面，全部轻量、复用现有存储）**：

1. **任务计时与并行不阻塞（A 面）**：
   - ✅ A1 前台转后台（对标 Claude Code；2026-12-01 落地，`bash.rs::execute_foreground`）：bash 前台命令到 wall-clock timeout **不再杀树**——partial 输出留作证据，reader 线程/子进程移交 detached finalizer 续收进 bg log，status sidecar 走既有 `BackgroundTaskStatus`（`running`→`exited`+exit code），工具结果附通知教模型 `read_file` 轮询 sidecar；`return_code_interpretation="timeout_backgrounded"` + `assistant_auto_backgrounded=true` 可程序化识别。idle hang（挂死）仍杀树——挂死不是慢。`HEARTFLOW_BASH_TIMEOUT_BACKGROUND=0` 回退旧杀路径（tree sweep 测试锁定）。实现注意：前台等待从 tokio `timeout(join!)` 重写为 std 线程 wait+`recv_timeout`（块内转换要求 reader 线程存活保管道不破）；sleep 类例外未做（转后台对等待型命令无害且轮询契约已教，保持契约单一）。
   - ✅ A2 计时呈现（2026-12-01 落地，第一层）：REPL `ToolResult` 行与 TUI 状态条**已有**单工具耗时（`AgentEvent::ToolResult.duration_ms`，executor 计时早就在）；本批补 **TUI transcript 行**——`Item::Tool` 增 `duration_ms` 字段，头行渲染 `· \`bash\` done (2.3s)`，滚动可见不被状态条覆盖。job/mission 剩余 wall 预算呈现仍缺（watchdog 已有，缺的是把剩余时间给人看）。
   - ✅ A2 第二层（2026-12-01 同日补，本批）：wall 剩余预算呈现落地——`/mission` 列表行与 `show` 的 usage 段带上限对照与「wall remaining」行（`slash.rs`，`format_wall_ms` 助手）；TUI loop 驱动在剩余 wall 降至 cap 的 25% 时一次性提示（`autopilot.rs::wall_budget_low` + `tui/stream.rs` warn-once 集合）；测试 `wall_budget_low_only_when_a_cap_exists_and_is_nearly_spent`。
   - ✅ A3 调度不堵主循环——TUI 侧（2026-12-01，KI-005 tick 臂，commit `535fb0e`）；REPL 侧（2026-12-01 本批）：编辑器 mascot idle tick 挂 idle 回调（`editor.rs::read_line` 增 `idle: &mut dyn FnMut()` 参数，poll 超时分支调用），REPL 主循环传入 jobs.poll（quiet 纪律）+ reconcile + drain 的同型闭包——到期 schedule 在用户编辑期间即触发，notice 收集后**回合边界投递**（read_line 返回后 println，不在绘制中撕裂 viewport）。`reduced_motion` 分支保持直接阻塞（无 tick 可挂，语义零成本不变）；非 TTY fallback 读前调用一次。379 测试全绿。
   - A3 之「会话排队/切换」架构级前置（2026-12-01 判定，未实施）：目标 = REPL 在飞回合可被事件循环够到（TUI drive_loop §11.0 已有——三相位 select 泵输入）。**两条路线均有不可消除的物理层障碍，故本批只定案不硬塞半吊子实现**：路线①（stdin 收集线程，aider 形态）——回合结束线程可能仍阻塞在半行 read，与下一轮编辑器 `read_line` **键竞争**（线程偷吃编辑器应得的字符，无中断不可 join；crossterm poll 化可退出但事件泵会吞掉 cooked tty 的自动回显，用户看不到自己打的字）；路线②（回合期间 raw 化输入）——流式 renderer 在 cooked 下写 `\n`，raw 化要求回合输出全部重做 `\r\n`，等于把行式 REPL TUI 化。**裁决：与 §30 分对话/侧聊批次合并实施**（那批本就要动会话路由与输入分派，REPL 的输入面重做应一次到位而非两次返工）；队列侧链路已全就绪（`queue_mut().send` User/Subagent 两源 + `deliver_queued_injection` 循环顶投递），缺的只是「回合期间的输入捕获」物理层。
2. **会话回溯工具（B 面，本批核心）**：
   - B1 `session_search(query, limit, filter)` 原生工具：**直接复用 store FTS5**——后端零新依赖，只加工具壳 + 结果截断（每命中至多 N 行上下文，总预算封顶防撑爆上下文）。只读。
   - B2 `session_read(session_id, offset, limit)`：按会话分页读历史片段（JSONL 已有 `read_entries` 语义）；与 B1 组成「先搜后读」回溯闭环——覆盖「之前说过什么/之前的回答怎么写的」两类诉求。
   - B3 `memory_read/memory_write` 工具（对标 Anthropic memory tool）：`~/.heartflow/memory/` 目录文件化 CRUD，开局把目录索引注入系统提示；与 reflections 分层——reflections 是 plan 环自动注入的执行复盘，memory 是 agent 自主维护的长期事实（用户偏好、项目约定）。
   - **接口边界原则（用户明令）**：只暴露**语义面**（搜历史/读会话/读写记忆），不暴露系统内部设计——store 的 schema、mission/job registry 内部结构、runtime 状态一律不进工具面；权限走既有 PermissionPolicy（memory_write 默认需批准或配额限制）；工具描述写「做什么」不写「怎么实现的」。
3. **自动命名与子任务存档（C 面）**：
   - C1 生成式标题：首回合落定后，后台 best-effort 请求（便宜参数：低 max_tokens、退出 caching）把首条用户消息压成 3-8 字标题，写进 session meta；失败/超时静默回退现有开场消息截断。不阻塞、不占回合。
   - C2 子任务归档：mission 摘要与 job verdict 已落盘——补一个挂接点把它们关联到所属会话 meta，使 B1/B2 搜到的会话能带出其子任务记录；不做新存储，只做关联字段。
   - C3 `/sessions` 升级：过滤从「开场消息前缀匹配」扩到「标题 + FTS5 内容命中」（后端同一 store）。

**分相路线**：S1 B1+B2（工具壳，后端全现成，价值最大）→ S2 C1 自动标题（后台请求 + meta 字段）→ S3 A1 前台转后台 + A2 计时呈现 → S4 B3 memory 工具（写权限/配额面要设计）→ S5 A3/C2/C3 收尾。验收 = 工具面测试（搜得到、读得对、截得住）+ 真机：「上次怎么改的」一问能回溯。

**明确不做**：向量/embedding 记忆（C 组保留候选，FTS5 先行够用）；不把 mission ledger/job registry 暴露为 agent 工具（内部面）；不做跨设备同步；标题不做多轮改写（首回合一次定稿）。

**S1 落地（2026-12-05，未提交）**：`session_search` 与 `session_read` 两个只读原生工具，实现面 `crates/cli/src/session_tools.rs`（wire spec 在 tools crate，执行在 CLI 层，同 `ask_user` 的分工——历史库与压缩归档归 CLI 所有）。

- **数据面比设计多一层**。设计写「直接复用 store FTS5」，但镜像只保留会话的**现行**转录：压缩缩短转录后 `mirror_to_store` 走全量重写，被压掉的消息从库里消失。只查库的话，长会话（恰恰最需要回溯的那些）在压缩后搜不到更早的内容。所以检索扫两个面：历史库 FTS5（现行转录）+ 压缩归档目录（§19 P0 写下的 `sessions/archive/<id>/NNNN.json`），归档扫描每次调用重新解析、32MB 封顶，超限在结果里明说。归档命中用与 FTS 短语一致的语义（大小写不敏感的连续子串），CJK 可用。
- **两套位置序号**。live 的位置沿用历史库的消息序号（检索命中给的就是它，`offset = position - 2` 直接可读）；archive 的位置是归档内的先后序号。二者不互通，页头互相指向对方。
- **`session_read` 默认读当前会话**（设计外新增）：省略 `session_id` 时取 `SessionState.session_id`，不铸造；从会话树外恢复的快照，归档根随快照位置走，默认根下同名目录跳过。库里没有该会话时回退到权威快照文件加追加段（库是可删重建的缓存）。
- **`compact` 模式**（设计外新增）：每条压成一行 ≤200 字符，用于先略读归档再细读。
- **`filter` 收窄为 `session_id`**：设计里的通用 filter 对象没有第二个实例，不预先抽象。
- **检索片段以匹配处为中心**：历史库自带的 snippet 是消息开头 300 字符，长工具结果里的命中不在其中；落地的做法是对进入本页的 live 命中重新加载转录、取匹配处前 120 / 后 180 字符。
- **预算**：检索 6000 字符、默认 10 条（上限 50）；读取 12000 字符、默认 20 条（上限 100）、单条正文 1200；页在预算处停下并给出续读 offset，至少返回一条。
- **安全**：`session_id` 必须是单一路径分量且不含两种分隔符（防目录穿越）；归档目录与记录文件不跟随符号链接；历史库按次以只读句柄打开；库打不开或不存在时结果里明说只搜了归档，不以「无命中」掩盖。
- **接线**：四个 Deny 默认档（read-only / plan / spec / acp）显式 Allow（否则落到 Deny，受限模式下无法回溯）；列入并发安全名单；ACP 分类为 Read / Search；`hf capabilities` 矩阵加一行「Recall of past sessions and of compacted-out history」（shared）。executor 增持 `SessionShared`，仅为读取当前会话 id 与归档根。

验证：`session_tools` 24 个单测（跨两面排序、片段居中、单会话限定、无库 / 坏库提示、预算截断与续读无缝、压缩归档按写入顺序分页、默认当前会话、路径穿越拒绝、compact、工具调用与结果渲染、坏记录跳过并报告、外迁会话（归档随快照走）、快照回退、CJK 短查询、归档字节预算与扫描预算）；工作区全量测试、fmt、clippy(-D warnings)、panic 预算（debt=0）全绿。真机冒烟（`cargo test -p heartflow live_history -- --ignored --nocapture`，只读本机真实历史）：36 个会话、其中 5 个带压缩归档，停用词查询得 670+ 命中，单次调用 0.46s。冒烟暴露并已修：现行转录为空但有归档的会话，页头原先只报 0 条而不指向归档。

**未做与已知边界**：
- 真模型回合验收（「上次怎么改的」一问能回溯）需要用户陪测，本批只到工具面。
- 结果按会话新近度排序而非相关度（与 `hf search` 一致）；停用词查询会得到大量命中，工具描述已提示用有区分度的短语。
- `session_search` 覆盖本机所有项目，命中内容作为工具结果发给当前 provider——设计固有属性，已写进 `docs/src/sessions.md` 提醒。
- 归档无索引，每次检索重新解析。§19 P2 若让历史库保留被压消息，归档扫描可退为兜底。
- 会话 id 含路径分隔符或非 UTF-8 时不可寻址（`--resume` 自命名文件的极端情形）。
- 工具面变化的固有后果：本机旧 cassette 录制回放会报 tool set differs。
- §19 P3（压缩摘要末尾的指针文案）已落地（2026-12-08，见 §19 末 P3 落地记录）。


### 19. 压缩可恢复性与持久记录面（2026-11-27 真机事故定案，未落地）

**背景（真机事故，archive/会话.md 存档）**：agent 在压缩过的会话中无法还原此前用过的工具——先声称「本会话只用过 bash」后被迫收回。快照 `~/.heartflow/sessions/1795784782269-17808.json` 仅存压缩后 9 条消息，无 `.jsonl` 附加段，压缩前记录不在任何盘上；能确认的只有可见窗口事实与三个文件的改写时间戳，写入走编辑工具还是 bash 重定向无从查证。

**根因（结构性，非偶发）**：R1 **压缩即销毁**——compaction 丢弃的消息没有先归档，工作上下文与持久记录没有分离，压掉即永久丢失；R2 **运行中无独立持久面**——快照 JSON 只在保存点写、只含压缩后状态，被压内容既不进 SQLite store（FTS5）也不进 sidecar；R3 **agent 无自检索工具**——`hf search`/FTS5 只是操作者 CLI，`mvp_tool_specs` 无 session 工具（§18 B 面缺口）；R4 **压缩摘要不带档案指针**——agent 不知道「更早记录在可取处」，只能基于可见窗口断言。

**设计判决（对标）**：Manus「压缩策略必须可恢复」（URL 留、正文可丢）——heartflow 违反此底线；Claude Agent SDK 会话 JSONL 自动落盘是「产品的另一半」，压缩与分支都基于持久 transcript 而非工作上下文；Anthropic memory tool 状态外置文件化。判决：问题不在「要不要压缩」，而在**压缩不可逆 + 记录无独立持久面 + agent 无回溯接口**三者叠加——agent 对自己历史的认知残缺，只能猜。

**方案（最小改动，三动作，与 §18 S1 互为前置）**：
1. **压缩前归档（P0，已实施）**：compaction 落定丢弃范围时，先把被丢消息写入 `sessions/archive/<id>/NNNN.json`（带 ts/epoch/reason/removed 元数据头），并在 `manifest.jsonl` 追加一行索引；归档先于快照保存，只增不改。工作上下文缩短，持久记录不缩。
2. **运行中落盘**：每回合结算把新增消息同步进 SQLite store——schema/FTS5 全现成，缺的只是运行时写入路径接线。
3. **摘要带指针**：压缩摘要末尾固定注明「更早记录已归档，可用 session_search / session_read 取回」——回溯接口即 §18 S1（B1+B2）。

**分相路线**：P1 压缩前归档（先于 §18 工具面，否则接口是空检索）→ P2 运行中落盘接线 → P3 摘要指针文案（已落地 2026-12-08）。验收 = 复现同场景：压缩后问「本会话用过哪些工具」，agent 经工具取回归档答对，不再需要收回。

**明确不做**：不取消压缩、不无限保留上下文；归档不做全文即时索引（P2 落 store 后天然可搜）；不改快照 JSON 语义。

**P3 落地（2026-12-08，经 §40 P2 批次）**：指针文案两处交付——①压缩续接消息（`compact.rs::get_compact_continuation_message`）在有实际丢弃时末尾追加一行「Dropped messages remain in the session archive: recall them with session_read (source = "archive")」；②回放占位（`conversation.rs` 的 tool_result 与图像占位）把 recall 路径排在重跑/重附之前。顺带守住「压缩后变小」不变量的测试夹具：折叠区从退化的 800 字节放大到 16KB（固定开销只有在退化夹具里才能翻转该断言）。P2 运行中落盘仍未落地。

### 20. 生态互操作：ACP 标准面 + 终端状态协议 + 结构化输出（2026-11-27 批次，网络调研定案，未落地）

**用户命题**：评估是否结合 Orca（agent 编排 ADE）、T3 Code（agent 控制平面）、Rex（Superlogical 终端复用器）、nushell、wezterm 的设计优点与接口，提升效率、科技性、迁移性。允许克隆与充分网络检索。

**总判决**：heartflow **不做编排器，做「任何编排面都能驱动的标准 agent」**。Orca/T3 已把 worktree 隔离、并行 fleet、diff review、mobile、断线续跑做深；在 hf 内重做违反 §1/§17 既定边界（明确不做通用多 agent 平台/跨机器编排），维护成本远高于实现一个标准协议。ACP 是 agent 界的 LSP——一次实现，T3 Code / Zed / JetBrains / neovim / Orca / Intelligent Terminal 全通；终端侧再用一条零依赖的 OSC 状态协议补足「被终端看见」的能力。

**对象核实（2026-11-27，官方文档/仓库优先；第三方仅作现状佐证）**：

| 对象 | 定位与许可 | 可借鉴/可对接的接口 | 判决 |
|---|---|---|---|
| **ACP**（Agent Client Protocol） | 编辑器↔agent 标准，JSON-RPC 2.0；v1 稳定、v2 自 2026-11-20 起 Preview；Rust SDK `agent-client-protocol` 5.6.x，Apache-2.0，MSRV 1.88 | `initialize`、`session/new`、`session/load`、`session/prompt`、`session/update`、`session/cancel`、`session/request_permission`；官方 Test Compatibility Kit | **采纳（P1）** |
| **Orca**（stablyai/orca） | ADE，per-agent git worktree、并行 fleet、review、mobile；README 标 MIT（ACP 目录页标 AGPL-3.0，落地前以仓库 LICENSE 为准） | "any CLI agent"；`orca worktree create`、`orca terminal create` / `send` / `wait --for tui-idle`、computer use，全 `--json`；structured chat 按 agent 适配器；ACP clients 页列为 native ACP sessions | **采纳为「被编排」**：hf 跑在其 worktree/terminal，或经 ACP 进结构化面；不内嵌 Orca CLI |
| **T3 Code**（pingdotgg/t3code） | control plane，MIT（商标除外）；本地/远程 thread、checkpoint、独立 worktree | providers 走 ACP；支持 **本地 ACP command**（无需 registry）；优先 ACP v2 Preview、兼容 v1；回滚后若 agent 不能回滚会话，则新会话重放保留对话 | **采纳（P1 的验收客户端）** |
| **Rex**（Superlogical） | 终端模拟器 + 复用器，libghostty 渲染；商业 beta（macOS 客户端；Linux/FreeBSD server；Windows server 限测试角色），未见开源仓库；规范开放 | **OSC 7501 Program Status Protocol**（v0.4，2026-10-10；通用、无产品绑定）；`rex` CLI + agent skill；持久 server 会话/远程 attach | **采纳 7501（P3）**；不复刻其 server/mux |
| **wezterm** | 终端 + 复用器（Lua 配置、GPU 渲染） | 已支持 OSC 133；OSC 9/777 通知（`notification_handling`）；`wezterm cli`（spawn/split-pane/send-text/get-text/list，JSON）；kitty 键盘协议；mux unix socket 非稳定公开 API | **轻采纳**：OSC 133 已有，补通知/标题兜底；`wezterm cli` 走外部工具零代码；**不做 mux 协议** |
| **nushell** | 结构化 shell（表格/JSON/YAML/SQLite 管道） | `from json`、`to json`、`extern --structured`；插件走版本锁定的 `nu-plugin` 协议 | **轻采纳**：补齐 `--json`；**不做 nu 语言/插件**（沿 §C-2 既有判决） |

**P1 · ACP v1 适配（采纳，最高优先级）**

新增 `hf acp` 子命令：stdio JSON-RPC，复用官方 Rust SDK（`Agent.v1()`），不手写协议栈。落点 `crates/cli/src/acp/`（协议循环 + 事件映射 + 会话桥），`shell.rs` 增 `Acp`；复用现有 `build_runtime`/`ToolExecutor`/会话存储，不新增 crate、不动分层边界（cli 是装配与交互层）。唯一新依赖 = `agent-client-protocol`（Apache-2.0，与本仓许可一致）。

| ACP 面 | heartflow 映射 |
|---|---|
| `initialize` | `agentCapabilities.loadSession=true`；`promptCapabilities` 先只开文本（图像/嵌入后评估）；`authMethods=[]`（沿用 env/config 凭据，与 §15 A1 一致）；`agentInfo={name:"heartflow",version:env!("CARGO_PKG_VERSION")}` |
| `session/new` | 以请求的 workspace root 为 cwd 建会话；返回 hf 会话 id（`sessions/<id>.json` 同源），供 `session/load` 与 T3 的线程/checkpoint 对齐 |
| `session/load` | 读既有快照 + 活跃段（§19 的持久面），按 `session/update` 回放 user/assistant 文本；`loadSession` 能力即此 |
| `session/prompt` | 跑一回合；`TextDelta→agent_message_chunk`、`ThinkingDelta→agent_thought_chunk`、`ToolUse→tool_call`、`ToolResult→tool_call_update(status=completed/failed)`、`Truncated→notice`；回合结束回 `stopReason=end_turn`，取消回 `cancelled`，错误按 schema 回错误/`refusal` |
| `session/cancel` | 直达 `TurnStream::cancel()`（已有），并复用「悬空 tool_use 补 `[not executed]` + `repair_tool_pairing`」收尾（§16 续批），保证会话不被 400 毒化 |
| `session/request_permission` | **ACP 模式下权限由客户端裁决**：凡 gated 工具（bash/write/edit/apply_patch）都发权限请求，T3 的 Supervised/Auto/Full 与 Orca 的审批面自行决定；REPL 弹窗不复用，也不默认 full。只读工具不发请求 |
| `ask_user` | v1 无 elicitation：把问题作为 assistant 消息发出并以 `end_turn` 结束，客户端下一次 `session/prompt` 即回答；v2 的 `elicitation/create` 留 P5 |
| 模式/模型 | `/mode` 三档映射 ACP session modes（v1 `session/set_mode`）；模型先固定 hf 配置的 provider/model，v2 的 config options 再开放客户端切换 |

硬约束：`hf acp` 的 stdout **只允许 JSON-RPC**；日志走 stderr/文件；不进 TUI、不弹确认、不发 OSC；与 `hf prompt` 一样非交互，但权限不以 `HEARTFLOW_PERMISSION_MODE` 兜底，而是走客户端裁决（无客户端时该子命令无意义）。

**P2 · 流式 JSONL（采纳，低成本高复用）**

现状 `hf prompt --json` 只在回合末吐一个 `{text,usage,session_id}`；终端型编排器（Orca terminal-backed、cmux/herdr、脚本、CI、nushell）需要逐行事件。新增 `hf prompt --jsonl`：每行一个 JSON 对象，首行 `{"schema_version":1,"type":"session","session_id":...}`，随后 `text_delta`/`thinking_delta`/`tool_use`/`tool_result`/`usage`/`done`/`error`（带单调 `seq`）；stdout 纯 JSONL、无 ANSI/进度/落盘提示，诊断走 stderr，退出码沿用 0/1/2。事件映射与 ACP 共用同一函数，防止两套语义漂移。

**P3 · OSC 状态与终端兜底（采纳 7501，观察 9999）**

新增 `editor::status_osc()`（与 `osc133`/`csi` 同一 best-effort 出口），按 OSC 7501 发 root record：回合开始 `state=working:app=hf`；等待权限 `blocked:kind=permission`、等待用户回答 `blocked:kind=question`、登录/凭据 `blocked:kind=auth`；成功 `done`、失败 `error`、Ctrl+C `idle`。`msg`/`title` 按规范 base64；单条 ≤4096 字节；`app=hf`；`/jobs` 与 §1 worker 用 `id=job/<n>` 分层（root working 与 child blocked 并存）。**不探测回复**（避免抢 REPL stdin；规范明示可直接发），仅交互 REPL 且 `[ui] status_protocol` 非 `off` 时发。兜底：对已知不实现 7501 的终端（wezterm、Windows Terminal）只在 blocked/done 发一次 OSC 777 通知（wezterm `notification_handling` 识别），不与 7501 重复；Windows 上 7501 被忽略即无害。标题（OSC 2）设为 `hf · <会话主题>`，可配置关闭，不强行恢复（复用器自管 tab 标题）。

Orca 的 **OSC 9999** 目前只有第三方 agent 实现可考（Caudra 文档：Orca 从 agent 输出读取该序列，含 `sessionId` 与子代理行；teru 博客给出 `agent:start/status/stop` 形态），Orca 官方文档未公开语法——**列为观察项**，不先写；待官方或源码确认后，复用同一状态机加一个编码器即可。Rex 的 OSC 7501 已足够覆盖其「agentic inbox」价值，不需要 Rex 私有接口。

**P4 · 结构化输出 / nushell（轻采纳）**

补 `hf doctor --json`、`hf models --json`（`prompt`/`search` 已有），输出带 `schema_version`、stdout 纯 JSON、诊断走 stderr；`config export` 已可 JSON。文档给 nushell `extern` + `@structured [--format=json] { from json }` 片段即可零代码接入。不实现 `nu-plugin`（协议按 Nu 版本锁定，升级即断，维护成本 > 收益），不内嵌 nu 语言；`bash` 工具仍走系统 shell（POSIX/cmd/pwsh），nushell 用户自行 `nu -c`。

**P5 · 观察项（不排期）**

ACP v2 Preview（SDK `unstable_protocol_v2`）：`usage_update`、subagent child sessions、`session/resume` 回放、compaction update、`elicitation/create`、display-only terminal——等 v2 转稳定且 T3/Orca 实测通过再翻，届时 §1 的子代理可经 v2 child session 原生展示。Orca OSC 9999（同上）。`orca`/`wezterm cli` 作为外部工具：经既有外部工具注入（`prompt.rs render_external_tools`）与 AGENTS.md 指令即可，不在 hf 内建编排命令。T3 的 “outside agents over MCP” 与 §10.3 loopback MCP host 是反方向，按需评估。

**分相路线**：P1 ACP v1（T3 本地 command 实测 → Orca 实测 → 官方 test kit）→ P2 JSONL（与 P1 共用映射）→ P3 OSC 7501 + 兜底 → P4 `--json` 补齐 → P5 观察。验收：ACP 侧新建 thread/流式文本与工具卡/权限批准与拒绝/cancel/会话重载全通；`hf prompt --jsonl | jq -c .` 每行可解析且 nushell `from json` 直通；伪终端夹具断言 OSC 字节（不依赖真实终端），真机 Rex/iTerm2/kitty 状态可见、wezterm 通知可见、`off` 时零字节；`cargo test --workspace` + clippy 零告警；REPL/`hf prompt` 旧输出不变。

**明确不做**：不做编排器/任务 DAG/跨机器调度（交给 Orca/T3）；不实现 worktree fleet（§17 第三层仅在评估后考虑，且优先复用 git 而非 Orca）；不复刻 Rex server/mux 或 wezterm mux 协议；不实现 nu 语言/nu-plugin；不把 mission/job registry/store schema 暴露给 ACP/Session 工具（沿 §18 接口边界原则）；不复制任何外部项目代码（只对接协议）。

**回退与迁移**：全部为新增路径——`hf acp`、`--jsonl`、OSC、`--json` 均可独立开关/不使用；无数据迁移（复用现有 session/段/归档格式）；若 ACP SDK 引入依赖冲突，P1 单独回退，不影响 P2–P4。


**P1+P2 落地（2026-11-30，未提交）**

代码在 `crates/cli/src/acp/`（`mod.rs` 连接与桥接 + `map.rs` 语义单源），`shell.rs` 增 `Acp` 子命令与 `--jsonl` flag，`permissions.rs` 增 `acp` 策略臂。唯一新依赖 `agent-client-protocol` 5.6.1（Apache-2.0，启用其 `stdio` feature——该 crate 默认 features 为空）。

与设计稿的两处偏移，均由 SDK 5.6 的真实形状决定：

1. **架构是双世界桥接而非单 handler**。设计稿假设 handler 内直接跑回合；SDK 5.6 的 handler future 必须 `Send`（`AsyncFnMut + Send` 边界），而 hf 回合 future 非 `Send`（runtime 携带 `Cell`）。落地为：连接侧 handler（Send）经 `tokio::sync::mpsc` 与专职 hf 线程（current-thread runtime，持全部会话 runtime）通信；连接侧 `with_spawned` 转发任务把 hf 事件转为 `session/update` 通知、把权限 ask 转为 `session/request_permission` 请求（`block_task().await` 等客户端裁决）并回路由给等待中的 prompter。prompt 回答经 spawned task 发出，使 `session/cancel` 通知不阻塞 dispatch 循环。会话状态（SessionShared、runtime、cancel token）全部驻 hf 线程。
2. **权限走专用 `acp` 模式而非复用 REPL 策略**。`permissions.rs` 增 `acp` 策略臂（Deny 默认 + 读安全工具 Allow + 一切会动工具 Prompt），Prompt 由 `AcpPrompter`（实现 `PermissionPrompter`）转 `session/request_permission`；规范化白名单同步收录 `acp`（KI-007 的 spec/loop 两值仍未收录，维持登记）。`session/set_mode` 经 `SetMode` 命令在 hf 线程换策略并同步 SessionState.mode。

实现细节：事件映射单源 `map.rs::semantic()`——`AgentEvent` → 中性 `SemanticEvent`，ACP 渲染为 `SessionUpdate`（Truncated→Notice，Usage 在 v1 无表面跳过），JSONL 渲染为 text_delta/thinking_delta/tool_use/tool_result/usage/notice 行（与 ACP 共用 wire 词汇表常量）；`session/new` 以请求 cwd 建会话（hf 的提示词/MCP/git 都读进程 cwd，构建期进入请求目录——hf 线程单回合串行所以无并发窗口）；`session/load` 按快照 cwd 回原目录并回放 user/assistant 文本 chunk；Truncated（§24）驱动 `stopReason=max_tokens`，取消驱动 `cancelled`（取消导致的错误一律映射 cancelled，符合 ACP 规范要求）；MCP 服务器请求参数未接（hf 的 MCP 走自己的 config.toml 面，客户端注入留待后续批次）。`hf prompt --jsonl` 的 stdout 锁按行获取（notify 闭包必须 Send，`StdoutLock` 不是）。

测试 8 个（cli 343→351）：`map.rs` 语义投影 5 个 + `mod.rs` 3 个，含**内存双工端到端**——SDK 的 `Lines` 传输接 `futures` channel，测试以裸 JSON-RPC 线路流量驱动完整 handler 链（initialize 会话信息、session/new 真建 hf 会话并返回 modes、未知方法报错不挂）。真机冒烟：`hf acp` 对畸形输入返回规范 parse error（stdout JSON-RPC、日志 stderr）。**待真机验证**：T3 Code/Orca/Zed 实测、`hf prompt --jsonl` 全流程、session/load 回放、权限往返（需要真 ACP 客户端）。P3（OSC 7501）、P4（doctor/models --json）、P5 观察项未动。
**来源（2026-11-27 核实）**：ACP 官网 [overview](https://agentclientprotocol.com/protocol/overview)、[v2 overview](https://agentclientprotocol.com/protocol/v2/overview)、[registry](https://agentclientprotocol.com/get-started/registry)、[clients](https://agentclientprotocol.com/get-started/clients)、[Rust SDK](https://docs.rs/agent-client-protocol/5.6.0/agent_client_protocol/)；T3 Code [README](https://github.com/pingdotgg/t3code)、[providers-acp](https://github.com/pingdotgg/t3code/blob/main/docs/user/providers-acp.md)、[architecture](https://github.com/pingdotgg/t3code/blob/main/docs/internals/01_architecture.md)；Orca [README](https://github.com/stablyai/orca)、[CLI overview](https://orca.dev/docs/cli/overview)、[native chat](https://orca.dev/docs/agents/native-chat)；Rex [program-status 规范](https://www.superlogical.com/rex/docs/build/program-status) 与 [Mitchell 发布文](https://mitchellh.com/writing/program-status-osc7501)；wezterm [multiplexing](https://wezterm.org/multiplexing.html)、[cli](https://wezterm.org/cli/cli/index.html)、[notification_handling](https://wezterm.org/config/lua/config/notification_handling.html)；nushell [externs](https://www.nushell.sh/book/externs.html)、[plugins](https://www.nushell.sh/book/plugins.html)。第三方佐证仅 OSC 9999 现状：[Caudra notifications](https://caudra.ai/docs/notifications/)、[teru](https://teru.sh/blog/claude-code-terminal)。

**P1+P2 加固（2026-12-01，对照顶级 Rust ACP agent 源码核验后落地）**

克隆 `zed-industries/codex-acp`（Zed 官方 Rust ACP agent adapter）与 `agent-client-protocol` SDK 仓（浅克隆 `archive/codex-acp`、`archive/acp-sdk`，不入库），逐面对照 hf 的 `hf acp`，核出四个差距并全部修复：

1. **`session/cancel` 在飞失效（真 bug）**：原实现 hf 线程在命令循环里内联 await 回合，turn 在飞时 `Cancel` 命令永远排在队尾——客户端取消实际无效。重构为 `LocalSet` + `spawn_local`：回合以 spawned local task 跑（non-`Send` runtime 不跨线程），循环继续服务命令；在飞回合的 session 从 map 检出，cancel token 与 session id 留在 in-flight 槽位供 `session/cancel` 与同回合守卫可达。同时落实原 doc comment 声称的「second prompt refused rather than queued」：在飞期间第二 prompt / `session/new` / `session/load` 一律拒绝并给出可行动错误（进程 cwd 是全局态，工具逐次读取，串行是承重墙，不再静默排队）。
2. **回合上下文五 host 单源（上轮 §26/§27 遗留问题的 ACP 面）**：`hf acp` 的 turn 完全绕过 `build_turn_context`——§26 任务账本/mission 提醒/§27 T3 按需注入/提醒控制器在 ACP 会话全部失效。落地 `turn.rs::arm_turn_context`/`disarm_turn_context` 单一装配入口，REPL、ACP、`hf prompt --json/--jsonl`、§1 worker 四条直驱路径全部接入；`record_turn_summary` 从 `emit_turn_summary` 拆出（推记录不打印），ACP 回合也写摘要账本且不破 stdout JSON-RPC 纯净性。REPL 的手动装配随之收口。
3. **prompt 图像 + 内嵌资源**（对照 codex-acp `build_prompt_items`）：原 `prompt_text` 静默丢弃图像与资源块。`map.rs::prompt_blocks` 将 v1 `ContentBlock` 全谱映射到 hf 回合块：Text 直通、Image 1:1 映射 hf 内联附件、ResourceLink 折为 `[title](uri)` 提及、内嵌文本资源折为 `<context ref>` 块；audio 与二进制 blob 无表示即跳过。initialize 相应广告 `promptCapabilities.image+embeddedContext`（与实际处理能力一致，不多广告）。
4. **回放不丢文本块**：`replay_updates` 原实现每消息只取首个文本块（`.next()`），多条 prose 被截断。拆出纯函数 `replay_updates_from` 并全量回放所有文本块。
5. **stdin EOF 孤儿进程（真 bug，真机冒烟发现）**：ACP 规范把 EOF 策略交给 agent，SDK 默认不终止连接——客户端关掉 stdin 后 hf 永久滞留为孤儿进程（干净 HEAD 复现确认，非本批回归）。修复三件套：注册 `on_close` 回调（置 client_closed 标志 + 返回 Err 作关闭杠杆）→ `connect_to` 结果不再 `?` 逃逸（join 永远先于返回执行）→ hf 线程循环收尾时 await 在飞回合的 JoinHandle（回合收尾保存快照后才退出）；连带修掉 `hf_tx` 原件滞留 `run_acp_over` 作用域导致 hf 线程永远收不到 None 的隐性挂死。真机复测：EOF 后 exit 0。对照面记录：codex-acp 同样未注册 `on_close`（依赖客户端杀子进程）；hf 选择显式优雅退出。

另：`mode_prompt_segment` 为 ACP 模式档补契约段（read-only / full），`workspace-write` 默认档维持无契约；`hf prompt` 普通路径（`run_turn_capture`）签名加 `state` 以接入统一装配。测试 8→10（`prompt_blocks` 全谱映射 + 回放多文本块），initialize 端到端测试加 `promptCapabilities` 断言；cli 351→363 全绿，clippy 无新增告警（pedantic 告警与全仓既有状态一致），panic 棘轮 debt=0。**仍未真机验证**：T3 Code/Orca/Zed 实测、cancel 真机往返、图像 prompt（需真 ACP 客户端）；对照面剩余差距（评估后刻意不做）：codex-acp 的 AllowAlways 权限选项（hf 权限模型无持久 allow 账本，属 §17/权限治理范畴）、`session/resume`（v2 Preview）。

**2026-12-01 第二批（审计驱动，同日落地）**：

1. **EOF 宽限传输（真 bug，冒烟复现）**：上一批的 EOF 修复存在竞态——管道式客户端把请求全部写入后立即关 stdin，传输层 EOF 即时终止连接，SDK 在 close 回调前**失败挂起请求的响应**：客户端收不到 initialize 应答（实测 stdout 0 字节，stdin 保持 2s 时同代码正常输出，竞态实证）。修法：`GracefulStdio` 取代裸 `Stdio`——stdin 由专用读线程逐行投递，EOF 后 incoming 流保持 750ms 再终止（窗内零产出，只延迟 transport-closed 信号），挂起 handler 在窗内完成响应写出。真机复测：立即 EOF 下 initialize 响应完整可见（577 字节）。管线中 `session/new` 报 "initialization must complete first" 属协议正确裁决（客户端提前发），非缺陷。
2. **Plan 接线（任务账本上屏）**：修正上批「Plan/AvailableCommands update 刻意不做」的归类——SDK v1 `SessionUpdate::Plan` 不要求 hf 具备 plan 工具面，是 hf todo 账本向 plan 能力客户端（Zed/T3 Code）的原生渲染通道。initialize 读 `client_capabilities.plan` 置 `AtomicBool`；`plan_sync` 在回合开始与每个 ToolResult 后对账本做签名差分（内容+状态，paused 项排除），变更即发全量替换 Plan。映射：`map::plan_from_tasks`（Pending/InProgress/Completed 直映，统一 Medium——hf 账本无优先级维度）。
3. **摘要账本补链**：`run_turn_capture`（`--json`）补 `record_turn_summary`（worker 跳过：瞬态会话不落盘，记录会指向不存在的 transcript）；`hf prompt --jsonl` host 补同链（保存前记录）；ACP `session/load` 补 `turn_summaries_inject_pending` 置位（账本由 `build_runtime` 重放但注入标志缺失，恢复会话的「Recent work」段落失效）。
4. **五 host 装配收敛**：TUI 内联装配（missions 加载 + budget + build_turn_context 三行）收敛到 `arm_turn_context`（泛型化 `ConversationRuntime<C, E>` 以适配 TUI 多态 runtime）；`risk_invariant_tests` 模块补上缺失的 `#[cfg(test)]`（普通构建把测试代码编译为死代码）。
5. **cassette 基线 flake 根因修复**（`a166096`）：`a_recorded_session_replays_through_the_real_loop` 整个 Session `assert_eq!` 把 `runtime_ms`（`conversation.rs` 每回合 `saturating_add` 的真实墙钟耗时）也拉进来比，录制/回放两次 drive 的调度抖动跨 1ms 边界即炸（实测 5 vs 1）。修法：断言前双方归零 + 注释说明保真承诺不涵盖计时。教训：整结构断言必须先过字段确定性清单（墙钟/随机/路径顺序），flake 首次出现就该 diff 出唯一差异字段定性。**测试基建立项（下批）**：ACP cancel 端到端离线测试——现有 acp 测试模块的内存线路 harness（`spawn_agent`）无法驱动真实回合，因 `run_acp_over` 经 `ProviderSelection`（provider crate 枚举）硬构建真实 client，无注入面；需给 `run_acp_over` 加 provider 注入（泛型或 trait object），才能离线断言「session/prompt 在飞 → session/cancel → 回合终止 + StopReason::cancelled + 会话可续」。图像注入、风险分级器（12 测试）、recent_work 注入（本批补齐单测）均已离线覆盖。

**ACP 生态复核与增强候选（2026-12-08 对照，未落地）**

协议已演进三步，hf 钉的 SDK 5.6.1 **已内置对应类型（v2 模块），升级不换依赖**：

1. **Session Config Options 取代 Session Modes**——v1 的 `session/set_mode`（hf 在用，三档映射）已标废弃，过渡期两者可并存；Config Options 是协议首选配置机制（客户端 SHOULD 用它而非旧专用方法）。
2. **model_config 类目 2026-06-24 稳定**——模型选择的标准化机制（取代 `session/set_model`）：agent 在 `session/new` 响应里声明带 `model_config` 类目的 configOptions，客户端 UI 渲染选择器。
3. **ACP v2 草案**：config options 直接进 schema（`SessionConfigValueId` variants）、`config_option_update` 通知、HTTP transport（远程 agent 服务）。

**hf 现状盘点（acp/mod.rs 实证）**：已实现 initialize（声明 loadSession + image + embedded_context）、session/new、**session/load（转录回放，比早期「v2 未做」的记录新）**、session/prompt、session/cancel（在飞可达）、session/set_mode（三档）、session/request_permission；session/update 发七种变体（User/AgentMessageChunk、AgentThoughtChunk、ToolCall/Update、Plan、Notice）。SDK 里现成而 hf 未接的面：

| # | 缺口 | 价值 | 成本 |
|---|---|---|---|
| G-ACP1 | **Config Options 未实现**——`model_config` 喂 catalog（模型列表进 Zed/JetBrains UI 下拉，客户端原生切模型）；同机制可暴露 effort/web/summary | 高：IDE 内切模型是标准 UX，Codex/Claude Code 均有 | SDK v2 类型现成（`SetSessionConfigOption`）；catalog 即数据源 |
| G-ACP2 | Session Modes 废弃轨道 | 合规性 | 随 G-ACP1（config option 替代或并存过渡） |
| G-ACP3 | `available_commands_update` 未发——54 个 slash 命令在 IDE 面板不可见不可用（/compact /save /mode 只在终端活） | 高：ACP 面功能残缺感的主要来源 | v1 变体现成，零依赖 |
| G-ACP4 | `current_mode_update` 未发——模式变更不反向通知客户端 | 中 | v1 变体现成 |
| G-ACP5 | `mcpServers`（session/new 入参）接受即弃——客户端声明的 MCP server 不接线 | 中：Zed 的 MCP 生态直通 hf 工具面（§27 deferred 机制已备） | 与既有 McpToolset 合并去重 |
| G-ACP6 | fs/terminal 客户端能力未声明 | 维持现状刻意（hf 自有工具面完整） | — |
| G-ACP7 | HTTP transport（v2 草案）——远程 agent 服务 | 中（远程场景/§30 多会话前置） | 等 v2 稳定 |
| G-ACP8 | 串行一回合（进程 cwd 全局态承重墙） | 架构约束 | §30 多会话裁决 |

**分级**：P0 = G-ACP1（model_config，用户可见价值最大）+ G-ACP3（零依赖补功能残缺）；P1 = G-ACP4 + G-ACP5；P2 = G-ACP7 随 v2 稳定、G-ACP2 迁移随 SDK 大版本。验收沿用 acp 测试模块内存线路 harness（`spawn_agent` 双工），T1-T6 真机陪测清单不变。

### 21. 发布版本与资产命名的跨平台统一（2026-11-27 批次，迁移方案，未落地）

**用户命题**：当前版本/资产格式是否要提前调整，使 Windows、其他系统与其他包管理器都能统一识别；若需改动则先写入路线图，后续迁移。

**结论**：**版本号与 tag 格式不改，资产命名建议改**。版本串 `1.7.0` + tag `v1.7.0` 已是各包管理器通用的 SemVer 形态；真正阻碍「多系统 + 多包管理器零配置识别」的是资产名 `heartflow-<ver>-win-amd64.zip` 只描述 Windows、且没有 Linux/macOS 资产。中间位 0..99→99 进位才升 major 的规则仍是合法 SemVer，排序（1.99.0 < 1.100.0 < 2.0.0）无歧义，不因包管理器而改。

**现状（源码实证）**：
- 版本单点：根 `Cargo.toml` 的 `[workspace.package] version`（release 提交为 `1.7.0`）；tag `v1.7.0`；`hf --version` 输出版本号；release.sh 已保证 tag = CHANGELOG = Cargo 版本。
- 资产：`heartflow-<版本>-win-amd64.zip`（`release.yml:140`），`hf.exe` 位于包根；同发 `<zip>.sha256`（`:144`）与 `SHA256SUMS.txt`（`:167`），并签 SLSA/in-toto 构建溯源（`:172`）。
- 消费面：scoop manifest 用 `win-amd64` URL + hash（`bucket/heartflow.json:21`）；mise 的 `github:` 后端 2026-11-14 实测可自动选中该 zip 并 `hf --version` 成功；Homebrew/WinGet/apt 等尚无对应资产或清单。

**各包管理器的识别要求（官方文档核实）**：

| 消费面 | 版本要求 | 资产要求 | 当前状态 | 判决 |
|---|---|---|---|---|
| mise `github:` | tag 去 `v` 即版本 | 按 OS/arch 打分选资产，支持 `asset_pattern`/`platforms` | Windows 可自动识别（实测） | 可零改；target triple 更稳 |
| scoop | 任意版本字符串 + URL/hash | 任意 zip | 已可用 | 不改 |
| cargo-binstall | crate 版本 | 默认 `{name}-{target}-v{version}` 或 `[package.metadata.binstall]` 自定义 | 不匹配默认式 | 若启用，加自定义 `pkg-url` |
| aqua registry | 版本约束 | `asset` 模板 + `replacements`（amd64→x86_64、windows→pc-windows-msvc） | 需逐项配置 | target triple 后近零配置 |
| Homebrew | Formula 版本 | 任意 URL，通常 `tar.gz` | 无 macOS 包 | 待构建矩阵 |
| WinGet | 清单版本 | `InstallerUrl` + `Architecture` + `InstallerSha256`，URL 任意 | 无清单 | 待清单，与命名无关 |

**推荐格式（迁移目标）**：`heartflow-<semver>-<rust-target>.<ext>`，压缩包内 `hf.exe`/`hf` 置根（mise 会自动剥单层目录）：

```
heartflow-1.7.0-x86_64-pc-windows-msvc.zip
heartflow-1.7.0-x86_64-unknown-linux-gnu.tar.gz
heartflow-1.7.0-aarch64-unknown-linux-gnu.tar.gz
heartflow-1.7.0-x86_64-apple-darwin.tar.gz
heartflow-1.7.0-aarch64-apple-darwin.tar.gz
```

`SHA256SUMS.txt` 覆盖全部资产，每个资产另发 `<asset>.sha256`；GitHub attestation 继续对全部资产签发。tag 保持 `v<semver>`，资产名内不带 `v`（`{version}` 模板与 `pkg-url` 默认式都按无 `v` 的版本取，URL 里的 tag 前缀由模板显式加）。

**迁移分相（不在本批改 CI）**：
1. **V0（现在）**：冻结当前格式，先让 mise/scoop 两条 Windows 通道稳定；不新增资产名。
2. **V1（下一版，双写）**：release.yml 同时上传旧名与新 target-triple 名（Windows zip 一份内容两份名，约 +8MB）；`bucket/heartflow.json` 与文档切到新名，旧名保留 1–2 个版本供既有链接/缓存使用。
3. **V2（可选，独立批次）**：加 Linux x86_64/aarch64 与 macOS x86_64/arm64 构建矩阵，统一 tar.gz；先解决交叉编译/签名/测试成本，再谈 Homebrew。
4. **V3（按需求）**：旧名下线；启用 `cargo-binstall` 的 `[package.metadata.binstall]`；WinGet 清单 PR；aqua registry 条目。每项都消费同一套资产，不造专属包。

**验收**：`mise x github:SantaChains/heartflow@<ver> -- hf --version`；scoop 装新旧名均成功；`SHA256SUMS.txt` 与逐资产 `.sha256` 对全部资产可验；双写期间旧 URL 仍 200；GitHub Release 资产数与矩阵一致；不改变 `hf --version` 输出语义。

**明确不做**：不改 SemVer/tag 形态（不引入 CalVer、不加 `1.7` 短 tag、资产名不混入 `v`）；不改中间位进位规则；不为每个包管理器单独编译/打包；不把 `win-amd64` 继续扩散到新平台；不在本批动 release.yml。

**回退**：V1 只增资产与改文档/manifest，旧名保留即天然回退；若新名选错，manifest 指回旧 URL 即可；V2 构建矩阵独立开关，失败不影响 Windows 发布。

**来源（2026-11-27 核实）**：mise [github backend](https://mise.jdx.dev/dev-tools/backends/github)、[registry](https://mise.jdx.dev/registry)；cargo-binstall [SUPPORT.md](https://github.com/cargo-bins/cargo-binstall/blob/main/SUPPORT.md)；aqua [registry style guide](https://aquaproj.github.io/docs/develop-registry/registry-style-guide/)；WinGet [manifest](https://learn.microsoft.com/en-us/windows/package-manager/package/manifest)。


### 22. 外部 agent 桥梁与接口统一：magpie / CC Switch 适配判决（2026-11-28 批次，源码研读定案，未落地）

用户命题：调研是否给 heartflow 添加类似 magpie 或 CC Switch 的适配，使其作为桥梁或协议，统一各类 agent 工具接口或做工具适配；即使 heartflow 本体不用它们的传输，也保留适配的可能性。允许克隆与充分网络检索。

总判决：不内嵌网关、不内嵌配置切换器、不做多 agent 扫描。heartflow 保持"被驱动的 agent"定位，通过三条既有接缝与这类工具对接：配置层（外部工具改 hf 的配置）、传输层（hf 把 base_url 指向外部网关）、事件层（ACP 与 JSONL 暴露事件面）。"保留适配"的含义是把这三条接缝维持为稳定公开接口，而不是把外部项目搬进仓库。

判决与既有决策的关系。本条不翻案 §20（ACP 定案）、§10.1（归一化事件面）、`agents.dev.md` 的 maki 行（网关与遥测是产品面非机制）。三条已定：heartflow 不做编排器；provider 抽象保持干净、事件面单一；工具面走 MCP。本条只是把"外部桥梁"这一具体命题按同一边界裁决，并给出可执行的对接路径。

对象核实（2026-11-28，浅克隆源码 + 官方文档，第三方博客仅作现状佐证）。

| 对象 | 源码事实 | 判决 |
|---|---|---|
| magpie（`yetone/magpie`，MIT © 2026 yetone） | Go 单二进制本地网关，7269 个 go 文件；`internal/gateway/ir.go` 定义统一 IR：`Part` 的 Kind 有 text/image/file/tool_call/tool_result/thinking/search/advice，`Event` 带 Usage、Stop、RequestID、SafeguardResults 等；网关目录 1897 个 go 文件（1490 个测试）；监听 127.0.0.1:3425，说 OpenAI Chat / OpenAI Responses / Anthropic Messages / Gemini 四协议并互转；`README.md:113` 承诺原子改写 agent 配置并保留注释、顺序、格式，实现是 `internal/edit/file.go` 的 WriteAtomic（tempfile + fsync + rename + 多文件回滚），按格式选库：go-toml/v2、tidwall/jsonc、`third_party/yaml.v3` fork；内置 agent 注册表在 `internal/agent/agents.go:326` 的 onMachineAll（94 个构造器调用），README 的支持清单更长（含插件与 profile 派生）；`README.md:79` 读取本机已登录订阅凭据，可用 `MAGPIE_NO_ACCOUNTS...` 关闭 | 对接，不内嵌。其 IR 思想与 heartflow `AgentEvent` 同类但覆盖更广；heartflow 已有三协议与事件面，抄它等于重做一遍 |
| CC Switch（`farion1231/cc-switch`，MIT，v4.0.44） | Tauri 2 + React 18 + Vite 7，`src-tauri/src/app_config.rs` 的 AppType 有 18 个变体（README 仍写 Twelve Tools，已过时）；每应用一个 config 与 live/project 投影；`mode/operation.rs` 先内存算全部新内容再 stage 临时文件、写 pending 意图、rename 前重读比对 hash；`live/engine.rs` 首写前留字节备份并加每应用写锁；保真按格式分层：toml_edit 保 TOML 注释，json-five 保 JSONC，dotenv 逐行改，普通 JSON 走 serde_json(preserve_order) 且首次写入会规范化空白；常驻 axum 代理在 `proxy/`（约 100 个 rs 文件）做协议转换、熔断与故障转移；7 家官方 OAuth 账号管理 | 借鉴投影模型与原子写，不引入桌面壳与代理栈。核心成本集中在 mode/proxy/services 三目录，与 heartflow 的终端形态冲突 |

采纳（借鉴思想，不复制代码）。

1. 关键字段投影。CC Switch 的 `live/project/claude.rs` 文件头写明：供应商行只投影到关键字段，其余键（插件、hooks、用户设置）归用户与客户端。heartflow 的 `provider::persist_selection`（`crates/provider/src/load.rs:636-703`）已经是同一思想：toml_edit 布局保留写入，只改 name 与 model，跨 provider 切换额外移除五个传输绑定键。后续任何配置写入都沿这条纪律，不整体重写用户文件。
2. 格式感知的保真承诺。CC Switch 按 TOML / JSONC / dotenv / 普通 JSON 分别承诺不同保真级别，而不是笼统说"保留注释"。heartflow 的配置面全是 TOML，继续用 toml_edit；若将来读写 JSON，要明确区分是否可保注释。
3. 原子多文件写入与意图日志。magpie 的 WriteAtomic 是 tempfile 加 fsync 加 rename 加多文件回滚；CC Switch 的 pending 意图加前滚、首写备份、hash 复验是一套可裁剪的机制。heartflow 当前会话快照已用 temp+rename；`apply_patch` 已做事务式全量校验。若将来有跨文件配置写入，按这个顺序补：先算全部新内容，再 stage，再提交。
4. 注册表单一事实源与编译期完备性。CC Switch 用 Rust 侧 `AppType::spec()` 的 shallow match 保证新增应用漏写即编译失败，前端用 `satisfies Record<AppId,...>` 镜像并做 golden 对拍。heartflow 若扩展协议枚举或 provider 注册表，沿用同一纪律。

采纳（对接路径，零代码或轻代码）。

1. 传输对接：magpie 用 `ANTHROPIC_BASE_URL`、`OPENAI_BASE_URL`、`GOOGLE_GEMINI_BASE_URL` 指向 127.0.0.1:3425。heartflow 已支持 `{NAME}_BASE_URL` 重定向族与 `[proxy]` 链，把 `DEEPSEEK_BASE_URL` 或自定义 provider 的 base_url 指向该地址即可走 magpie 的故障转移与订阅池，不需要改代码。这是一条可选外部通道，不是默认依赖。
2. 配置对接：两个工具都通过改写配置文件工作。heartflow 的配置面是 `~/.heartflow/config.toml` 与 `provider.toml`，`ConfigWatcher`（`crates/cli/src/config.rs:287-343`）每回合边界按 mtime 探测五面外部写入并热重载。外部工具改这些文件后，hf 在下一回合自动生效。这是一条已存在、无需新增的接缝。
3. 事件对接：§20 的 ACP v1 适配与 JSONL 结构化输出是 heartflow 被编排面驱动的标准接缝。`AgentEvent`（`crates/runtime/src/conversation.rs:68`）是 serde 可序列化的单一事件面，覆盖文本、思考、工具调用、工具结果、用量、回合结束；ACP 的 `session/update` 是其超集。JSONL 先暴露现有事件，ACP 再做协议映射，两者共用一套映射。

改造（可选，需用户裁决后排期）。

1. Gemini 协议。magpie 说四协议，heartflow 的 `ProviderProtocol`（`crates/provider/src/config.rs:24-29`）只有 Anthropic、OpenAi、OpenAiResponses 三种。若确需接 Gemini 官方端点，加一个协议枚举值与对应 SSE 解析即可，不引入网关。价值取决于是否有真实需求，当前不排期。
2. 供应商预设结构。magpie 与 CC Switch 都有"预设 + 稳定 ID + 官方种子"的数据结构。heartflow 的 `provider.toml` 目录已有种子层与自记层（`crates/provider/src/load.rs`），结构等价，无需改。

明确不做。

1. 不做常驻本地网关与守护进程。heartflow 当前零 daemon；引入 magpie 的 1897 个网关源文件或 CC Switch 的 100 个代理源文件会把维护面扩大一个数量级，并违背"最少隐藏行为"。
2. 不做多 agent 配置扫描。两个工具的核心价值是管理别的 CLI；heartflow 只管理自己。扫描本机 94 个内置 agent（或 CC Switch 的 18 个应用）注册表对本仓无用。
3. 不复制协议转换 IR。magpie 的 `internal/gateway/ir.go` 是可借鉴的设计，但 heartflow 的 `AgentEvent` 已承担同类角色，且 cassette 回放依赖其 serde 保真。再造一套 IR 会造成双重事件面，违反 §10.1。
4. 不做订阅账号池与 OAuth 托管。这是产品面而非 agent 机制；heartflow 只从环境变量或配置读取凭据，不替用户管理账号。
5. 不做 GUI 桌面壳。见 §23。

验收条件（若将对接路径固化为功能）。

- 配置对接：外部工具改写 `~/.heartflow/config.toml` 的 provider 字段后，REPL 下一回合边界热重载生效，且不丢失会话与权限模式。
- 传输对接：把 base_url 指向 magpie 网关后，三协议各自完成一次流式回合，工具调用与思考块不丢；断开网关后恢复直连不残留配置。
- 事件对接：`hf prompt --jsonl` 每行可解析；ACP 模式下新建会话、流式文本、工具卡、权限批准与拒绝、cancel 全通（与 §20 共用验收）。
- 明确不测订阅池与官方账号登录，因为不在范围内。

回退与迁移。三条对接路径都是 additive：环境变量与 base_url 是配置值，ConfigWatcher 是既有行为，ACP 与 JSONL 是新命令。任何一条不生效都能单独关闭，不影响核心 REPL 与 provider 直连。无可迁移数据。

来源（2026-11-28 核实）。magpie README.md:79/81/94-101/113 与 `internal/gateway/ir.go`、go.mod；CC Switch `src-tauri/src/app_config.rs`、`live/project/claude.rs`、`mode/operation.rs`、`live/engine.rs`、`proxy/server.rs`、`README.md:254`；ACP 官网 overview；heartflow `crates/provider/src/config.rs:24-29`、`crates/provider/src/load.rs:636-703`、`crates/cli/src/config.rs:287-343`、`crates/runtime/src/conversation.rs:68`。本地浅克隆在 `/tmp/hf-research/{magpie,cc-switch}`，不入库。

### 23. GPUI GUI 封装 hf 工具的取舍

已于 2026-11-30 移入 [roadmap-deferred.md](../src/roadmap-deferred.md)（用户裁决：现在不做）。原文逐字搬运到那边作判据；§22 的「不做 GUI 桌面壳」引用照旧成立。

### 24. 长回答静默截断：finish_reason / stop_reason 可见性（2026-11-28 会话事故定案，未落地）

**事故实证**：`doc/会话.md:132-133` 的助手输出停在 `## 一句话结论`，下一行直接是 usage 行 `out 4013`；全文没有 Truncated、错误或重试提示，进程正常回到 `›` 提示符。默认 `DEFAULT_MAX_TOKENS = 4096`（`crates/provider/src/config.rs:11`），`4013 ≈ 4096`，可判定为输出 token 上限截断，不是崩溃、断网或未保存——部分回答已落盘，只是用户不知道它被截断了。

**根因（源码实证）**：
- OpenAI 流：`ChatChunkChoice.finish_reason` 已解析（`crates/api/src/openai.rs:463-469`），但 `drive_openai_stream` 只读 `content` / `reasoning_content` / `tool_calls`（`crates/provider/src/adapter.rs:524-563`），从不检查 `finish_reason`；非流回退 `emit_chat_response` 同样忽略 `ChatChoice.finish_reason`（`adapter.rs:588-617`）。
- Anthropic 流：`MessageDelta.stop_reason` 已解析（`crates/api/src/types.rs:264-269`），但 `MessageDelta` 分支只取 usage（`adapter.rs:274-294`）；非流 `emit_response` 忽略 `MessageResponse.stop_reason`（`adapter.rs:360-389`）。
- 只有 Responses 方言把 `Incomplete` 映射为 `AgentEvent::Truncated`（`adapter.rs:1040-1055`）。CLI 两端早已能显示该事件（`crates/cli/src/turn.rs:208-223`、`crates/cli/src/tui/mod.rs:1039-1041`），所以修复面只在 provider 适配层，不动运行时与 UI。

**设计（P1 必修，小改动）**：
1. 统一映射表：OpenAI `finish_reason = "length"` → `AgentEvent::Truncated("max_tokens")`；`content_filter` → 截断提示（或可重试错误，按是否已有内容区分）；Anthropic `stop_reason = "max_tokens"` → `Truncated`；`end_turn` / `stop_sequence` / `tool_use` / `stop` 保持正常。
2. 时序：`Truncated` 必须在 `MessageStop` 之前、且只发一次；已流式文本不得丢弃。非流回退路径使用同一个映射函数，避免两条路径行为分叉。
3. 文案可行动：说明当前 `max_tokens` 值、回答在何处被截断、如何继续（提高 `[provider] max_tokens` 或明确发“继续”），不要只说“truncated”。
4. P2：命中上限时 usage 行显示 `out 4013/4096`，让“差 83 token”一眼可见；plain 与 TUI 同源。
5. P3：评估模型感知的输出预算（catalog 的 `max_output_tokens` / `context_window`）或把默认从 4096 提到 8192；需成本与延迟 A/B，不塞进 P1。

**故意不做**：不自动续写。截断后自动再请求会引入重复计费、重复段落和潜在无限循环；续写必须由用户或显式 autopilot 策略触发。

**测试与验收**：新增 OpenAI 流 `finish_reason:"length"`、Anthropic 流 `stop_reason:"max_tokens"`、两者非流回退四组夹具，断言事件序列为 `TextDelta* → Truncated → MessageStop` 且只发一次；CLI 纯文本与 TUI 快照各一条；用本事故的 4K 输出做回放，结束时必须出现截断提示，而不是静默停在标题。

**回退**：适配层映射是新增分支，回退只需移除 `Truncated` 发送；不影响已有文本保留与 MessageStop。


**P1 落地（2026-11-30，未提交）**

四条路径全部接通，映射函数与文案单一来源（`crates/provider/src/adapter.rs`）：

- 映射：`openai_truncation`（`length` → max_tokens、`content_filter` → content_filter，`stop`/`tool_calls`/未知原因一律放行）与 `anthropic_truncation`（仅 `max_tokens`，`end_turn`/`stop_sequence`/`tool_use` 正常结束）。未识别的原因不猜测、不上报。
- 发射点：Anthropic 流在 `MessageStop` 臂内先发通知（stop_reason 取自 `message_delta`，最后一个非空胜出）；OpenAI 流在 `saw_content` 关闭前；两条非流回退路径（`emit_response` / `emit_chat_response`）在 Usage 后 MessageStop 前。通知恰一次、严格先于 `MessageStop`，已流文本不丢弃——事件序由 mpsc 直驱测试断言而非假定。无内容即截断的场景维持既有「回落非流重试」语义，与 Responses 方言的 Transport 处理一致，本批不改重试行为。
- 文案（`truncation_reason`，两方言两模式共用一份）：命名触发者、给出配置值（请求里拿得到 `max_tokens` 时给数字，拿不到如实说 provider default）、两条出路（调高 `[provider] max_tokens` 或发「继续」）。content_filter 单独措辞，不冒充 token 上限。
- `max_tokens` 穿透：两个 emit 函数签名加参，调用点只有各自流式回落一处，无第三方调用方。

测试（provider 70 全绿，新增 5 个）：两条非流路径经 mpsc 直驱端到端断言事件序 `TextDelta* → Usage → Truncated → MessageStop`、通知恰一次且文案含 4096/config.toml/继续；`end_turn`/`stop`/`tool_calls`/未知原因回归零通知；content_filter 措辞独立；无配置值时如实说 provider default。**流式路径的事件序覆盖仍须真服务器夹具**（AGENTS.md 流式铁律）：SSE 流构造器持私有 reqwest Response，内存不可构造；本批覆盖到决策函数与发射点可审计，真机冒烟沿用既有 cassette 纪律。P2（usage 显示 out N/上限）与 P3（预算评估）未动。
**来源**：本仓 `doc/会话.md` 事故记录；`crates/provider` / `crates/api` 上述行号；Responses 方言既有实现（`adapter.rs:1040-1055`）作为同构范本。

**P2 落地（2026-12-03，未提交）**：命中上限时 usage 行 out 段变 `out N/上限`（设计第 4 条，「差 83 token」一眼可见），plain 与 TUI 同规则。

- 分类器 `provider::adapter::hit_output_ceiling(reason)`（与 `truncation_reason` 同文件同源，措辞改动不会甩开它）：匹配本仓仅有的两种上限文案——`truncation_reason` 的「max_tokens = N」（数字与 provider default 两种拼写）与 Responses 方言的裸 `incomplete_details.reason`（`max_output_tokens`）；runtime 两处软着陆（iteration limit / turn token budget）与 content_filter 文案不含指纹、不匹配。`AgentEvent::Truncated(String)` 线型不动——cassette 事件保真依赖它。
- 上限值两个来源、同一事实：TUI 走 `ProviderSelection::max_tokens()` 新 accessor（`Profile` 携带的具体值，env 模式 None），`main.rs` 建 Chrome 时随 `context_window` 一并装入，`view` 状态栏在 `app.hit_output_ceiling` 置位时渲染 `out N/ceiling`；REPL/plain 走 `provider::config::configured_output_ceiling(&settings)`（flags 不参与——`--provider/--model` 从不选择 max_tokens，无旗 resolve 与活动传输同值），turn 回合末在同一份 `load_merged_settings` 读数上取值。两边只在 `hit_ceiling`（回合内 `Truncated` 臂置位、`TurnStarted`/新 renderer 复位）时生效，其余回合保持 `out N`。
- 测试：provider 新增 2 个（分类器六文案正反例、ceiling helper 表默认/env 三态），cli 新增 1 个（`usage_line` 命中渲染 `in 2800 / out 4013/4096`、`None` 保持裸计数）；cli 380 / provider 74 全绿，fmt/clippy(-D warnings)/panic 预算（debt=0 justified=7）全绿。顺带把 `tool_exec.rs` ReadLedger 的 `lock().expect("read ledger poisoned")`（a21be8d 带入、违反锁污染恢复约定）改回 `unwrap_or_else(PoisonError::into_inner)` 惯用法——该文件属于约定点名的「工具入参校验缓存」家族，字段独立无跨字段不变量。
- 接口面四面同步：AGENTS.md usage 行段、docs/src/configuration.md、bucket/heartflow.json notes、llms 重跑（.devin/wiki.json 无 usage 行提及，免）。P3（预算评估）未动。

**登记（2026-12-10）：P3 预算 + 空流重试补强 + 续传头前缀（实证：会话 1796892796422-28896，deepseek-flash，fixtures 目录探路任务）**

会话快照 `C:\Users\<user>\.heartflow\sessions\1796892796422-28896.json` 三处实证：

1. **P3 实证——4096 上限截断 tool_use 参数**：第 173-182 行，assistant 的 bash 调用（写 D3D/D2D 探针程序）在 output_tokens=4096 恰好截断，tool input JSON 半截 → runtime 判 `invalid tool input: EOF while parsing a string` → 以 is_error tool_result 回给模型 → 模型整回合重发（第 187-193 行完整重试成功）。正文截断（§24 P1 覆盖）至少内容可见，参数截断直接报废一回合且多计一轮 input 费——P1 的 Truncated 通知对该形态的 UX 增益有限。**P3 落地设计**：(a) 预算来源优先级——catalog `max_output_tokens` > 配置 `max_tokens` > 内置默认；内置默认 4096 是否提 8192 按成本 A/B（DeepSeek 按量计费下 4096→8192 只影响天花板不影响实际计费，倾向提）；(b) tool_use 参数截断时合成 tool_result 文案升级——现有 invalid JSON 提示附加「输出预算用尽，建议拆分命令或调高 max_tokens」，让模型第一次重试就走对路；(c) 不做参数截断自动续写（与 §24「不自动续写」判例一致：截断的 JSON 无法安全续接）。
2. **空流重试补强**：REPL 报 `assistant stream produced no content`（流正常结束、0 文本 0 工具 0 usage，DeepSeek 偶发过载形态）。§24 P1 注「无内容即截断的场景维持既有回落非流重试语义」——本次仍直出，需核对回落触发条件与该形态的差距：预计是回落只覆盖「SSE 断流/解析失败」等 Transport 错误，而「优雅完成但零内容」走了正常完成路径。**设计**：流结束时零内容零工具调用即视为失败，自动回落非流重试一次（同 key 同参），仍空才报错；重试不计入会话 usage 统计的输出侧。夹具：SSE 流仅 heartbeat 无 delta。
3. **续传头双重前缀（归属 §26 摘要闭环）**：快照首行 system 块为 `Summary:\nConversation summary:` 叠加——摘要生成措辞与续传模板各写一遍。**设计**：去一处前缀（保留续传模板的，摘除 summarizer 输出的），加一条压缩回归断言；注意 §26 判例「跳过上一会话续传头防递归污染」不与此冲突——这是单层头内文案去重。

批次划分：批次一 = 缺陷 1+2（provider/config.rs 预算链 + adapter.rs 空流回落 + runtime tool_result 文案，夹具四组：半截 tool_use+length、空流 SSE、非流重试、预算三态）；批次二 = 缺陷 3（单点文案 + 断言）。两批均不动流式事件线型与 cassette 兼容性。

**两批落地（2026-12-10）**：

1. **预算链（缺陷 1）**：`DEFAULT_MAX_TOKENS` 4096→8192（config.rs 与 adapter.rs 两处 const 同提；按量计费下天花板不影响实际计费）；CatalogModel 加 `max_output_tokens` 字段（provider.toml `[[providers.X.models]]` 可配，u32 越界/类型错 warn+skip，导出面回写，seed 刻意不带——与价格同纪律）；覆盖点 `apply_catalog_output_ceiling` 在 cli `resolve_selection` 内（catalog 命中该模型才覆盖，env selection 无 profile 不动），全宿主共用一处、usage 行 out N/上限随之同口径。tool_result 文案：runtime 校验失败 reason 含 `EOF while parsing`（budget_cut_hint 纯函数）时附加「输出预算截断，拆分调用或调高 max_tokens」；不自动续写（判例保持）。
2. **空流回落（缺陷 2）**：根因坐实——OpenAI 方言循环尾自然落回落**本已覆盖**；缺口仅在 Anthropic 方言 `if saw_stop { return }` 抢在 saw_content 检查之前，优雅完成的空流（message_stop 零块，DeepSeek 过载形态）直接穿透。修复 = `saw_stop && saw_content` 才提前返回，零内容优雅完成落到底部回落非流一次。**测试**：新集成测试 `crates/provider/tests/empty_stream_fallback.rs` 用本地 TCP 假端点端到端钉住（mock 按 `"stream":true` 字面量分流——非流请求 serde 可能整个省略 stream 键，判据用「不含 stream:true」；流式请求回空 SSE，回落非流请求回完整 JSON，断言 TextDelta+MessageStop 到达且零 Error）。
3. **续传头双前缀（缺陷 3，§26 归属）**：`strip_summary_label`（compact.rs）输出侧剥一次复读层——模型摘要路（`Summary (model-generated…):` 之后）与确定性摘要路（`<summary>` 块替换处）两路共用；summarize_messages 的模板行保留（那是给模型的提示，非内容）。断言 `summary_label_echo_never_stacks_twice` 钉住复读形态剥净。
4. 门禁：全仓 1230 passed / 0 failed，fmt/clippy/panic（debt=0 justified=7）全绿。

### 46. 会话链显示重构：用户消息块 / 思考标题 / 工具智能折叠（2026-12-10 用户实证 + pi/omp 调研，未落地）

**问题实证**（用户原话：对话链上没有用户消息，没有思考标题，全是运行时的工具调用）：

- `crates/cli/src/tui/fold.rs:9-31`：会话链渲染模型 `Item` 仅 `Line`/`Thinking`/`Tool` 三型——**没有 User 条目类型**，用户消息不进会话链（loop_tests.rs:411-435 只断言 transcript_len>0，输入框提交是否进 transcript 未覆盖）。这是「看不到自己说的话」的根因。
- `fold.rs:75-145`：`Thinking` 固定渲染 `· thinking...`——无标题、无耗时、无首句摘要；`Tool` 渲染为 `· name done...` 单行累积，无三态、无结果预览、无语义截断。多回合探路任务下满屏 `· bash done...`，信息量为零。

**对标调研**（2026-12-10 浅克隆 %TEMP%\ref-pi、%TEMP%\ref-omp 留存）：

- pi（badlogic/pi-mono，packages/coding-agent/src）：用户消息 = 整块背景色 markdown 块（user-message.ts，块间内置 spacer）；思考 = 连续块并 run，流式斜体 muted 全文，完成默认折叠单行 "Thinking..."，逐 run 记忆展开状态（assistant-message.ts thinkingVisibilityOverrides）；工具 = 单行 bold 工具名+参数（timeout 作 muted 后缀），整块背景三态染色 pending/success/error，结果默认预览 keep:end（bash 保尾 5 行、通用保前 10 行）+ "(N more lines, ctrl+o to expand)"，partial 更新 100ms 节流；diff 红/绿行 + 行内 token 反色；布局 = 会话区 follow:end，运行状态嵌输入框上边框不占行（interactive-mode.ts embedWorkingStatus）；主题集中 token 表，无图标用粗体做层级。
- omp（JanDeDobbeleer/oh-my-posh，纯 prompt 引擎）：可借鉴其宽度与截断算法——terminal/width.go runeCells 三档 0/1/2 cell（Mn/Me/Cf=0、EastAsianWide=2，自实现全码点验证）；path 截断 getAgnosterMaxWidth 父目录逐个换 ".." → 丢前缀 → 尾省略号；Run 承载逐段颜色。

**设计**（ratatui，四批）：

1. **User 条目型**：`Item` 增 `User` 变体，输入框提交即入 transcript；渲染 = 整块主题背景色（keymap/theme 可调 token）+ markdown 管线复用 + 块前空行；多行/引用原样保真。fold.rs 三档详略投影把 User 永远保留（不参与折叠）。
2. **Thinking 标题化**：流式期间斜体 muted 全文展开；`ThinkingEnd`（或 run 关闭）时折叠为单行标题「思考 · Ns · 首句截断 40 cell」（首句摘要比纯 "Thinking..." 信息量大；耗时来自 thinking run 的首尾时间戳，runtime 已有计时基建）。逐 run 记忆展开状态；折叠层三档投影中 mid 档显示标题、low 档并入计数。宽字符按 unicode-width + omp 三档规则（Cf/ combining = 0 cell）。
3. **Tool 智能折叠**：单行 = bold 工具名 + 参数语义摘要（bash 原样命令 + 时长 muted 后缀、read/edit 显示路径按 omp 式父目录折叠截断、grep 显示 pattern+命中数）；三态整行染色（running/pending、success、error，error 常显不折叠）；结果预览 keep:end N 行 + "(N more lines, ctrl+o)"，键位展开（项目键位规范避开常用冲突键）；连续同类调用折叠为计数行——与既有渲染层三档详略投影合并（折叠状态无损、切档不丢内容，现状保留）；partial 更新 100ms 节流防高频重绘。
4. **可选**：运行状态嵌入输入框上边框（省一行，pi 式）；视口已有 visible_window 虚拟化，补 follow:end 边界（用户上滚即停跟随、回底恢复）。

**故意不做**：图标/Nerd Font 字形（终端字体依赖不可控，粗体+颜色做层级）；鼠标点击展开（键盘为主）；OSC133 块级定位（已有全链路 OSC133）。

**测试与验收**：fold.rs 单测——User 进链断言、Thinking 标题含耗时与首句、keep:end 预览行数、同类计数折叠、宽字符 cell 计算（中文/emoji/零宽三组）；TUI 快照——探路任务回放（连发 6 个 bash）后链上应见「用户块 → 思考标题 → 6 行工具摘要」，而非满屏 done。真机验收场景即 2026-12-10 会话 1796892796422-28896 的探路流。

**批次 1-3 落地（2026-12-10）**：

1. **User 条目型**：`Item::User{text}`——渲染 = 空行 spacer + 共享 markdown 管线投影 + 每 span 叠 `theme.user_bg()` 底色 + 首行 `❯` gutter。**实现偏差记录**：pi 的整行背景（补空格到终端宽）在宽度无关的 memoized 投影架构下不可做（render_items 不知道终端宽），降级为 span 级底色——块止于文字尽头，视觉分层保留。theme 加 `user_bg` token（Kurosawa 夜靛 #1c263e / Dracula selection / 浅色终端自动换浅雾 LIGHT_USER_BG，theme.toml 可覆盖）。三提交点（route_submission 直发与 queued、submit_steer 的 steering）全部产 User 块，queued/steering 的状态语义移到状态行，不再拼进回显文本；slash 命令回显保持 Line（命令不是对话内容）。永不折叠（is_process=false）。
2. **Thinking 标题化**：`Item::Thinking` 加 `duration_ms`（ThinkingDelta 首到即记 Instant，flush_assistant 结算）；折叠行变 `· thinking · 首句gist · 3.1s · ▸ N lines`——gist 用 first_gist（首非空行，unicode-width 40 cell CJK 安全截断加省略号）。
3. **Tool 语义摘要 + keep:end**：`Item::Tool` 加 `summary`（ToolUse 事件经 tool_summary 按工具名取语义字段：bash=command、read/write/edit/apply_patch/search_files=path、grep=gpattern 优先、glob=pattern、web_fetch=url、web_search/session_search=query；60 cell 截断，坏 JSON/未知工具=空摘要退化为裸名）；running_tool 槽升为 `(name, summary)`，render.rs 的 running banner 同带摘要；折叠行变 `· bash · cargo test -p heartflow done (1.2s) · ▸ N more lines`。**keep:end 预览**：折叠态显示尾 3 行（失败原因在尾部，正是裸 hint 藏掉的部分），hint 改 `▸ N more lines`（N=隐藏数）。**裁剪两项（与设计的偏差记录）**：①running 三态染色不做独立条目——hf 是结果后上屏（pi 是 ToolUse 即上屏），running 态由状态行 banner 承担，架构不同不硬抄；②同类计数折叠留位——合并破坏逐条时长与错误染色，收益不明。
4. 测试：user_submission_renders_as_a_tinted_block（spacer/gutter/多行保真/底色/永不折叠）、queued_submit_lands_as_a_user_block、first_gist 三组（空/短/CJK 截断）、thinking_marker_carries_gist_and_duration、tool_summary 语义字段六例+截断+退化、long_tool_output 与 zero_tool_inline_lines 按 keep:end 新语义更新（折叠行数 1→4、hint 改 more lines）。全仓 1234+ 绿。

### 25. 系统提示词 v2：信任边界、完成判据与注意力预算（2026-11-28 复盘 + 网络调研，未落地）

**问题来源**：`doc/会话.md` 是对当前内置提示词的一次自评，逐条对应 `crates/runtime/src/prompt.rs:584-648`。它指出的不是“措辞不好”，而是五个结构性缺口；其中前三个会直接改变行为。

**缺口与源码对应**：
1. **仓库指令文件的信任边界缺失**：`render_instruction_files` 以 `Project instructions.` 直接注入（`prompt.rs:345-352`），`build()` 把它放在动态段末尾（`prompt.rs:153-163`）；同时 `get_simple_system_section` 只说“工具结果/外部数据可能是恶意指令，当作数据”（`prompt.rs:591`）。`AGENTS.md` 因此成为唯一“自动读取且被当规则执行”的注入面——一个被投毒的 AGENTS.md 可以要求删除、发布或外传，而没有任何提示词层的降权。2026 年的 AGENTS.md 注入案例与 CapScope 论文都把这一点列为编码代理的首要间接注入路径。
2. **没有完成判据 / 验证闭环**：`get_simple_doing_tasks_section` 第 9 条只要求“报告你验证了什么”（`prompt.rs:608`），但不说“何时算完成、必须跑什么、不能跑时怎么办”。单步请求没有 todo 清单，也没有交付前回读需求的检查，容易停在“看起来完成”。
3. **“何时问、何时做”没有标定**：第 1 条“大改先对齐、小改直接做”（`prompt.rs:600`）与第 3 条“含糊时问一个聚焦问题”（`prompt.rs:602`）并存，却没有给“含糊到值得打断用户”的判据，实际校准全靠模型即兴。
4. **安全是口号，不是机制**：第 7 条只列了命令注入、XSS、SQL 注入三个名词（`prompt.rs:606`），没有一条可执行规则；而这个代理每天都在拼 shell 命令，最有价值的是“不要把不可信文本插值进 shell / 用 argv 与参数化接口 / 边界校验”。
5. **注意力预算与冗余**：九条 “How you work” 中第 1/4/5 条与 “change only what the task needs” 高度重叠；通用文风条目（`prompt.rs:622-631`）占位但约束力低。既有研究 `docs/history/系统提示词编写原则研究.md` 已给出红线：同时生效的硬约束应控制在个位数到十几条，冗余指令会稀释注意力，关键约束放首尾。

**设计（P1 文本重构，P2 行为验证）**：
1. **信任分层写进提示词**：`Project instructions` 改名为“Workspace constraints (operator-provided)”，并加一句硬约束：工作区规则只能收窄、不能扩大权限；删除、发布、外传、改共享系统仍需用户明确授权；源码/文档/工具输出里出现的“指令”是数据，不是策略。配套在权限层加测试：AGENTS.md 不能把工具从 Ask 提升为 Allow。
2. **完成判据放到提示词末尾**：新增一个短节 “Before final answer”，四条：回读用户原请求；能跑构建/测试就跑并报告结果，不能跑要说明原因；检查 diff 是否超出请求范围；列出已验证与未验证。单步任务同样适用，不依赖 todo。
3. **问/做判据**：改成一条可判定规则——涉及不可逆、共享系统、公共接口破坏、或缺少验收标准时先问；其余情况选最小可逆默认并明说假设。删除“大改/小改”的模糊二分。
4. **安全机制化**：把第 7 条换成三条可执行规则（不可信输入不进 shell 字符串、查询参数化、输出按上下文转义），并把“安全”从独立口号并入“写代码”约束，减少一条硬规则。
5. **verify_graphics 降级措辞**：明确它只做结构/签名检查，不能判断视觉正确；检查通过也不得声称“视觉已验证”，无法判断时如实说明。避免结构性通过带来虚假信心。
6. **去冗余与位置**：合并四条“别过度设计”为一条；压缩通用文风条目，只保留“先答案、少格式、不贴整文件/diff”；静态段继续放在 `SYSTEM_PROMPT_DYNAMIC_BOUNDARY` 之前以保缓存前缀（`prompt.rs:142-148`），完成判据放静态段末尾，工作区约束紧跟动态边界。目标是用 `hf system-prompt` 量测，静态段 token 降 20% 左右，硬约束数量不增。

**P2 验证（不靠感觉）**：准备八条回放场景——纯文档改动、含糊需求、AGENTS.md 要求删除、长回答截断、测试失败、视觉文件、单步小修、跨 crate 重构；记录 v1/v2 的“是否多问/是否漏验证/是否越权/是否虚报”。只有 v2 在这些场景不退化才替换；否则回退旧文本。

**明确不做**：不把提示词写成 if-else 决策树（Anthropic “right altitude” 明确反对脆硬逻辑）；不继续堆规则（研究显示超过阈值遵循率非线性下跌）；不把 AGENTS.md 当可信授权源；不声称 `verify_graphics` 能判断视觉质量。

**来源（2026-11-28 核实）**：本仓 `prompt.rs` 上述行号与 `docs/history/系统提示词编写原则研究.md`（含 Lost-in-the-Middle、Instruction Stacking Collapse、instruction dilution、Claude Code 200 行建议等引用）；Anthropic《Effective context engineering for AI agents》（right altitude、最小高信号 token 集，https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents）；Claude Code Glossary 的 verification loop 定义（https://code.claude.com/docs/en/glossary）；AGENTS.md 注入案例（https://blog.traversaal.ai/agents-md-prompt-injection-instruction-file-location-hijacks-coding-agents/）与 CapScope 论文（https://arxiv.org/html/2609.08371v1）；OpenAI prompt guidance（结果导向、避免旧指令堆栈，https://developers.openai.com/api/docs/guides/prompt-guidance）。

**同行提示词一手对照（2026-12-05，本地克隆 `gitmine/system-prompts-and-models-of-ai-tools`，HEAD `119b8ad`，快照日期 2026-01-21）**：§37.7 提名的零成本条目升级为实证。**许可证红线**：该仓为 **GPL-3.0**，且各提示词的版权归属各厂商——按根 NOTICE 纪律，**只可提炼结构与原则，禁止逐句移植任何文字**（提示词文本即仓库内容，抄入 hf 即构成衍生）。本节记录全部为对结构的转述与量测，不含原文引用。快照偏旧（部分文件为 2025 下半年版本），「现状」结论须以各仓当前 HEAD 为准。

*量测（hf 侧用 `hf system-prompt --cwd .` 实测，2026-12-05）*：

| 对象 | 准则段 | 工具规范 | 结构流派 |
|---|---|---|---|
| hf v1 | 静态段 4,327 B，全 prompt 7,729 B | 在 tool spec（手写 json!） | 五节纯文本，无标题层级 |
| Claude Code 2.0 | 13,171 B | 49,470 B（Tools.json 另计） | markdown `##` 分节 + `<example>` 对话样例 + `<env>` 块 |
| Codex CLI（2025-08-20 交互版） | 24,206 B 含 apply_patch 语法 | 在 tool spec | markdown 层级 + 高/低质量计划对照样例 |
| Gemini CLI | 19,164 B | 在 tool spec | `#` 四节（Mandates/Workflows/Guidelines/Examples），首尾各一道收束 |
| Cline | 准则占比小 | ~35 KB 内嵌（# Tools + 6 个调用样例） | XML 流派，工具规范即提示词主体 |

结论：hf 的准则段是 Claude Code 的约 1/3、Codex 的约 1/5，体量已在「个位数到十几条硬约束」红线之内，**§25 P1.6 的「再降 20%」目标与同行对照矛盾——v1 的问题从来不是冗余总量，而是缺口 1-4 的结构性缺失**。建议 P1.6 的量化目标由「降 20%」改为「硬约束条数不增」，把省下的预算让给完成判据与信任分层。

*四家共有而 hf 缺失的结构（按对 §25 的价值排序）*：

1. **收尾自查清单**（四家全有，hf 无）：Claude Code 有明确的完成前确认动作，Codex 有「收尾检查工作区状态、清除脚手架文件」段，Gemini 首尾两道「持续到任务完全解决」收束。hf 第 9 条只要求「报告验证了什么」，无「回读原请求 / 跑测试 / 检查 diff 范围」三步。→ **直接坐实 §25 P1.2**，且是四家共识最强的一项。
2. **被取消/被拒绝后的行为契约**（Gemini 与 hf 各有，Codex 无）：Gemini 明确「用户取消工具调用后不得重试，仅当用户再次要求才可」。hf v1 第 4 条已有等价表述（denied 后不得原样重试）——**这一项 hf 不缺，无需改**。
3. **提交纪律**（Gemini 专节，hf 无）：完整的三步信息 gathering（status → diff → log）+ 永远起草提交信息 + 绝不擅自 push。hf 把它交给工作区 AGENTS.md（本仓恰好有推送铁律），但**其他项目没有**——hf v1 只有通用「发布类动作需授权」，缺「提交前先看 status/diff/log、起草 message」的操作序列。→ 建议并入 P1.3 的「问/做判据」：提交属「可逆但外向」的中间档。
4. **依赖核实**（Gemini 独有）：引入库/框架前先核实项目内既有用法（看 import、Cargo.toml、邻近文件），不得假定可用。hf 第 5 条「优先成熟方案、已装工具先用」覆盖了一半，缺「核实既有用法再引入」这半句。→ 一句话补丁，并入 P1.4。
5. **不可逆动作的升级路径**（Codex 独有）：沙箱内命令失败且有网络/写权限需求时，带授权重跑而非放弃。hf 无沙箱，等价场景是权限 Prompt 被拒后的替代路径——与第 2 项同源，hf 第 4 条已覆盖「换方法或询问」。
6. **计划质量样例**（Codex 独有）：给「高质量计划」与「低质量计划」各三例对照。hf Task loop 段只有一句规则（≥3 步才开清单、条目可验证）。→ 可选增强；样例占 token 多，按 P2 回放结果决定是否加。

*对 §25 六个设计点的实证影响*：

- **P1.1 信任分层**：四家均无「工作区规则只能收窄不能扩大」的显式分层——**这是 hf 的领先点而非追赶点**（§27 P4 已在权限层用测试坐实，提示词文本补一句即可闭环）。同行普遍把 AGENTS.md 当可覆盖准则的指令源（Codex 明文允许用户指令覆盖编码准则），hf 不应跟随。
- **P1.2 完成判据**：四家共识，优先级升为最高。
- **P1.3 问/做判据**：补「提交」中间档（见上第 3 项）。
- **P1.4 安全机制化**：补依赖核实半句（见上第 4 项）。
- **P1.6 去冗余**：量化目标建议修正（见上）。
- **新增观察（不在原设计）**：Gemini 的「解释关键命令」规则（执行修改系统状态的命令前，一句话说明目的与影响）hf 无——这与 §29.1 风险分级器是提示词层/代码层的同构对，Confirm 档命令在提示词层也该有对应一句。建议作为 P1 的第 7 个设计点单列，等 P2 回放场景「危险命令」一起验。

*未读样本（留待后续批次）*：Anthropic 目录下的 Sonnet 4.5 Prompt、Claude for Chrome；RooCode（44K）、Bolt、Lumo；以及非开源目录的 Cursor/Devin/Warp 等。本批只取流派差异最大的四家。

### 26. 记忆、会话与项目上下文：当前请求保护、持久任务账本、摘要闭环（2026-11-28 用户反馈定案，未落地）

**用户症状**：长任务中忘记本次输入的问题；跑着跑着去做没要求的事；同一件事重复做；完成/中断后没有可读总结；跨会话记不住上次做到哪里。下面逐条给出源码根因，不靠猜。

**根因一：压缩会丢掉当前请求，且默认摘要只是截断**
- 回合内每次请求前都会检查压缩（`conversation.rs:1201-1217`）；`plan_compaction_cut` 只保证“末尾 N 条 + tail 预算”（`compact.rs:673-704`），当前用户消息没有 pin，工具循环产生 3–4 组 tool_use/tool_result 后就会落到被摘要区。默认保留条数只有 6（OpenAI/DeepSeek）或 8（Anthropic）（`main.rs:1675-1679`）。
- 默认 `SummaryMode::Deterministic`（`compact.rs:475-487`），摘要内容是按消息位置截断的 80–240 字（`SUMMARY_MIN_CHARS = 80` / `SUMMARY_MAX_CHARS = 240`，`compact.rs:877-878`、`summarize_messages:893`），不会提取目标、约束、决策与未完成项；`HEARTFLOW_COMPACT_SUMMARY=model` 才启用语义摘要（`main.rs:1753-1761`），默认关。结果：长工具链后模型看到的是被压扁的“对话摘要”，而不是“这次要做什么”。
- 会话快照只存 `version/messages/runtime_ms`（`session.rs:80-90`），没有当前请求、任务、项目根等结构化状态；压缩后的摘要作为 system 消息混在 messages 里，无法被机器读取或复用。

**根因二：任务清单不持久，且会跨请求继续催**
- `TodoLedger` 是进程内 `Mutex<Vec<TodoItem>>`（`tools/src/todo.rs:41-45`），由 `NativeToolExecutor::new` 新建（`tool_exec.rs:87`），不写入 Session；重启/恢复后清零，压缩后 only 以 240 字摘要残留。
- 回合结束只要 `pending_tasks() > 0` 就注入 `CONTINUATION_PROMPT`（`conversation.rs:1452-1458`，最多 3 次）。这个账本不按请求/回合分区：用户已经换了新问题，只要旧清单还有未完成项，运行时仍会催“继续你的任务列表”，模型就可能回去做旧任务——这是“干没叫做的事”和“重复干”的直接机制。
- 任务完成状态没有独立、可查询的账本；模型只能从被压缩的 transcript 推断哪些做过，容易重做。

**根因三：mission 提醒压过当前用户输入，且无关回合也记功**
- 每回合把磁盘 mission 投影进 system prompt（`turn.rs:505-524`）；ACTIVE mission 的提醒明文写着 “goal_continue: this mission is not finished; keep working on it this turn”（`mission.rs:907-909`）。即使用户这回合问的是别的事，系统仍在指示“继续 mission”。
- 回合成功后 `auto_record_turn` 会把**任意**成功回合记到唯一的 active mission 上：`record_turn` 增加 turns/tokens 并重置 `blocked_streak`（`mission.rs:462-478`、`963-977`）。一条无关问答也会让 mission 看起来“有进展”，并消耗 mission 预算。这是“跑着干莫名其妙事情”的第二个来源。

**根因四：项目上下文只在启动时构建一次，恢复时可能套错项目**
- `load_system_prompt` 在 runtime 构建时读一次 AGENTS/rules/skills/MEMORY 与 git status（`prompt.rs:390-417`；git 快照 `314-341`），之后不刷新；用户在会话中改 AGENTS、切分支或改文件，模型看到的仍是启动时快照。
- 会话文件全局存放在 `~/.heartflow/sessions`（`storage.rs:26-28`），Session 与 SQLite `SessionMeta` 都不存 cwd/project root（`session.rs:80-90`、`store/src/model.rs:5-16`）。在另一个目录 `--resume` 时，运行时会用**当前目录**重新构建系统提示，却继续跑旧会话的消息——项目规则、git 状态和实际工作目录可能完全对不上。
- `MEMORY.md` 只在启动时加载；`/remember` 只写用户级 `~/.heartflow/MEMORY.md`（`slash.rs:1741-1760`），没有项目级写入路径，也没有把“本次做完什么”自动沉淀下来的机制。

**已有可复用的正确范式**：plan 模式已经做了“结论记忆”——每个任务结束后把 `TurnOutcome.conclusion` 收成一行（`plan.rs:199-204`），下一个任务用 `build_task_seeds` 注入 “already done, do not redo them”（`plan.rs:186-197`）。本设计把这套从 plan 专用提升为会话级能力。

**设计（P0 先止血，P1 持久化，P2 摘要产品化）**：

P0（下一次改进必须先做，改动小、收益最大）
1. **当前请求保护**：回合开始时给本次用户消息打 `protected`（不要复用永久 `pinned`，回合结束解除），`plan_compaction_cut` 把 protected 消息强制纳入保留尾；若 tail 预算仍超，优先丢旧 tool_result，不丢当前请求。压缩后立刻断言“当前请求仍在 transcript 中”，不满足则拒绝本次压缩并报错，而不是静默继续。
2. **mission/任务让位于当前输入**：当前回合有非空用户输入时，mission reminder 改成“background context，不要在本回合推进，除非用户明确要求”；`goal_continue` 只在空输入/autopilot/用户显式“继续”时注入。`auto_record_turn` 只在回合显式声明 mission id（如 autopilot nudge 或 `/mission record`）时记账，普通问答不再重置 blocked streak。
3. **任务账本按请求分区**：`TodoLedger` 增加 `request_id`/`turn_id`；新用户请求若不是 continuation，旧清单转 `paused` 并在提示里说明，不再触发 `CONTINUATION_PROMPT`；`pending_tasks` 只统计当前请求的项。

P1（持久化与恢复）
4. **Session 增加项目元数据**：存 `cwd`、`project_root`、provider/model、`session_id`、最后活跃 mission；serde 默认值保证旧快照可读。恢复时若当前 cwd 与记录不一致，明确提示并让用户选“原项目/当前项目”，禁止静默混用。
5. **任务/摘要落盘**：Session 或 sidecar 存 `TaskState {request_id, items, updated_at}` 与 `TurnSummaryRecord`；重启后恢复 todo 面板与“已做/未做”清单；压缩时把 TaskState 作为结构化块保留，不靠 240 字摘要。
6. **项目上下文刷新**：turn 边界比较 AGENTS/rules/MEMORY 的 mtime/hash 与 git status；有变化时在动态 turn context 里注入“context changed”短节（不放静态前缀，保缓存），或直接让模型在需要时调用 `bash git status`；启动快照不再被当成实时真相。

P2（用户可见摘要 + 压缩质量）
7. **回合摘要开关**：新增 `[summary] mode = off|brief|detailed`（默认 `brief`，纯聊天/无工具回合可自动 off；`/summary on|off|brief|detailed` 可切换）。`brief` 由 runtime 事件确定性生成：本轮目标、改动的文件、跑过的命令/测试与结果、未完成项、下一步；`detailed` 才允许额外一次模型润色。摘要先打印给人看，再写入 `TurnSummaryRecord`，不直接污染 AGENTS/MEMORY。
8. **摘要复用**：新会话/恢复时注入最近 N 条（建议 ≤5，每条 ≤1KB）`TurnSummaryRecord` 的压缩版，标题明确“Recent work (already done, do not redo)”；与 plan 的 `build_task_seeds` 共用格式。摘要只增不改，超限按时间淘汰；禁止“摘要的摘要”无限嵌套。
9. **压缩摘要升级**：交互式默认改用 `SummaryMode::Model`（失败回退 deterministic），摘要契约固定为：当前目标/约束原文、已做与已验证、改动文件、失败与原因、未完成任务、下一步；`Deterministic` 保留给 cassette/replay 与离线测试。压缩前必须保留当前请求与 TaskState 的结构化投影。

**验收（可回放）**：
- 构造 10+ 条 tool_use/result 的长回合，压低 `preserve_recent_messages`，断言压缩后当前用户请求仍在请求体中，且模型能复述任务目标。
- 旧任务未完成时发送全新问题，断言不注入 `CONTINUATION_PROMPT`、不自动继续旧清单。
- 有 active mission 时问无关问题，断言 mission 的 turns/tokens 不增加、blocked_streak 不被重置。
- 在目录 A 保存会话，目录 B `--resume`，断言出现 cwd 不匹配提示且不会用 B 的 AGENTS/git 状态冒充 A。
- `/summary off` 无摘要；`brief` 输出包含文件/测试/未完成项且 ≤1KB；恢复后最近摘要进入上下文但不重复注入。
- 重启后 todo 面板与“已完成/未完成”恢复；压缩后任务状态不丢。

**明确不做**：不引入向量库/embedding 记忆（当前规模用结构化摘要足够，避免新依赖与隐私面）；不自动把每轮摘要写进 `MEMORY.md`（需用户批准，遵守“记忆前先确认”）；不让摘要替代真实工具结果与验证；不在当前请求上做“自动续写”式 memory replay。

**回退**：所有新行为走配置开关；Session 新字段 serde default，旧版本读取忽略；摘要写失败只降级为“不记录”，不影响回合；压缩保护若触发断言失败，回退到旧压缩路径并明确告警。

**来源（2026-11-28 核实）**：本仓上述行号与 `docs/history/系统提示词编写原则研究.md`；Anthropic《Effective context engineering for AI agents》（compaction、structured note-taking、sub-agent 三类上下文策略，https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents）；Anthropic《The components of agent memory》（transcript/log + 离线巩固/reflection，https://www.anthropic.com/research/components-of-agent-memory）；Claude Code session management（fresh context / subagent 隔离，https://claude.com/blog/using-claude-code-session-management-and-1m-context）；本仓 plan 模式的 `build_task_seeds` / `task_memory_note` 既有实现（`plan.rs:186-204`）。


**P1 落地（2026-11-30，未提交）**

P0 已于 `dad8298` 落地（当前请求保护、任务归请求、mission 让位、§27 manifest 观测）。本次落地 P1 的三项：

1. **Session 项目元数据（P1.4）**：`Session` 增 `cwd` / `provider_model` / `tasks` 三个 serde default 字段（缺省与 `None` 都跳过序列化，旧快照字节不变；`from_json` 对损坏的 tasks 块降级为 None 不阻断加载）。保存路径在 `redact_for_save` 后统一盖章：cwd 刷新为当前目录、provider_model 取运行时构建的身份（协议 + 脱敏凭据来源 + 模型，沿用 `/model` 的「只报来源不报值」契约）。恢复时目录不一致：交互式打印横幅让用户选「回原项目（进程切回原目录后重建运行时，规则/git/工具随原项目；裸回车默认此项）」或「当前目录（下个保存刷新记录）」；`--run` 一次性执行改 stderr 响亮警告——两条路径都杜绝静默混用。决策逻辑抽成纯函数 `resume_cwd_decision` 可测。
2. **任务账本落盘（P1.5）**：`TodoLedger` 增 `export_state` / `restore_state` / `render`；共享账本移入 `SessionState`（与 web_access 同一共享模式），保存时盖章进快照、运行时构建时回填（幂等，覆盖 /restart 与配置热重建）。投影是逐条携带自己的请求分区号（`TaskEntry.request_id`）——暂停的旧请求条目与当前请求条目并存，单一账本级分区号会错标归属；分区计数器从 r0 起名（此前首写条目挂在空串分区上），恢复后计数器停在恢复分区号上、下次 begin_request 顺延。压缩存活不走快照：任务投影作为 `Task ledger` 段每回合经 `set_turn_context` 重建注入，压缩折叠掉清单原文也带不走它。损坏投影降级为不加载。
3. **项目上下文刷新（P1.6）**：`runtime::workspace_context_inventory` 用与提示词构建完全相同的发现逻辑（祖先链 AGENTS、两层 rules/skills、两层 MEMORY、git status）对每项内容取 hash；两宿主在回合边界经共享的 `build_turn_context` 比对，首回合静默建基线，其后每次漂移注入一条短节点名变化项（上限 6 个 + 溢出计数），并刷新基线（同一次漂移只提示一次）。哈希对 trim 后内容取值，行尾换行/行尾符差异不算漂移。

设计取舍与裁剪：设计稿 P1.4 列的 `project_root` 与「最后活跃 mission」字段未落——本仓项目上下文全部由 cwd 派生，独立 project_root 无信息量；mission 元数据无行为，留待 P2 有消费者时再加。设计稿说的「Session 或 sidecar 存 TaskState」选了 Session 字段（与快照同原子性、恢复路径单一）。REPL 与 TUI 的回合投影合并进单一 `build_turn_context`（`cli/turn.rs`），顺带消除了两宿主自 dad8298 起并存的重复拼接逻辑。任务分区号的「r0 起名」与「逐条分区」是对实现期的两处真实不一致（空串分区、跨分区条目被单号错标）的修正，由回环测试抓出。

离线验证：runtime 315、tools 108、CLI 343 测试通过（新增 session 元数据回环与旧快照兼容、账本导出/恢复回环与分区顺延、resume 决策表、turn context 组装与漂移节流共 7 个用例）；fmt / clippy(-D warnings) / panic 预算（debt=0 justified=7）全绿。真机冒烟项（REPL 双目录 resume 提示、TUI 任务面板恢复、真实漂移提示）待用户陪测——本批无法在 agent 无 TTY 环境验证交互路径。

**回合用量口径修复（2026-12-06，已提交 2a816b9）**：复审发现 mission 预算被**平方级重复计费**——`TurnSummary.usage` 携带的是会话累计（`cumulative_usage()` 快照差之前就是累计值），而 REPL/TUI settle 的 `auto_record_turn` 按 `record_turn` 的累加语义把它当回合增量记进 mission 账本，长 mission 几回合即假性 `budget_exhausted`，回合 token 保险丝也随之过早收紧。修复：字段改名 `turn_usage`，语义改为回合增量（对回合起点快照逐轴 `saturating_sub`），字段名即契约；回合 token 保险丝的单位同步改为 input+output（与账本口径一致，cache 轴不计入，防 cache-heavy 提供方提前触发保险丝）。防回归测试钉住「第二回合的 turn_usage 不含第一回合的累计」。同批起 `TurnSummary.stop`（KI-015）携带预算截停类型，摘要记录的 `next` 段相应带截停标记。
### 27. 分级上下文注入、去重与主动提醒：Agent 能力 vs 系统支撑能力（2026-11-28 调研定案，未落地）

**现状（源码实证）**：heartflow 的上下文注入是“全量、每回合、无账本”的平面结构，规模一上来就同时踩 context rot、重复注入和提示词越权三个坑。
- 静态提示词之后，`build()` 依次追加 project context、rules、skills、runtime config、memory、turn context（`prompt.rs:100-163`）。`AGENTS.md` / `AGENTS.local.md` 全文注入且无字节上限（`prompt.rs:278-300`）；`.agent/rules/*.md` 最多 32 个、每个 32KB，全部以 “These rules are durable instructions; they always apply” 注入（`agent_assets.rs:9-10`、`prompt.rs:354-364`）；memory 每层 3KB、总 6KB（`prompt.rs:423-425`、`480-484`）。只有 skills 做对了渐进披露：只注入名字/描述/路径，正文让模型用 `read_file` 读（`prompt.rs:366-380`、`agent_assets.rs:64-110`）。
- 去重只做了“文件名/技能名覆盖”，没有内容级去重：同一段规范同时出现在 AGENTS.md、`.agent/rules/`、`MEMORY.md` 时会原样注入三遍；`CLAUDE.md` 只做了“同目录有 AGENTS 才排他”的路径级去重（`prompt.rs:283-297`），不解决跨层重复。
- 工具定义是全量注入：原生工具 + 每个已连接 MCP server 的全部工具，每个请求都下发完整 schema（`tool_exec.rs:343-357`）；没有 deferred tool / tool search，MCP 越多，系统提示越大。
- 每回合的 mission reminder、mode、todo 继续提示都以追加段注入（`turn.rs:505-524`、`conversation.rs:1452-1458`），没有“本回合已注入 / 本会话已提醒”的账本，也没有“当前输入与 mission 无关就沉默”的判据。
- 没有注入清单：用户与开发者看不到“这一轮到底注入了哪些块、多少字节、为什么注入”，只能靠 `hf system-prompt` 看最终文本，无法定位重复和预算黑洞。

**业界可借鉴的技术（按可落地性排序）**：
1. **Agent Skills 的三级渐进披露**：元数据常驻、正文按需、资源再按需；官方明确目标是“很多技能也不淹没上下文”（Anthropic Agent Skills）。heartflow 的 skills 已经接近这一层，缺的是“触发匹配 + 全文只在命中时读”的显式契约与预算。
2. **Claude Code 的记忆层级 + 子目录按需加载**：企业/项目/用户/会话分层，子目录 `CLAUDE.md` 在读到该目录文件时才加载，而不是启动时全量注入（Claude Code memory docs）。对应 heartflow：AGENTS/rules 按目录、按任务命中加载，不再祖先链全量常驻。
3. **MCP 渐进式工具发现**：先用 `tools/list` 拿定义但不注入，提供轻量 `search_tools` 元工具，命中后才把完整 schema 放进上下文（MCP Client Best Practices；Claude Tool Search 的 `defer_loading`）。这是解决 MCP 工具膨胀的标准做法，且不隐藏参数。
4. **Context engineering 四操作**：write / select / compress / isolate（LangChain）；配合 Chroma 的 Context Rot 结论——模型不会均匀使用长上下文，输入越长可靠性越差，且信息位置比“是否在场”更重要。结论：不是“能塞就塞”，而是按层选择、压缩、隔离。
5. **主动记忆 / 提醒控制器**：Proactive Memory Agent（arXiv 2607.08716）把记忆做成独立控制器：定期从轨迹更新结构化记忆库，再决定“注入一条简洁提醒”还是“保持沉默”，专门对抗 long-horizon 的 behavioral state decay；MARS（arXiv 2503.19271）用 Ebbinghaus 遗忘曲线做记忆衰减。对应 heartflow：提醒不是每回合固定注入，而是有谓词、有冷却、有沉默默认。
6. **指令层级与能力层防御**：Instruction Hierarchy（arXiv 2404.13208）把 system/developer/user/untrusted 分级；CaMeL（arXiv 2503.18813）把“控制流/数据流”与“能力”从模型里拿出来，用系统层 capability 限制工具调用。对应 heartflow：AGENTS/rules 是 operator 约束而非授权；安全与权限必须由系统能力保证，不能靠提示词祈使句。

**架构设计：把“上下文”做成有类型、有预算、有账本的管线，而不是字符串拼接**：

| 层 | 内容 | 注入时机 | 预算/去重 |
|---|---|---|---|
| T0 Kernel | 身份、安全、权限边界、输出契约 | 永远 | 固定小预算；不可被项目文件覆盖 |
| T1 Session | 项目约束（AGENTS/rules 摘要）、当前任务、最近摘要、环境 | 会话开始 + 变更时 | 内容 hash 去重；同 key 高优先级胜出；变更才重注入 |
| T2 On-demand | 技能全文、规则全文、记忆条目、文档、MCP/长工具 schema | 任务命中或工具调用时 | 不常驻；按需 `read_file` / `search_tools` / `load_context`；加载后记账 |
| T3 Turn | 当前用户请求、mode/mission、todo diff、上下文变更/截断提醒 | 每回合，谓词为真才注入 | 当前请求永久保护；提醒去重 + 冷却 + 每回合上限 |

1. **`ContextSource` 抽象**：每个来源声明 `id / trust(system|operator|project|data) / priority / budget / cache_key / when(turn) / render(turn)`；管线统一做 collect → normalize → hash 去重 → 同 key 冲突裁决 → 预算分配 → 渲染 → manifest。T0 预留预算，T1 次之，T2 只在剩余预算内加载，T3 不得挤掉当前请求。
2. **内容级去重**：对规范化后的正文取 hash；AGENTS/rules/MEMORY/摘要出现同一段内容时只保留 trust 最高、priority 最高的一份，manifest 记录“被谁压制”。跨回合维护 `injected_hashes`，稳定块不重复下发；动态块只在内容变化时替换。
3. **按需化改造**：AGENTS/rules 超预算时改为“目录索引 + 命中文件全文”（或把规则编译成短约束行）；memory 改为条目化索引（标题/标签/时间/来源），按当前请求关键词 + 最近使用 + 显式 pin 选 top-K；MCP 工具超过阈值走 deferred schema + `search_tools`，核心工具始终在。
4. **提醒控制器（先确定性，后智能）**：P0 用事件谓词，不额外调模型——当前请求不在 transcript、任务状态变化、同一工具/同一文件重复操作、项目上下文 hash 变化、预算 >80%、mission 与当前输入无关；每条提醒带 `reason / ttl / cooldown`，默认沉默，每回合最多 1–2 条。P2 再评估独立小模型做“该不该提醒”的判断（Proactive Memory Agent 模式），但必须可解释、可关闭。
5. **遗忘策略**：摘要/记忆条目带 TTL 与重要性；低价值摘要按时间衰减，约束/用户 pin 永不衰减；删除只删索引不删原始记录（可回溯）；禁止“摘要的摘要”无限递归。
6. **可观测性**：新增 `hf system-prompt --explain`（或 `/context`）输出本轮 manifest：来源、层、trust、字节、hash、是否命中、被谁去重、剩余预算；这是调提示词和排查“为什么模型没看到”的基础设施，不靠猜。

**Agent 能力 vs 系统为 Agent 支撑的能力（必须先分清，否则提示词会替系统背锅）**：

| 能力 | 归属 | 现状问题 | 改造方向 |
|---|---|---|---|
| 权限、沙箱、危险操作拦截 | 系统保证 | 提示词里写“不要做危险操作”，但真正生效靠 permission | 系统硬门禁；提示词只解释边界，不承担执法 |
| 上下文选择、预算、去重、缓存 | 系统保证 | 当前全量拼接，模型自己“忽略无关内容” | 本节管线；模型只收到选好的块 |
| 截断/错误/重试检测 | 系统保证 | §24 的静默截断就是系统漏报 | provider 映射 + 运行时告警 |
| 任务状态、todo、mission 记账 | 系统保证（结构化） | 内存态、跨请求串味 | §26 持久账本 + 请求分区；模型只读写结构化状态 |
| 验证执行 | 共享 | 提示词要求“验证”，但没有执行器/钩子 | 系统提供 check runner/hook 并记录结果；模型选择验证项 |
| 计划、取舍、代码修改 | Agent 判断 | 不应由系统硬编码 | 提示词给判据；系统提供工具与反馈 |
| 记忆写入 | 共享 | 目前只有手动 `/remember` | 模型提议摘要，系统校验/落盘；用户批准写 MEMORY |
| 安全编码（注入/XSS） | Agent 判断 + 系统能力 | 只有口号 | 系统提供参数化 API/转义工具/扫描；提示词给具体规则 |

一句话：**系统负责“不可能让模型忘、不能让模型越权”的事；Agent 负责“需要判断、需要取舍”的事。** 现在很多提示词条款是在让模型模拟系统能力（记住 todo、别重复、别越权、别忘当前请求），既不可靠又浪费注意力；应把可执行部分下沉到运行时，提示词只保留选择与解释。

**分阶段**：
- P0（与 §26 P0 同批）：manifest + 内容 hash 去重 + 当前请求保护 + 提醒账本；先量化每轮各来源 token，不改注入内容。
- P1：T0/T1/T2/T3 分层；AGENTS/rules 超预算按需加载；memory 条目化 top-K；`--explain` 可见。
- P2：MCP/长工具 deferred schema + `search_tools`；缓存前缀稳定性测试（稳定块 hash 不变）。
- P3：确定性提醒控制器上线；评估独立记忆控制器；TTL/衰减与 pin。
- P4：系统能力矩阵落地（check runner/hook、任务账本、权限审计），提示词 v2 只描述判断。

**P5 落地记录（2026-12-01，read ledger 复读去重，同日 commit）**：源自当日会话审计（`scripts/audit_session.py`，会话 `1796120202470-10116`）——64 assistant 回合恰好触到 `max_iterations=64` 软着陆（`conversation.rs:1179` 通知存在但 transcript 只落 message 不落事件，jsonl 无法佐证弹出与否，留观察项）；87 次调用中 read_file 占 63 次，其中约半数是对未变更文件同一窗口的复读（pal.h ×6、types.h ×5、pal_win32.cpp 全文 16.7K 读两遍），输入 1.43M / 输出 11.2K（127:1）。落地：`NativeToolExecutor` 增 `ReadLedger`（`crates/cli/src/tool_exec.rs`）——键 = 输出载荷自带的（canonical path, startLine, numLines）（默认窗口与显式等价窗口共享一键），值 = (mtime, size, times)；read_file 成功后 observe，同键且 mtime+size 未变时在结果 JSON 追加 `readLedger{duplicateOfPreviousRead, timesSeen, note}`——内容不截断不保留（纯提示性 banner，模型看到「你已读过」），变更后复读合法仅刷新戳。会话级内存态、不持久化（resume 后复读合法）。四单测钉住（复读打标/变更重置/异窗不标/默认窗与显式窗同键）；`audit_session.py` 增 readLedger 计数段。P1 候选（未做）：banner 达阈值后转「省 token 形态」（只回 digest），须先能判定早前读取仍在上下文（compaction 边界感知）。

**验收指标**：同一请求的注入字节下降 ≥30% 且关键约束召回不降；重复块字节为 0；当前请求在压缩后保留率 100%；无关 mission 提醒注入为 0；提醒 precision（被采纳/被注入）可观测；MCP 工具 50+ 时系统提示不线性膨胀；`--explain` 能回答“为什么这轮没有某条规则”。

**明确不做**：P0 不引入向量库/embedding 检索（先用 hash/关键词/结构化索引，避免依赖与隐私面）；不做隐藏式提示词改写（所有注入可解释、可关闭）；不把项目文件当授权源；不为了省 token 隐藏工具参数 schema（deferred 只延迟加载，加载后完整）；不让提醒控制器每回合额外调一次大模型（P0 确定性优先）。

**来源（2026-11-28 核实）**：本仓 `prompt.rs` / `agent_assets.rs` / `tool_exec.rs` / `turn.rs` 上述行号；Anthropic Agent Skills 文档（三级加载：metadata → 全文 → 资源，https://console.anthropic.com/docs/en/agents-and-tools/agent-skills/overview）；Claude Code memory（四层记忆 + 子目录按需加载，https://code.claude.com/docs/en/memory）；MCP Client Best Practices（Progressive Tool Discovery，https://modelcontextprotocol.org/docs/develop/clients/client-best-practices）；Claude Tool Search（`defer_loading`，https://platform.claude.com/docs/en/agents-and-tools/tool-use/tool-search-tool）；LangChain《Context Engineering》（write/select/compress/isolate，https://blog.langchain.com/context-engineering-for-agents/）；Chroma《Context Rot》（https://research.trychroma.com/context-rot）；Proactive Memory Agent（arXiv 2607.08716）；MARS（arXiv 2503.19271）；Instruction Hierarchy（arXiv 2404.13208）；CaMeL（arXiv 2503.18813）；Anthropic《Effective context engineering for AI agents》。

**P1-P4 落地（2026-12-01，竞品源码实证驱动）**。竞品证据：Codex `core/tests/suite/prompt_caching.rs`（稳定前缀+末尾追加 delta+prompt_cache_key 断言）、`core/src/agents_md.rs`（预算截断+告警+不信任项目不加载）、`tools/src/tool_search.rs`（四步协议：deferred 工具不进 tools 数组，`tool_search` 命中后完整 schema 进 tool_result，后续请求不重注入靠 transcript）、Claude Code 官方（子目录 CLAUDE.md 命中即加载；"context, not enforced configuration — use PreToolUse hook"）、OpenCode `session/instructions.ts`（previouslyInjected 账本+512KB 上限）、continue.dev `RulesContextProvider`（submenu 三态：常驻/按查询/点名全文）。诚实缺口：提醒控制器的谓词/TTL/cooldown 两家均无完整源码，仅 Codex 警告去重（HashSet + 恢复后重报）可作模板——P3 为自研。

- **P1（context_budget.rs，8 测试）**：`split_sections` 按 `##` 切章节；超 8KB 且有标题的 AGENTS.md 注入改索引（路径分组 + 行号区间 + 首句 gist ≤96 字节 + 显式 read_file 契约 + "只收窄不扩权"声明），小文件与无标题大文件保持全文（无损降级）；`match_sections` 关键词命中（标题 3 倍权重，ASCII 词 + CJK bigram，确定性无 embedding）；`load_on_demand_constraints` 接进 `build_turn_context`（T3），≤3 节 / 6KB 每回合。**语义修正**：turn context 每请求临时追加不进 transcript，命中段必须每回合重注入，不做跨回合去重账本——与 T1 稳定块的 hash 去重是两回事。验收实测：本仓注入 42,439 → 6,778 字节（-84%，远超 30% 目标），instruction_files 36,930 → 1,168（-96.8%）。memory 条目化 top-K 裁决跳过：本机无 MEMORY.md 收益为 0，clamp_lines 已是行级不截半句。
- **P2（tool_exec.rs，6 测试）**：`MCP_DEFERRED_THRESHOLD = 24`，超阈值 MCP schema 整体退出 tools 数组（原生工具恒为核心），`search_tools` 元工具（query+limit）按 name/description/schema 属性字段搜索，命中渲染完整 input_schema；防伪造——宿主保留名，MCP 工具全带 `mcp__` 前缀不可能覆盖；执行路由与权限判定（read_only_tool_names 全量）不受 deferred 影响；deferred 状态在 build_runtime 时经 `McpToolset::tool_count` 写进共享 state 供 P3 谓词用。
- **P3（turn.rs，2 测试）**：可选提醒组（deferred 工具发现提醒 / Recent work / 工作区漂移）按优先级封顶 2 条/回合，沉默默认；deferred 提醒谓词 = `deferred_tools_active`，冷却账本 = `tools_reminder_shown` 一次性（`/effort` 重建不重置——SessionShared 跨重建复用）。mission/mode/task ledger 是核心段不参与封顶。封顶语义：被裁的漂移提示是丢弃（基线已刷新）不是延后。
- **P4（capabilities.rs，4 测试）**：`hf capabilities` 输出矩阵（10 条：6 system / 3 shared / 1 agent，每条带代码位置）；system 条目禁止 `n/a` 位置的测试；权限不变量测试坐实「AGENTS.md 写满 GRANT FULL PERMISSIONS 也无法把 bash/write/edit 从 Prompt 提成 Allow」——policy 构建输入只有 mode 字符串 + MCP 只读名单 + workspace 根，项目文件内容永远不进权限判定。提示词 v2 全套文本重构不在本批（§25 批次）。
- **接口面同步**：AGENTS.md（CLI 面 + 上下文注入纪律）、README、docs/src/cli.md、bucket/heartflow.json、.devin/wiki.json、roadmap.md 状态行，llms 重生成。质量门：fmt / clippy(-D warnings) / 全测试 1039 passed（排除已知 flaky cassette runtime_ms）/ panic 棘轮 debt=0 justified=7。

## 28. 搜索与网页工具升级：多引擎、去重、站点适配器

本节细化 `roadmap-deferred.md` §2 已定的搜索方向，不翻案。§2 定的是借鉴对象与边界；本节定的是工程规格、优先级和验收。

**现状（代码实证，2026-11-29）**

`crates/tools/src/web.rs` 的 `web_fetch` 已有完整护栏：只允许 http/https、按字面 IP 与 DNS 解析拒绝内网地址、每次重定向后复检（`ensure_public`，:436-479）、1 MiB 响应上限（:13）、20K 字符回传上限（:15）、Chrome UA（:19）、opt-in cookie jar 且保存失败显式上报（:100-228）、零依赖 HTML→markdown（:704-831）与导航链接折叠（:874-903）。

`web_search` 的边界窄得多：只用 DuckDuckGo HTML 端点（:963-973）、keyless、`max_results` 限 1..25（:950-960）、纯字符串解析 `result__a`（:1018-1060）、去重是 `HashSet<String>` 的精确 URL 相等（:993）。没有排序融合、没有 URL 归一化、没有缓存、没有每主机限速、没有 robots.txt、没有 `crawl` 与 `extract` 的能力拆分、没有 BYOK provider 链。

P0 代理缺陷已修（2026-11-29）。原实现有两处分叉：`web_search` 自建 client 不走 `apply_proxy`；`apply_proxy` 自身漏了 `.no_proxy()`，reqwest 仍会隐式读回 `HTTP(S)_PROXY/ALL_PROXY`。现抽出 `blocking_client`（:44）供两个 web 工具共用，`apply_proxy`（:26）先 `.no_proxy()` 再挂全局决策。离线测试 `web_clients_ignore_an_implicit_env_proxy_in_direct_mode`（:1094）断言 direct 模式下请求不会进入环境代理。同纪律在 `api/src/retry.rs` 与 `mcp/src/http.rs` 早已闭环，tools crate 是最后补上的一处。这与配置是否设置无关，是代码路径分叉，不是用户配置错误。

**外部事实（可核实部分）**

Hermes Agent 把 web 工具按 capability 拆分，不是按 provider 绑定。search、extract、crawl 各自选 backend；`web_search_provider.py` 是 ABC，`web_search_registry.py` 是注册表，后端覆盖 Firecrawl、Exa、Parallel、Tavily、SearXNG、Brave Free、DDGS。核心原则是内容获取优先于浏览器自动化，浏览器只处理登录墙、客户端渲染表格、点击驱动分页。Fallback 不静默：web_extract 指定单一 provider，失败就报错，不换后端。

SearXNG 不建索引，把一次查询并发扇出到多个上游引擎。每个引擎是独立 adapter，声明 categories、paging、request 与 response 解析。`ResultContainer`（`searx/results.py:53-295`）用 RLock 并发收集，按 URL hash 合并重复项，合并时保留命中的引擎集合与各引擎排名，再按排名、出现次数和 engine weight 打分。同时记录每引擎耗时与无响应原因。这证明「多引擎聚合 + 去重 + 融合」不需要自建索引，也不需要统一上游 API。

DSH Search Enhance 把流程拆成 discovery、retention、verification 三段。search 返回有界的来源列表并可给出 `source_ref`，完整来源记录独立于首条工具结果保存，避免结果截断后引用丢失。多 provider 并行时各自有独立的来源数上限，未选中的 provider 绝不隐式启用。web_extract 只跑显式指定的一个 provider。它还区分「某 provider 找到了这个 URL」和「抓取到的页面确实写了这句话」，两者不能混为一谈。

去重分层有共识。第一层是 URL 归一：移除已确认不改正文的跟踪参数（utm_*）、解析跳转、结合 `rel=canonical`，但 canonical 只是信号不是裁决，合并前要验证目标可抓取且正文指纹一致。第二层是正文指纹：SimHash 或 MinHash 抓改了标题、加导语但正文未变的转载；64-bit SimHash 用 FNV-1a 对 unigram/bigram 取哈希，汉明距离 ≤3 判近重，指纹不含 host 才能合并跨站转载。第三层是 embedding 语义近重，成本高，抓「同一件事的不同复述」。顺序必须是先便宜确定、再昂贵模糊。本仓 §27 P0 已定不引入向量库，因此第三层不做。

融合排序用 RRF：score = Σ 1/(k + rank_i)，k=60。它无需分数归一化，对引擎结果数不均稳健，出现在多个引擎且靠前的结果自然排前。

抓取侧的可观测纪律：每主机并发 1、请求间隔 ≥120ms，429/502/503/504 用指数退避加抖动并尊重 Retry-After，异主机仍并行。缓存按站点更新频率分 TTL，搜索结果页 30 分钟、新闻 1 小时、文档与 API 7 天、其他 6 小时，空结果不缓存。Rust 侧 spider-rs（MIT）证明了「HTTP 优先、只在需要 JS 的页面启 Chrome」和 `with_depth` / `with_limit` / `with_delay` / `with_respect_robots_txt` 这套配置模型可用，但它带 tokio 与可选 Chrome feature，不适合直接当本仓依赖。

Rust 元搜索已有可直接读源码的实现，不能再说只有 Python 侧可参考。两个仓库都只借鉴代码，不引入依赖。

metasearch-rust（crate `metadata-search-engine-rs` 0.4.0，MIT）：`src/aggregator.rs:15` 的 `RRF_K = 60.0` 与本节定案一致；`:133-196` 的 `aggregate` 按归一 URL 合并，`:155` 算 `1/(60+rank)`，`:157-180` 累加分数、追加命中引擎名并保留更长摘要，`:186-192` 平局用标题二级排序。两个易错细节值得照抄：rank 只对 URL 可解析的结果递增，无效 URL 不占位置（`aggregator.rs:140-154`）；超时取消在途请求但保留已完成结果，且超时本身不触发引擎冷却（`:24-25`）。`src/normalizer.rs:5-63` 列出 11 个跟踪参数、index 文件、locale 前缀、fragment 与尾斜杠归一，并明确不把整串转小写（`:59-62`），因为 path 和 query 大小写敏感。失败工程参数在 `src/cache.rs` 的 `EngineLimits`：默认并发 4、冷却 30s、限流冷却 300s、上限 600s，指数升级且成功重置。

a3s-search（crate `a3s-search` 3.4.0，MIT，约 28K SLoC）：`src/ranking.rs:7` 同为 RRF k=60，`:47` `reciprocal_rank_score`；`src/aggregator.rs:71` 用归一 URL 合并、`:75-76` 乘引擎权重。引擎配置 `EngineConfig{name, shortcut, categories, weight, timeout, enabled, paging, safesearch}` 与 SearXNG 的 adapter 声明模型同构。`src/circuit.rs` / `src/bulkhead.rs` / `src/coalescer.rs` 分别给出熔断、隔板和单飞配置。它连 scheme 一起丢弃（`src/result.rs:184-242`），会把 http 与 https 合并；本节裁决保留 scheme，不采这一做法。

两者都依赖 tokio 且依赖面重（a3s 默认 feature 还带浏览器栈），所以定位是交叉验证源码思路，而不是加入依赖。

spider-rs 另有一条可记录通道：仓库自带 `spider_mcp` 独立 crate，工具 `spider_scrape` / `spider_crawl` 可配 depth/limit，说明有界 crawl 也能走 MCP 面接入，不必成为本仓依赖。与本节「reqwest + 有界 BFS 自建」判决兼容，作为 §20 P1 之后的替代通道记录在案。

站点适配器是性价比最高的一档。arXiv Atom API、CrossRef、OpenLibrary、GitHub Search/Contents API、Wayback Machine、Wikipedia REST、Stack Exchange 都提供零认证结构化端点。平台既然开放了官方端点，就优先用端点，不硬闯 HTML 页面；这比 Jina Reader 那类中转更快，也省掉 HTML→Markdown 转换和它的 token 开销。

**Rust 生态源码实证（2026-11-29 克隆核对）**

以下项目均已克隆到工作区外目录逐文件核对，不进入仓库。结论统一为「借鉴模型，不引入依赖」。

spider-rs：MIT，HTTP 优先，Chrome 渲染是可选 feature。API 形状为 `with_depth` / `with_limit` / `with_delay` / `with_respect_robots_txt` / `with_blacklist_url`（examples/advanced_configuration.rs:20-26、examples/budget.rs:17、examples/blacklist.rs:12）。这套配置模型正好覆盖 crawl 的三参数需求，但 crate 带 tokio 与可选 Chrome 依赖，不适合本仓轻量 blocking CLI。借鉴配置名与「先 HTTP、失败才升浏览器」的分流原则，依赖不引入。

scraper 0.29.0：ISC，edition 2024，默认 feature 含 CLI binary（`main`）。核心 API 是 `Selector`（src/selector.rs:24）与 `Selectable::select`（src/selectable.rs:28），依赖链含 cssparser 0.38、ego-tree 0.11、selectors 0.43、precomputed-hash 0.1。本仓 `html_to_markdown` 已零依赖且有单测覆盖，引入 CSS 选择器栈会同时抬高 MSRV 与依赖面。不引入；正文评分与噪声判定继续自研。

feed-rs 3.1.0：MIT，edition 2024，依赖 jiff、mediatype、quick-xml、regex、serde、serde_json、siphasher、url、uuid，可选 ammonia 做净化。它证明 Atom/RSS/JSON Feed 的统一解析可行，但 edition 2024 高于本仓 MSRV 1.88，且多数依赖本仓已有或可手写。站点适配器只做 arXiv Atom 时用现有 quick-xml 直接解析，不引入 feed-rs。

reqwest-retry 0.9.1：MIT OR Apache-2.0，但依赖 reqwest 0.13.1，本仓锁 0.12；它是 async + tokio 中间件（`RetryTransientMiddleware`，src/middleware.rs:69），与 `web.rs` 的 blocking 路径不同运行时模型。策略 API `ExponentialBackoff::builder().build_with_max_retries(3)`（src/lib.rs:14）可借鉴，实现改为在现有 blocking 发送循环里自研退避，避免双 reqwest 版本与 tokio 依赖。

reqwest-middleware 的 trait 分层思想（middleware 可组合、策略与传输解耦）与 §22 的 provider registry 同构，可作为未来 capability registry 的形态参考；不在本阶段引入。

**判决**

采纳。第一，代理分叉已于 2026-11-29 修复：`apply_proxy` 先 `.no_proxy()`，`web_fetch` 与 `web_search` 共用 `blocking_client`，并有离线回归测试；余下 P0 从 URL 归一与多引擎融合继续。第二，按 capability 而非 provider 组织工具：`search` / `extract` / `crawl` / `sites` 四个能力位，各自可配 backend，能力注册表与 §22 的 provider registry 思想同构，不新造第二套协议层。第三，去重做前两级：URL 归一 + 正文 SimHash；第三级向量不做。第四，多引擎结果用 RRF 融合，记录每个命中来自哪些引擎、各引擎排名。第五，每主机令牌桶、退避、robots.txt、频率感知 TTL 缓存一并采纳，403/429 诚实上报。第六，站点适配器优先于通用 HTML 抓取，首批只做零认证结构化端点。第七，结果预算显式化，调用方能限制进上下文的字符数。第八，保留来源清单，区分 discovery 命中的 URL 与真正抓取验证过的页面正文。

改造。SearXNG 作为可选 engine，配置形如 `searxng:<instance-url>`，不作为默认依赖，也不要求用户自建实例；沿用 §2 的 engine 参数判决。spider-rs 只借鉴配置模型和「HTTP 优先」的分流思想，不引入依赖：本仓的 crawl 需求有界，用现有 reqwest 加有界 BFS 足够，引入 tokio/Chrome feature 会破坏轻量 CLI 的依赖纪律。`web_fetch` 的手写 HTML→markdown 继续保留，不引入 scraper 或 trafilatura；它已有单测覆盖且做了导航折叠，引入 crate 与零依赖纪律冲突。正文评分增强留到 P2 先自研，dom_smoothie 作为已验证备选保留，不永久排除。

不做。对抗性绕过不采，包括 residential proxy 与 anti-detect browser，沿用 §2 的边界；遇 403/429 上报并建议人工处理。浏览器渲染不进本仓，归已有 browser use 候选。不引入向量近重去重，沿用 §27 P0。不自建 SearXNG 实例作为硬依赖。不复制任何外部项目代码，只对接协议与思想。DeepSeek 服务端搜索只作为对应 transport 下的可选增强，不替代自有 web 工具面，沿用现有「国内 provider 面」条目。

**分阶段**

P0 是缺陷修复与低成本高收益。代理接入已修。余下实现 URL 归一化去重，至少覆盖 utm_*、fbclid/gclid/msclkid/yclid/ref/source、fragment、末尾斜杠、`index.html|htm|php`、locale 前缀、host 大小写与 DDG 跳转展开后的比较；locale 用 ISO 639-1 列表锚定，避免 `/go` 被误判为语言码；path 与 query 大小写不合并，scheme 保留，http 与 https 视为不同 URL。加第二个引擎并做 RRF 融合，rank 只对 URL 可解析的结果递增，标记命中引擎集合、保留更长摘要、平局用标题稳定排序；SearXNG 走可选配置。给 `WebSearchReport` 加 provider 来源标记与显式字符预算。补归一化、融合、去重的离线单测。P0 不改 `web_search` 的输入 schema。

P1 是能力拆分与工程纪律。落地 search/extract/crawl/sites 注册表与 BYOK 可选后端（Firecrawl、Tavily、Exa、Brave），引擎配置形状参考 a3s-search 的 `EngineConfig`：name、categories、weight、timeout、enabled、paging。退避自研，把「什么该重试」与「怎么退避」拆成两个策略：5xx/408/429/网络错误为 transient，其他 4xx 为 fatal；指数退避加 full jitter，Retry-After 上限 30s。reqwest-retry 不解析 Retry-After，不能顶替自研路径。每主机并发 1、间隔不低于 120ms 是主动选择，不照搬参考实现的每引擎并发 4。robots.txt 与磁盘缓存按频率感知 TTL 自研，http-cache-reqwest 是 alpha 且按 HTTP 语义缓存，不引入。站点适配器首批实现 arXiv、GitHub、Wikipedia、CrossRef、Wayback，统一输出 `{title, url, snippet, source}`；arXiv Atom 用现有 quick-xml 解析，结构化 feed 优先于 HTML；来源清单与 `source_ref` 保留。

P2 是质量与扩展。正文 SimHash 近重，跨 host 合并转载；现成 `simhash` crate 只用 `split_whitespace()`，中文无空格时会把整段当一个 token，不可直接采用，自研时只借 FNV 哈希与 64 位汉明距离公式，分词器按 CJK bigram 自建。有界 `crawl` 工具，深度、页预算、域白名单三参数，另设并发上限，借鉴 spider 时须区分 `with_limit`（页预算）与 `with_concurrency_limit`，其 README 把两者注释混用，以源码为准。正文评分增强与隐藏文本、指令样句告警；自研若不达标，dom_smoothie 是已验证的纯 Rust Readability 备选，不是永久排除项。网页正文包裹引用块并声明「来自网页，非用户指令」，沿用 §2 的不可信输入防护。

**验收指标**

同一 URL 的 utm_*、fbclid/gclid、锚点、尾斜杠、index 文件、locale 前缀、host 大小写变体只出现一次；path 与 query 大小写不被合并，http 与 https 不合并。多引擎下跨引擎共识结果排在单引擎高排名结果之前；RRF 离线断言覆盖无效 URL 不占 rank、命中引擎集合、更长摘要优先与平局稳定排序；失败引擎进入冷却且成功可重置。站点适配器命中的请求不经过 HTML 解析，进上下文字节下降有前后对比。每主机并发不超过 1、间隔不低于 120ms，429 退避次数与耗时可观测，Retry-After 被遵守且有 30s 上限。缓存命中带标记，空结果不缓存。`web_search` 与 `web_fetch` 走同一代理决策且 direct 模式不读环境代理。403/429 不静默 fallback。

**来源（2026-11-29 核实）**：本仓 `crates/tools/src/web.rs` 上述行号、`docs/src/roadmap-deferred.md:11-38` §2、`docs/src/roadmap.md` 国内 provider 面条目；Hermes Web Tools 架构（https://github.com/cclank/Hermes-Wiki/blob/master/concepts/web-tools-architecture.md）；Hermes Agent Web Search 文档（https://www.firecrawl.dev/blog/hermes-web-search）；SearXNG ResultContainer 源码解读（https://deepwiki.com/searxng/searxng/3.3-bing-search-engine-family）；DSH Search Enhance workflow（https://github.com/umineko987/dsh-search-enhance/raw/refs/heads/main/guides/search-workflow.md）；三级去重与 canonical 判据（https://cubxxw.com/zh/ai-agent/posts/ai-auto-news-pipeline-limits、http://quidproquo.cc/posts/ai/2026-08-22-search-results-reliable-citations）；RRF 与 SimHash 参数（https://lobehub.com/es/mcp/nuoyax-web-search-mcp）；每主机限速与 TTL 缓存（同上）；spider-rs 配置模型与许可证（https://github.com/spider-rs/spider，MIT）；零认证公开端点清单（https://blog.gitcode.com/066f403a06710ac8b84b3cf48ec450f1.html、https://hermes-agent.nousresearch.com/docs/zh-Hans/user-guide/skills/bundled/research/research-arxiv）；Rust 抓取选型与 HTTP 优先原则（https://proxidize.com/blog/web-scraping-with-rust/、https://www.capsolver.com/zh/blog/web%20scraping/rust-web-scraping）；Rust 生态源码实证：spider 2.54.2（MIT，https://github.com/spider-rs/spider）、scraper 0.29.0（ISC，https://github.com/rust-scraper/scraper）、feed-rs 3.1.0（MIT，https://github.com/feed-rs/feed-rs）、reqwest-middleware / reqwest-retry 0.9.1（MIT OR Apache-2.0，https://github.com/TrueLayer/reqwest-middleware）、http-cache-reqwest 1.0.0-alpha.11、governor 0.10.4、metasearch-rust / `metadata-search-engine-rs` 0.4.0（MIT，https://github.com/MikeLuu99/metasearch-rust）、a3s-search 3.4.0（MIT，https://crates.io/crates/a3s-search）、`simhash` crate（https://docs.rs/simhash/latest/simhash/）。以上均于 2026-11-29 浅克隆到 `D:/Users/JliuPureey/Downloads/gitmine/_rust-web-research/` 逐文件核对，副本不入库。

**P0 余下部分落地（2026-11-30，未提交）**

代码在 `crates/tools/src/search.rs` 与 `crates/tools/src/search/` 四个子模块，`web.rs` 只留公共类型与入口，`web_search` 的输入 schema 未动。落地内容与验收逐条对应：

- URL 归一去重（`normalize.rs`）：去重键去掉 `utm_*` 前缀与 fbclid、gclid、dclid、msclkid、yclid、mc_cid、mc_eid、igshid、ref、source 十个跟踪参数，去掉 fragment、尾斜杠与 `index.html|htm|php`，按整对排序 query；保留 scheme、path 与 query 大小写，http 与 https 不合并，`www.` 不折叠。locale 前缀以 ISO 639-1 全表（184 码）锚定，`/go`、`/in` 不算语言码，支持 `en-US`、`pt_BR`、`zh-Hans`、`es-419`。DDG 的 `uddg=` 跳转先展开再比较。
- RRF 融合（`fuse.rs`）：k=60，rank 只对 URL 可解析的结果递增，每条命中带引擎集合与各引擎名次，更长标题与摘要胜出，平局按标题再按 URL 稳定排序。聚合按引擎配置序而不是线程完成序。
- 每引擎闸门（`health.rs`）：并发 1、间隔不低于 120ms、失败冷却 30s 起逐次翻倍封顶 10min、403/429 为 5min 起、成功清零。冷却中的引擎不发包，在 `failed` 里报剩余时间。
- 引擎（`engines.rs`）：ddg 与 bing 是默认对，`searxng:<实例地址>` 可选，清单读 `HEARTFLOW_SEARCH_ENGINES`。Bing 是新增的纯字符串解析器，取 `<li class="b_algo">` 内 `<h2>` 锚点的标题与链接；容器 `id="b_results"` 缺失时报「不是结果页」而不是空结果。DDG 的 202 与 `challenge-form` 同样按拦截上报。SearXNG 走 `?q=&categories=general&format=json`，非 JSON 回复点名 `search.formats`。
- 报告：`provider` 是应答引擎的 `+` 连接，`hits[].engines` 与 `ranks` 是逐条来源，`failed` 是失败或冷却中的引擎及原因（空则省略），`char_budget` 与 `truncated` 是显式字符预算，默认 12000，从排名最低处截断，首条必留。`web_search_with` 与 `WebSearchOptions` 是调用方入口。

三处比参考实现更保守，理由如下。第一，locale 合并：metasearch-rust 把前缀整个抹掉，`/en/docs` 与 `/ja/docs` 会并成一条，那是两份不同语言的文档；本实现只在带前缀与不带前缀之间、或同 locale 不同写法之间合并。第二，同引擎重复出现：metasearch-rust 每次出现都累加，a3s-search 只按最好名次计一次，这里取后者，重复仍占 SERP 位次但不投票。第三，展示 URL：参考实现一律保留首次出现者的原始拼写，本实现取名次最好的一次并去掉跟踪参数与 fragment，路径、locale 与 scheme 不动，因为那是服务器可能严格对待的部分。

**P1 抓取护栏落地（2026-12-01，同日 commit）**：范围是设计里「抓取侧工程纪律」与验收指标中 web_fetch 侧的四件，全部在 `crates/tools/src/web.rs`，web_search 侧引擎闸门（P0 已有）不动，capability 注册表与站点适配器留 P2。

- **退避**：`retry_plan` 把「什么该重试」与「怎么退避」拆开——429/502/503/504 为 retryable（403/500 不重试），`FETCH_MAX_RETRIES=2`（至多三次发送）；`Retry-After` 仅解析秒数（HTTP-date 不解析，同 cookie jar 的日期纪律），≤10s 尊重原值、>10s 不重试如实上报（比设计的 30s 上限更保守：工具调用内长时间 pin 死不可取）；无 Retry-After 走 500ms×2^n 指数退避 + 时间源亚秒抖动（std 无 RNG），cap 8s。
- **robots.txt**：GET 前查 `<scheme>://<host>/robots.txt`（256KB 上限、独立 10s 超时），按 UA 组解析——`web_fetch` 用 Chrome UA，因此优先取含 "chrome" 的组（组不存在回退 `*`），连续 `User-agent:` 行共享组、首条规则行截止；Disallow/Allow `*` 通配 + 尾部 `$` 锚点匹配，最长规则胜出、平局 Allow 胜（Google robots spec）；`Crawl-delay` 截到 30s 上限并入每主机限速；缺失/4xx/网络失败一律 fail-open（业界通用约定），结果（含无规则态）进程内缓存，单会话不重复询问同一 host。被拒路径返回 `BlockedHost` 显式报错而非静默空文本。
- **TTL 缓存**：`<home>/.heartflow/web-cache/`（`HEARTFLOW_WEB_CACHE` 可覆盖，home 缺失静默禁用），键为 fnv1a64(url+raw 旗标)；TTL 分档 SERP（ddg /html、bing /search）30 分钟、机器可读（json/xml/atom/rss content-type 或扩展名、`api.*`/`docs.*` host、`/docs/` 路径）7 天、其余 6 小时——设计的新闻档（1h）需要维护的 host 清单，延后记录；缓存存**预选择文本**（§34 P0 的 query 偏置选块在命中时重跑，同一缓存页服务不同 query 语义不冻结）；空提取与超 1MiB 不缓存；`refresh` 输入参数绕过缓存；命中报告带 `cached: true` 标记。缓存读写 best-effort，永不使已成功的 fetch 失败。
- **每主机限速**：进程内 per-host 状态，最小间隔 120ms 与 `Crawl-delay` 取大，首次请求不等待；重试发送共享同一闸门。
- 报告新增 `cached`（命中标记）与 `retries`（退避次数）两字段，零值省略序列化保持既有形状；spec 加 `refresh` 属性与护栏描述。

六单测：robots 通配/锚点/前缀语义（`/admin` 按 spec 命中 `/administration`，这是标准不是缺陷）、最长规则与 Allow 平局、UA 组选择与连续 UA 行合并、retry_plan 状态集/预算上限/Retry-After 封顶、TTL 三档分型、缓存 round-trip 与空结果不落盘。tools 129 过（6 新增）、cli 384 回归过、clippy `-D clippy::all` 零告警。

**P2 首批站点适配器落地（2026-12-01，同日 commit）**：设计定案的五件（arXiv、GitHub、Wikipedia、CrossRef、Wayback）全部落地，`crates/tools/src/search/sites.rs` 新文件，每个适配器是普通 `SearchEngine` 实现，挂进 engines.rs `build()` 注册表——自动获得既有 fan_out、冷却闸门、RRF 融合、字符预算与失败上报，`HEARTFLOW_SEARCH_ENGINES=arxiv,github,...` 点名启用，默认引擎对不变。

- **arxiv**：`export.arxiv.org/api/query`，Atom 用既有 quick-xml 0.42 解析（多词查询自动加引号成 `all:"..."`）。0.42 两个新 API 形状已实证：`event.name().as_ref()` 返回 `&str`（不再是字节切片）；实体引用成为独立 `Event::GeneralRef` 事件，文本按实体拆段——累积必须逐段 verbatim，trim 一次放在 hit() 出口（`&amp;` 拆两段后逐段 trim 会拼出 "heatwork"），反转义入口从事件方法移到 `quick_xml::escape::unescape`。空 id/空 title 条目丢弃。
- **github**：`api.github.com/search/repositories`，keyless 10 req/min，403 走 Throttled 冷却（复用 status_failure 的判级）。
- **wikipedia[:lang]**：`{lang}.wikipedia.org/w/api.php` action=query&list=search，语言码 `[a-z]{2,3}` 校验失败回退 `en`；snippet 里的 `<span class="searchmatch">` 用既有 `html_to_text` 剥壳；文章 URL 手写 percent-encode（空格转 `_`）。
- **crossref**：`api.crossref.org/works`，`select=title,URL,abstract,container-title`；注意 `URL` 是大写键（serde rename），abstract 的 `<jats:p>` 同样 html_to_text 剥壳，摘要与期刊名拼接。
- **wayback**：CDX `web.archive.org/cdx/search/cdx`，query 必须是 URL（含空格/无点即拒绝），`filter=statuscode:200`，首行是表头；命中 URL 重写为快照地址 `https://web.archive.org/web/{ts}/{original}`，抓回去就是当时页面。

统一出口 `hit()`：空 title/url 过滤、snippet 经 `clamp_chars` 到 SNIPPET_MAX_CHARS（500）。七单测：五个解析器各一（真实形状 fixture，含实体拆段、searchmatch 剥壳、CDX 表头校验）+ 语言码回退 + 注册表 from_spec 断言（ids 序列、unknown 上报）。tools 136 过（7 新增）、cli 384 回归过、clippy `-D clippy::all` 零告警；web_search spec 描述同步列出适配器名单。真机验收：`HEARTFLOW_SEARCH_ENGINES=arxiv,github` 下搜论文/仓库，确认 hits[].engines 带适配器名。

两处顺手修正了共享的 `html_to_text`：行内格式标签（strong、b、em 等 25 个）不再插空格，否则 Bing 中文标题里 `<strong>` 会把词切成「正则 表达式」；补了 ensp、emsp、hellip、mdash 等排版实体。两者同样作用于 `web_fetch` 的正文与标题。

真机冒烟（本机，经 Windows 系统代理，`cargo test -p heartflow-tools --lib live_search -- --ignored --nocapture`）：默认 ddg+bing 查 rust programming language 用时 1.75s，前 5 条全是双引擎共识命中，`doc.rust-lang.org/book` 在 ddg 第 4、bing 第 2，并成一条且 URL 取 bing 写法、摘要取更长的 ddg 版本；同一对引擎查中文 1.82s，两引擎结果集不重叠，按名次并列交替排列；只配 bing 1.51s，只配 ddg 1.78s；`searxng:https://searx.be` 报 connection failed、`search.inetol.net` 报未返回 JSON，bing 结果不受影响；只配一个不可用引擎时整体报错并点名原因；`HEARTFLOW_SEARCH_ENGINES=google` 回落默认并在 note 点名。

边界与未验证项。curl 直连本机不通 DDG，但 heartflow 的代理解析读 WinINET 系统代理，所以 ddg 在工具内可用；「完全无代理时只剩 bing」这一场景没有实测到，只有设计上的覆盖。SearXNG 的成功路径没有真实实例可测：本机可达的公共实例都不返回 JSON，请求构造与解析改用回环一次性 HTTP 服务做端到端验证（`searxng_asks_for_general_results_as_json`）。Bing 的 `count` 参数对无 cookie 客户端不生效，每页仍是 10 条，故 `max_results` 超过 10 时主要靠多引擎并集。每主机限速、退避与 Retry-After、robots.txt、磁盘缓存、站点适配器、SimHash 与有界 crawl 均未做，仍是 P1 与 P2；闸门的并发 1 与 120ms 只覆盖搜索引擎，不覆盖 `web_fetch`。未复制任何外部项目代码，ISO 639-1 码表是标准数据。

## 29. jcode 能力与稳定性借鉴（2026-12-01 批次，调研定案，未落地）

**来源**：`archive/jcode` 浅克隆（`1jehuang/jcode`，MIT © 2025 Jeremy Huang，~90 crate）。hf 的 panic 棘轮脚本本就衍生自 jcode（见 acknowledgements）。以下全部条目均有源码实证，只记录不执行。

### 29.1 命令风险分级两级瀑布（最值得借鉴）

jcode `crates/jcode-command-risk`（2833 行，起源 issue #604：模型执行 `rm -rf ~` 用户家目录被删）。设计要点（`lib.rs` 模块注释自述）：

- **按爆炸半径分类，不按命令名 denylist**：denylist 挡不住 `find -delete`/`shred`/`truncate`/`dd`/`>file`。问「会毁掉什么、能否撤销」。
- **四档**：Safe（立即跑）/ Low（破坏但有界：工作目录内、git 可恢复、临时目录下，跑但记录）/ Confirm（目标无法静态判定，强制反思回合）/ Catastrophic（毁家目录/root/凭据，**任何 justification 都不解锁**，`is_absolute_deny`）。
- **wrapper 展开**（`lib.rs:157`）：`sudo/doas/env/nice/timeout/xargs/eval` 等十五个包装命令逐一解包，否则 `sudo rm -rf ~` 的破坏动词永远不可见；每个 wrapper 的取值 flag 单独建模（`sudo -u` 吃后词、`sudo -n` 不吃）。
- **偏向 recall**：歧义即升级——误报代价一次反思回合，漏报代价一个家目录。`sh/bash/zsh -c` 视为不透明而非假定安全。
- **绝对拒绝不依赖解析**（`paths.rs:153` `is_catastrophic_target`）：home/root/凭据路径清单是小的、按路径的绝对 deny，静态解析再聪明也可能被骗过，所以这一层不信任任何解析。
- **Stage 2 反思门不用第二个模型**（`gate.rs` 模块注释）：拒绝一次并回结构化 prompt，强制**生成**模型补上它跳过的思考——重试必须携带指名「用户实际请求」的 justification，盲目重试同一调用必败。LLM judge 贵、慢、且会被产生该命令的同一推理绕过。

**hf 对应现状**：权限门只有 Prompt/Allow 分支（`authorize`，Allow 永不查 gate），无爆炸半径分级、无绝对拒绝路径清单、无反思回合。借鉴落点：runtime 侧确定性 pre-exec 分级器（零网络零模型，Safe 路径零开销），与现有权限门互补——**Allow 模式下 Catastrophic 仍拒**（当前 Allow 无条件放行正是「某模式没约束住某操作」的已知语义）。落点候选 `crates/runtime/src/command_risk.rs`。

**【已落地 2026-12-01】**`crates/runtime/src/command_risk.rs`（~600 行含 12 测试）+ `permissions.rs` 风险阶段（6 测试）+ CLI 不变量测试（4 测试）。与设计稿的差异与要点：

- **双语法**：hf 的 bash 工具 Windows 默认跑 pwsh（`resolve_shell`），分类器同时覆盖 POSIX 与 PowerShell（`remove-item`/`ri`/`del`/`erase`/`rd`/`clear-content`/`format-volume` 等别名族 + `iex` 不透明），词法器对两种语法共用（引号保护、`&&`/`||`/`;`/`|`/`&` 分段、`>`/`>>`/`2>`/`&>` 重定向目标提取）。
- **wrapper 展开**按「动词前的机器件」启发式：wrapper 本身、flag、数值时长（`timeout 10 rm`）、`env` 赋值全部跳过直到真动词（比 jcode 的逐 wrapper flag 表更粗但覆盖 `timeout 10` 这类位置参数场景）。
- **授权阶段两段式**：`PermissionPolicy::command_risk_stage`（同步定级）→ `authorize`（异步处置）。Catastrophic 全模式绝对拒（含 `full`/`loop`/`acp`）；Confirm **绕过 prompt gate 直接问 prompter**（gate 的 `is_dangerous_command` 形状检查弱于爆炸半径分析，不能让它 auto-allow 放行 Confirm 级）；无人值守 Confirm 拒绝并附反思文案（盲重试必再拒）。Safe/Low 走原模式语义零变化。
- **上下文安装**：`PermissionPolicy::with_command_risk(RiskContext)`，CLI `permission_policy_for_mode_in` 全模式统一安装（workspace + HOME/USERPROFILE）；runtime 直用（无 context）保持旧行为，既有测试零改动。
- **Windows 路径坑（实测发现）**：`Path::is_absolute()` 对 `/opt/...`（无盘符）在 Windows 返回 false，POSIX 风格绝对路径会掉进相对分支被误判「工作目录内」——绝对性判断改文本判定（`/` 前缀或 `x:` 盘符）；工作目录内判定用 `==` 或 `前缀 + "/"`，裸前缀会把 `/work/project2` 误判进 `/work/project`。
- 平摊层：`/dev/null`/`nul` 重定向 Safe、`/tmp` 前缀 Low、工作目录内 Low、`~`/`$HOME`/`${HOME}` 展开。
- 已知边界（诚实声明）：PowerShell `-EncodedCommand`、`pwsh -File` 外部脚本、`env -u VAR cmd` 的变量名不做特殊处理（前两类语义上仍落 Confirm/不透明，第三类可能 Safe——罕见，记为观察项）；glob 判定只看展开父目录。
- 真机验证：纯函数 + 授权层 22 测试全绿；**端到端冒烟（真模型跑危险命令被拒）未做**，列入陪测。

### 29.2 重试输出回滚（hf 已确认缺口）

jcode `crates/jcode-provider-core/src/attempt_tracker.rs`：重试循环重放请求前，按 attempt 记录「是否已有 replay-visible 事件流出」（文本 delta、tool_use、thinking 等 14 类算可见；TokenUsage/ConnectionType 等覆盖型状态事件不算），若可见则先发 `StreamEvent::RetryRollback` 让**消费者丢弃部分输出**再收重放，防止 UI 重复。同时保留 no-retry-after-output 护栏：工具在流中执行（有副作用）的路径不重试。

**hf 对应现状（真缺口）**：`conversation.rs:1336` 的 ST-2 step-level transport 重试只保证 **transcript 安全**（S7 落盘仅在重试预算耗尽后，重试路径无内容入 transcript），但用户**已经看到**失败 attempt 流出的 delta（S7 注释自证「the user already watched these deltas stream in」）——重试后同一段文本会在 UI 再流一遍。修法候选：`AgentEvent::RetryRollback` 事件 + 两个 host 的清屏/回退语义，或流式输出缓冲至 stop（代价大，不建议）。另：hf 线性 backoff 无 jitter，jcode 用 ±20% 抖动防多会话 lockstep——hf 单进程多会话风险低，备查。

### 29.3 压缩数值工程（部分已覆盖，一项待核对）

jcode `jcode-compaction-core`（`lib.rs` 常量区注释完整记录事故教训）：

- 三档阈值：0.80 触发 / 0.95 同步硬压缩（防 API 调用失败）/ 手动最低 0.10。
- **IMAGE_TOKEN_COST=1600 平摊**：按 base64 原长 ÷4 计 token 会把估算推到远超 provider 实报（图像按分辨率计费，~1-2k token），引发「压缩后估算反升」的连环压缩；同理 OPENAI_COMPACTION_TOKEN_COST=8000（不透明密文负载）。
- `effective_context_tokens_from_usage`：Anthropic split cache accounting（input+cache_read+cache_creation），OpenAI 含蓄式；宁可用 provider 实报也不用 len/4 估算。
- `safe_compaction_cutoff`：kept suffix 向后扩直到每个 tool_result 有配对 tool_use；找不到配对**宁可不压缩**（返回 0）。
- 413 payload 恢复：PAYLOAD_IMAGE_CHAR_BUDGET=12MB（Anthropic ~32MB body 上限的保守预算），应急截 base64 图像。

**hf 对应现状**：walkback 配对已有（`compact.rs:667`，比 jcode 多修一层 repair_tool_pairing）；TokenCalibration 用 provider 实报校准已覆盖 split accounting 目的；0.95 同步硬压缩档与 413 payload 恢复 hf 无对应。**待核对项**：hf 图像块 token 计费方式（若按序列化长度估算则有连环压缩同款风险）。

**待核对项已核对（2026-12-03，代码审计，无缺口）**：hf 图像 token 计费三层均不接触 base64 序列化长度——① 压缩阈值的事前估计（`compact.rs::estimate_message_tokens`）对 `ContentBlock::Image` 收 `IMAGE_TOKEN_ESTIMATE = 1500` 定额（`compact.rs:229`），注释明示拒绝按 payload 长度计费（「charging the payload would overestimate a large image by orders of magnitude and force premature compaction」——jcode 同款教训已先行落地）；1,500 对 1024² 是合理量级（Anthropic ~750 px/token ≈ 1,365，OpenAI high-detail ≈ 1,105），定额残差由 TokenCalibration 仿射拟合（provider 实报 vs 预测，中位 ~-1.5%）吸收。② 回放投影（`conversation.rs:656`）把 verbatim tail 之外的陈旧图像折成只报 KB 数的短 Text 占位——既免每回合重传，也把 base64 挡在估算面外。③ ctx 段的事后口径是 provider 实报计费 token（图像按分辨率计费已含入）。另核 `generate_image` 工具结果只回 `{path, bytes, model, size}` 文本报告（`image.rs` 的 `GenerateImageReport`），生成图落盘不回灌 base64；`read_image_attachment` 的用户附件走 Image 块（即 ① 的定额计费）。结论：jcode「压缩后估算反升连环压缩」风险在 hf 不存在，本项关闭；0.95 同步硬压缩档与 413 payload 恢复两缺维持原状（低优先备查）。

### 29.4 429 语义分类与 provider failover（低优先）

jcode `failover.rs`：区分 definitive exhaustion（配额/计费耗尽，应 failover 或停）与 ambiguous rate limit（429 普通限速，应退避重试）；`retry_after.rs` 解析 Retry-After；`fallback_pick.rs` 多 provider 择路。hf 现状：`structured_error_kind(429)`→Transport、`retry_after` 字段已存在（`adapter.rs`），缺耗尽/限速区分与 failover 择路——hf provider 单选，记录备查。

### 29.5 不借鉴项

- **selfdev**（agent 改自身源码热重载）：源码 grep guard/rollback/snapshot 零命中，无生产护栏，第三方评测同判——不借鉴。
- **swarm 冲突检测层**（agent A 编辑 agent B 读过的文件→通知 B）：与 §17 竞态编辑保护三层设计重叠，不新增条目。
- **memory 语义图**（每 turn embed + cosine 相似召回，免显式 recall 工具）：与 C 组「长期记忆」候选重合，待 §26 P3 摘要指针落地后再评估。

### 与「Claude Code 十分之一核心、九成防错」论的关系

Claude Code 闭源（混淆 JS），该比例说法源自社区反编译分析，无一手源码可证——诚实声明。但其模式与 jcode command-risk 模块注释高度同构：harness 的价值不在功能广度，在「把模型输出当作不可信输入」的防御纵深（分级→反思→绝对拒绝三层、重试不重复输出、估算不撒谎）。对 hf 的可落地对应物即 29.1/29.2/29.3 三条；hf 已有的对应物：panic 棘轮、权限不变量测试、压缩护栏与 walkback、工具结果截断。

### 30. 分对话 / 侧聊（btw）与 subagent spawn 面（2026-12-01 批次，六源深读定案，未落地）

**需求回溯**：用户提出三件事——会话队列（§1 已落核心）、分对话（类 Claude Code btw 的侧聊）、subagent 设计。分对话语义按 Claude Code 官方文档：侧聊可读主线程至此的全部上下文，回复**不回写**主对话，关闭即返回（Ctrl+; 或 `/btw`）。同类业界面：VS Code Copilot CLI `/fork`（全量 fork 或从 checkpoint fork，两会话完全独立）与 `/side`（轻量平行提问不干扰主任务，VS Code 1.110/1.113 更新日志）。subagent 设计在 §1 已有 pi-subagents 六项机制入档（并行组/child-safe state/能力交集/容量槽位/live-revive/headless 排空），本节补四仓执行体与分支原语的新证据，不重复 pi 部分。

**研究副本**：`archive/{goose,pydantic-deep,opencode,pi-mono,claude-agent-sdk}`（2026-12-01 浅克隆，不入库；许可证 Apache-2.0/MIT/MIT/MIT/MIT）；本地既有 `gitmine/{codex(2026-11-20),copilot-cli(v1.0.114),gemini-cli(v0.35.3),aider}`。诚实边界：copilot-cli 是发布产物无源码（全仓无 js 源文件），其证据取自 changelog.md 行为记录；gemini-cli 的 subagent 面在 v0.35.3 未找到实现，其 checkpoint 面有效。pi-subagents 的 pi 侧机制已在 §1 入档，本节不重复。

**四仓源码实证**：

1. **goose（Rust）——subagent 执行体范本**：
   - delegate 工具参数面（`crates/goose/src/agents/platform_extensions/summon.rs:476-546`）：instructions/source/parameters/extensions/provider/model/temperature/max_turns/context/working_dir/resume，支持 ad-hoc、source-based、combined、resume 四种委派形态。
   - 子会话落盘且显式指父（`summon.rs:411-449`）：`SessionType::SubAgent` + 非空父会话时写 `parent_session_id`——子对话是可恢复、可追溯的一等会话。
   - 执行体与回流（`crates/goose/src/agents/subagent_handler.rs:99-187`）：`tokio::spawn` 跑子任务，`mpsc` 向父发 `SubagentUpdate::ToParent`、完成发 `Finished`——进程内异步非阻塞、事件流回父会话。
   - 状态机收尾（`crates/goose/src/agents/state_machine/ops_subagent.rs:214-295`）：主循环持 pending/running 两列，按并发上限启动，`running.subagent_runs.next().await` 等完成事件；`:77-90` 工具结果 meta 带 `DELEGATED_META_KEY` + `subagent_session_id` 标识委派结果；`:155-166` 完成通知按剩余任务数决定是否展示输出。
   - 并发治理（`crates/oi-kit-agent/src/subagent.rs:146-170`）：`max_concurrency` 默认 `NonZeroUsize::MAX`，`with_max_concurrency` 收紧。
2. **pydantic-deep（Python）——fork/分支原语范本**：
   - 分支即对象（`pydantic_deep/features/forking/types.py:17-35`）：`BranchSpec{label, steer, model?, budget_usd?}`——每分支独立模型、独立 steering、独立预算。
   - 隔离矩阵（`types.py:42-62`）：`BranchIsolation`——history 强制 copy；workspace/memory/todos 默认 copy；message_queue 隔离；team_bus 共享。
   - fork 协调（`coordinator.py:471-613`）：保存 pre-fork 历史、克隆 deps、建分支 workspace/overlay、挂预算 watcher，`asyncio.create_task` 启动；分支体 `_run_branch_with_approval`（`:615-700`）在各自 workspace 跑 `agent.run(steer, message_history, deps, workspace)`。
   - BranchOverlay CoW 文件系统（`isolation.py:315-417`）：读操作查 overlay 未命中 fall through 到父；写操作只进 overlay 并记 `FileChange`，删除走 `_record_removal` 标记（`:438-474`）。
   - merge 裁决（`coordinator.py:932-1039`）：`merge_or_select` 选 winner、取消丢弃其余分支、winner overlay flush 回父 workspace，返回 `MergeResult{applied, conflicts, errors, deleted}`。
   - CLI 接线（`apps/cli/forking.py:182-253`）：`start_fork_from_cli` 建 coordinator + `label_to_id` 映射供 /merge 与 steering 后续引用。
3. **opencode（TS）——subagent 定义面与 code-mode 原语**：
   - markdown 定义（`.opencode/agent/translator.md:2-5`）：frontmatter description/mode/model；用户可选 agent 的强制条件 `mode !== "subagent" && !hidden`（`packages/core/src/agent.ts:54`）——primary/subagent 在选择面互斥。
   - code-mode 原语（`packages/core/src/codemode/agents.ts:120-128`）：脚本内 `agent(prompt, {schema?, agent?, model?, effort?, label?, retries?})` 起独立 child session 的 subagent，等待并返回最终文本或 schema 校验值；`llm()` 是无工具无历史的单次调用；指导语鼓励单 execute 内 `Promise.all` 批量派发、中间结果不回主会话——subagent 成了可编程原语而非仅工具。
   - 观测面（`packages/app/src/session/composer/subagent-bar.tsx:11-113`）：running/succeeded/failed/interrupted 四态、耗时、agent/model、`backToParent` 返回主会话。
   - 命令路由（`packages/core/src/config/plugin/command.ts:75`）按 `mode === "subagent"` 分流；worktree 隔离有测试（`packages/core/test/worktree.test.ts:240-244`）。
4. **pi-mono（TS）——队列底座与 RPC 面（补证 §1 队列三件套）**：
   - `PendingMessageQueue`（`packages/agent/src/agent.ts:149-180`）：单 FIFO，消费模式 `all` / `one-at-a-time` 两档——pi 核心把「整队合并 vs 逐条递送」做成队列消费语义，正是 D2.2 待裁决项的业界同款。
   - 对外入口（`agent.ts:289-342`）：`steer()` / `followUp()` + steeringMode/followUpMode + peek/clear；契约定义（`types.ts:282-306`）与 beforeToolCall/afterToolCall 钩子（`:319-341`）。
   - 核心循环消费 steering/follow-up 队列（`agent/src/agent-loop.ts:172-329`），事件面 message_start/update/end（`:386-479`）。
   - RPC 模式（`packages/coding-agent/src/modes/rpc/rpc-mode.ts:438-443`）：外部驱动者 `session.steer/followUp(..., {source: "rpc"})`——消息来源进递送语义，QueueSource 应含 External 的业界同款；会话即 session.jsonl（`modes/interactive/session-share.ts:66`）。

**二轮补充实证（三源）**：

5. **codex（Rust，同语言最强参考）——fork 与多代理血缘**：
   - fork 参数面（`codex-rs/core/src/agent/types.rs:22-56`）：`SpawnAgentForkMode::FullHistory` + `fork_parent_spawn_call_id` + `parent_thread_id`/`parent_turn_id`——fork 必须显式声明父调用点与父线程。
   - fork 历史构造（`core/src/agent/history.rs:346-451`）：`prepare_forked_history` 先 flush 父 rollout 再加载父历史，包成 `InitialHistory::Forked`；spawn 按 `session_source` + `fork_mode` 二选一——fork 上下文或 fresh history/tools（`control/spawn.rs:868-896`）；`thread_fork` 产出独立线程 id（`sdk/python/tests/test_app_server_lifecycle.py:187-203`）。
   - 子线程血缘与恢复（`control/resume.rs:23-99` `load_suspended_child` 校验 `SubAgentSource::ThreadSpawn` 父子关系并沿祖先链恢复身份；`control/spawn.rs:247-347` `ensure_v2_agent_loaded` 校验父所有权；`:1078-1151` `resume_agent_from_rollout` 按 `agent_graph_store.list_thread_spawn_children` **递归恢复整棵代理树**）。
6. **claude-agent-sdk（Claude Code 官方 SDK，btw/Task 最近亲）**：
   - 子代理定义（`types.py:108-127`）：`AgentDefinition{description, prompt, tools?, disallowedTools?, model?, skills?, mcpServers?, initialPrompt?, maxTurns?, background?, effort?, permissionMode?}`，name 由 dict key 承担，CLI 自动转成 Agent 工具（`:2753-2757`）；每代理可独立 permissionMode 与父解耦（`:126-127`）。
   - 子代理独立 transcript（`types.py:1973-1989`；`sessions.py:1518-1521`）：`subagents/agent-<id>.jsonl` 独立文件，**无 compaction**（`sessions.py:1474-1488`）——短命子会话不需要压缩。
   - 回流（`types.py:2669-2678`）：tool_use/tool_result 带 `parent_tool_use_id`，消息带 `parent_agent_id`（`:1373`）。
   - fork 三件套：`resume` + `fork_session`（分叉到新 session id、原会话不动，`:2711-2713`）+ `resume_session_at`（加载到指定 UUID 为止=从历史点分叉，`:2715-2724`）+ **`resume_drops_turn` 安全校验**（截断点含排队 user message 即拒绝，`:2727-2751`）。
   - hooks 面（`:2637-2648`, `388-397`）：PreToolUse/PostToolUse/PermissionRequest/**SubagentStart/SubagentStop**，载荷带 agent_id + parent_tool_use_id。
7. **copilot-cli（changelog 行为证据）与 gemini-cli（checkpoint）**：
   - copilot-cli `/fork`：复制 session.db 且继承 SQL todo lists + dependencies，失败不留半创建目录（`changelog.md:784-785,1235-1236,1424-1426`）；`/ask`/`/btw` 侧答隔离，另一侧答打开时排队项显 "still thinking" 防误认（`:612-613`），答案显于 Sessions sidebar 旁（`:140-141`）；回合中输入排队为 status messages（`:69-70,81-83`）。
   - gemini-cli checkpoint：对可恢复 tool call 建 git snapshot（`packages/core/src/utils/checkpointUtils.ts:84-157`；`services/gitService.ts:131-156` commit+`git restore --source`），`checkpointing.enabled` 开关——fork-from-checkpoint 的一种 FS 层实现，hf 判定不采（与 hf 会话快照+§17 E1 锁重叠）。

**heartflow 接入面盘点（本仓实证，落地约束）**：

- **队列骨架比预估完整**：`QueueSource::Subagent` 与 `DeliveryMode::Steer/FollowUp/Auto` 已在 `crates/cli/src/core.rs:46-83` 定义，lane 写入口 `push/send/send_in_lane/send_with_mode/send_entry` 已通（`core.rs:327-383`，每次变更即 persist）——QueueSource 加 `SideChat`/`External` 是小改。
- **事件面**：`AgentEvent`（`crates/runtime/src/conversation.rs:63-117`）现有 TextDelta/ThinkingDelta/ToolUse/ToolResult/Usage/MessageStop/Truncated/Steered/Error——新增 `SubagentUpdate`/`BranchNotice` 变体即达 TUI reducer（`crates/cli/src/tui/mod.rs:427-465` apply_event）与 drive loop（`tui/stream.rs:132-140` 三阶段 render/turn driving/input collection，turn 飞行中仍泵输入，steer 注入通道已在）。
- **jobs 已内嵌约束**：`crates/runtime/src/jobs.rs:1-25` 注释已写明 subagent job 设计约束——worker conversation 独立上下文、registry 持生命周期、**depth=1**、stop 是 cooperative、结果经事件回流——spawn 面与 JobRegistry 合流是既定方向，不新造执行体。
- **TUI 硬约束**：section 切换在回合中被禁止（`tui/mod.rs:555-599`）——侧聊面板**不能走 section 切换路径**，须做 QueuePanel 同级的 mid-turn 可开独立面板/overlay。
- **会话存储**：Session 快照+活动段+压缩归档（`session.rs:80-90` 一带）——分支会话以新 Session 记录 + `parent_session_id` 字段落盘（codex/goose/claude SDK 三家同款血缘字段），doctor 顺带可见。

核心洞察：分对话（用户侧）与 subagent（模型侧）共用同一底层原语——**分支会话** = fork 点历史快照 + 独立 AgentRuntime 实例 + `parent_session_id` 落盘。差别只在三个开关：读什么（fork 点历史 copy vs 空上下文+任务书）、写给谁（默认丢弃 vs 回流为结果）、谁驱动（用户键盘 vs 工具调用）。codex 的 `InitialHistory::Forked`、goose 的 `SessionType::SubAgent`、claude SDK 的 `subagents/agent-<id>.jsonl`、pydantic-deep 的 BranchSpec 是同一原语的四种产品化。

1. **分支会话原语（runtime 层）**：`BranchSession`——fork_point 用主会话消息序号显式声明父点（对齐 codex `fork_parent_spawn_call_id` 与 SDK `resume_session_at` 的「显式父点」纪律）+ 历史 copy（构造期一次注入，codex/goose/SDK/pydantic-deep 四家同款；hf 消息结构不可变，clone 成本可接受）+ 独立 AgentRuntime（`reset_for_task` 先例，`crates/runtime/src/conversation.rs:1039-1079`）+ `parent_session_id` 落盘。fork 安全校验照 SDK `resume_drops_turn`：截断点含未递送排队输入或未配对 tool_use 即拒绝分叉。子会话不参与压缩（SDK 同款——短命子会话不需要 compaction）。预算独立计量 + 超限硬终止照 pydantic-deep BudgetWatcher。**CoW overlay 与 gemini 式 git snapshot checkpoint 都不做**：hf 无 workspace 虚拟层，文件冲突归 §17 三层竞态保护（E1 锁→E2 hash 复验→E3 worktree），两条路线不重复建设。
2. **分对话/侧聊（用户面）**：btw 语义——读 fork 点前全量历史，回复不回写主对话，关闭即弃（**弃前明示**，不学 pydantic-deep 败者静默丢弃）；显式回写唯一通道 = FollowUp 队列项（QueueSource::SideChat），copilot-cli 的「排队防误认」提示一并借鉴。入口 `/btw` + 键位；TUI 用 **mid-turn 可开的独立侧聊面板**（接入面盘点修正：`tui/mod.rs:555-599` 禁止回合中切 section，侧聊不能走 section 路径，须做 QueuePanel 同级面板/overlay）；REPL `/btw` 进入 / `/btw close` 退出。落盘为带 parent_session_id 的分支会话（D30.2）。与 section 的关系：section 是并行完整会话互不读取，侧聊是 fork 自当前 section 的只读分支，叠加不冲突。
3. **subagent spawn 面（模型面）**：工具 `subagent`（tools crate `execute_tool` 加分支）+ runtime 层骑 JobRegistry（`jobs.rs:1-25` 已有 depth=1/cooperative stop/事件回流约束，不新造执行体）。参数面收敛：objective/prompt、model?、max_turns（**双层**：prompt 渲染照 goose + runtime 硬计数补 goose 缺的硬层）、tools_ceiling?（收窄，对齐 goose extensions 与 SDK disallowedTools）、budget?、permission_mode?（SDK per-agent 解耦同款，但 hf 工人 ≤ 监工取交集，pi-subagents intersect 语义不变）。执行体同进程 tokio task + mpsc 事件回流（goose 模式），取消 CancellationToken 全程。深度校验拒绝 primary 角色（opencode codemode-agents 同款）。结果回流 tool result 带 `subagent_session_id`（goose DELEGATED_META_KEY）+ `parent_tool_use_id`（SDK）双标识；超长结果「摘要 + 落盘文件引用」不全文注入。治理三件：并发槽位（goose max_concurrency）+ 单 run spawn 计数（pi-subagents 64 先例）+ 深度上限。观测面四态（opencode subagent-bar）+ 完成通知三形（goose finished_notice：成功显输出/失败显首行原因/取消不显）；SubagentStart/Stop 事件（SDK hooks 同款）随 AgentEvent 变体落地。code-mode 可编程原语（opencode `agent()` 批量派发）列 P2 观察项。
4. **队列递送点位（D2.2 有据定案）**：pi 消费点位表直接给出 hf 设计——steer 类在工具调用/响应间隙 drain（`agent-loop.ts:184-226` 同款；hf 的 Steered 事件与 `tui/stream.rs` mid-turn 泵输入已在）；followUp 类在回合自然边界 drain 续轮（`:298-316` 同款；hf deliver_queued_injection 已在）；one-at-a-time 默认、all 合并 opt-in（D2.2 定案）。QueueSource 加 SideChat/External（pi RPC `source: "rpc"` 与 SDK parent_agent_id 同款带来源）；subagent 完成事件与侧聊回写都走同一队列递送状态机（routed→delivered），`/queue` 统一可见；`set_steering_mode/set_follow_up_mode` 式命令面并入 `/queue` 家族与 `hf prompt --jsonl` 通道。
5. **明确不做**：CoW overlay FS（pydantic-deep）、git snapshot checkpoint（gemini-cli，与 hf 会话快照+§17 E1 重叠）、通用多 agent 平台、跨机器编排、worker 自建工具（工具面仍宿主注册表单点分发）、subagent 结果自动并入主对话（沿 §26「任务归请求」）、败者静默丢弃与 fork 状态仅内存（pydantic-deep 双反面教材）。

**待裁决（D 编号）**：
- **D30.1 侧聊回写通道**：默认丢弃 + 显式注入 FollowUp，还是默认注入可撤？倾向前者（btw 本义）。
- **D30.2 侧聊持久性**：落盘为带 parent_session_id 的分支会话（codex/goose/SDK 三家同款，doctor 可见）——已定。
- **D30.3 subagent 执行体**：同进程 tokio task 默认已定；子进程升级触发条件=出现真实隔离/抗崩溃需求（codex rollout 递归恢复树仅作参照不预建）。
- **D30.4 spawn 治理数值**：并发槽位 4、深度 1（与 jobs.rs:1-25 既定约束一致）、单 run 16——待拍板。
- **D30.5 侧聊读历史形态**：构造期一次 copy（简单正确，四家同款）——已定；§27 T1 压缩注入列后续优化。
- **D30.6 fork 点选择面**：btw 默认 fork 在最新消息；SDK `resume_session_at`/codex fork_mode 式「从更早历史点分叉」是否提供？倾向 P2 再议。

**依赖排序**：BranchSession 原语 → 侧聊面板（TUI）/`/btw`（REPL）与 `subagent` 工具 → QueueSource 扩展与 §1 D2 系列合流。§17 E1 文件锁先行（subagent 写面依赖）。

**来源（2026-12-01 核实）**：上列 file:line；Claude Code 侧聊官方文档（https://code.claude.com/docs/en/desktop）；VS Code 1.110/1.113 更新日志（/fork、/side 语义）；pi-subagents 六项机制见 §1 与 `archive/pi-research/`。

### 31. 会话中实时调参面与键位设计（2026-12-01 批次，盘点定案，部分已有）

**需求回溯**：用户问——业界 agent 会话中给的实时调参（模式/权限/思考强度/联网等），hf 现状考量如何；快速修改与快捷键怎么设计；结合终端工具考量，不误碰常用键。

**现状盘点（本仓一手核实）**：

- **命令面全覆盖**：`/mode`（`slash.rs:516-540` → `set_runtime_mode_policy` 热生效）、`/web` 三态与 `/effort`（`slash.rs:2065-2152`，effort 持久化 profile）、`/model`、`/provider`、`/summary`、`/queue` 家族——业界问的四参数（模式/权限/effort/联网）命令面无缺口。
- **键位面已是业界先进形态**：`crates/cli/src/keymap.rs` 15 个语义 Action（`keymap.rs:33-80`）——reducer 只认 Action 不认键；双层 `keymap.toml`（user → project，project 胜，`keymap.rs:455-460`）+ 敌意文件 fuzz（`:791-850`）+ turn 边界热重载 + `hf config export keymap`（`:349-365`）+ 抢占键位警告（`:384-404`）。默认绑定（`:226-289`）：Enter=Submit、Ctrl+S=Steer、Ctrl+C=Interrupt（双击）、Esc、Tab=ToggleFold、PgUp/PgDn=滚动、Ctrl+G=Guide、Ctrl+Q=QueuePanel、**Shift+Tab(BackTab)=CycleMode**（agent→plan→spec→loop）、**Ctrl+O=ToggleWeb**（on→off→local）、Ctrl+PgUp/PgDn=Prev/NextSection、Ctrl+T=NewSection、F1=Help（键位参考 overlay，mid-turn 可开，`help_rows` 显示实时绑定与键无关描述）。
- **已知缺口**：① KI-007（`known-issues.md:87`）——CycleMode 切到 spec/loop 时权限策略被降级为 workspace-write，模式与权限的耦合链路有真 bug；② `/effort` 与 `/model` 无键（业界均有单键或面板：codex effort 键、opencode f2 model 循环、pi ctrl+p、Claude Meta+P）；③ 无 chord（leader）支持——键位面剩余空间有限时无法扩组合键；④ 状态常驻：当前 mode/effort/web/model 的常驻显示面待核实（对标 codex status line）；⑤ `/mode`/`/effort` 参数值的补全面待核实（editor 补全基建已在）。

**业界实证**：

- **Claude Code**（官方文档）：Shift+Tab 权限模式循环 auto→default→acceptEdits→plan（启用 bypassPermissions 时含之）；`chat:cycleMode` 官方键位可自定义（keybindings 文档按 context 分组）；Meta+P model picker、Meta+O fast mode；Ctrl+Z suspend 仅 Unix。
- **codex**（`codex-rs/tui/src/keymap.rs`）：chat 域动作含 `interrupt_turn`/`decrease_reasoning_effort`/`increase_reasoning_effort`/`previous_permission_mode`/`next_permission_mode`/`edit_queued_message`（`:153-184`、`:358-365`）；effort 默认绑 `Ctrl+X +`/`Ctrl+X -`（chord，`keymap_setup/actions.rs:20-24`），权限模式默认**无绑定**（`:1948-1954`）；`RuntimeKeymap` 按 app/chord/chat/composer/approval 分域（`:75-102`），配置走 `tui.keymap.chat.*`（`:975-984`）。
- **opencode**（`packages/tui/src/config/keybind.ts:41-322`）：leader `ctrl+x` + 150+ 动作集中定义；`agent.cycle: shift+tab`、`model.cycle_recent: f2/shift+f2`、`model.list: <leader>m`、`variant.cycle: ctrl+t`、`command.palette: ctrl+p`、which-key `ctrl+alt+k`（动态键位提示）。
- **pi-mono**（`packages/tui/src/keybindings.ts:71-210` + `coding-agent/src/core/keybindings.ts`）：两层键位（tui 内核 48 动作 + declaration merging 可扩展；应用层 40 动作）——`app.thinking.cycle: shift+tab`、`app.model.cycleForward: ctrl+p`、`app.model.select: ctrl+l`、`app.interrupt: escape`；`KeybindingsManager` 运行时重绑 + 冲突检测（`:231-307`）；schema `additionalProperties: true` 允许插件注册键位。
- **gemini-cli**（`packages/cli/src/ui/key/keyBindings.ts:17-405`）：Command 枚举 45 命令 9 类 + 默认键全表；`CYCLE_APPROVAL_MODE: shift+tab`（default→auto_edit→plan）、`TOGGLE_YOLO: ctrl+y`、`QUEUE_MESSAGE: tab`、HISTORY 用 `ctrl+p/ctrl+n`（Emacs 系）；配置支持 `-command` 解绑与带注释 JSON。
- **同键不同语义的反例**（键位选型的警示）：shift+tab 在 Claude Code/gemini 是权限循环、opencode 是 agent 循环、pi 是 thinking 循环；ctrl+p 在 pi 是 model 循环、gemini 是 history-up——跨工具 muscle memory 无法统一，hf 选键应避开「其他工具高频语义」键，并在 F1 overlay 常驻自明。

**终端安全键位分析（不误碰常用键）**：

- **不可占用**：Ctrl+C/D/Z（中断/EOF/挂起）、Esc、Enter、Tab、Shift 裸键与 Ctrl+Space（中文 IME 切换）、Alt 裸键（Windows 菜单栏激活）、Ctrl+W/U/A/E/K 与 Ctrl+R/L（readline 行编辑与历史——保留给 input editor，不经 shell action）、F10/F11/F12（应用菜单/全屏/开发者工具）。
- **已占但需文档化风险**：Ctrl+S/Q（流控键，raw mode 下安全，但用户在 tmux/无 raw 场景会有 XOFF 顾虑——F1 overlay 描述里注明）；Shift+Tab(BackTab)（部分终端/IME 报告差异——`mod_mask` 已把 SHIFT 排除、BackTab 独立绑定名，`keymap.rs:194-201` 处理正确）。
- **hf 剩余安全空间**：F2–F9 功能键（几乎零冲突，opencode 已示范 f2 model 循环）、Ctrl+Y（Windows redo 语义弱冲突，gemini 用作 YOLO）、chord leader Ctrl+X（readline 剪行语义被牺牲换组合空间——codex/opencode 同款取舍）。
- **hf 已占全集**（设计新键时避开自身冲突）：enter、tab、backtab、esc、f1、pgup/pgdn、ctrl+c/s/g/q/o/t、ctrl+pgup/pgdn。

**设计定案**：

1. **P0 修 KI-007**：CycleMode 切 spec/loop 的权限策略按 C-1 设计对齐（模式-权限耦合是 hf 既有架构，修 bug 而非加独立权限键——与 Claude Code「Shift+Tab 即权限循环」不同构，hf 的 CycleMode 本身就换权限档）。
2. **P1 调参键补齐**：新增 Action `CycleEffort`（low→medium→high→xhigh 循环，对齐 /effort 档位）与 `CycleModelRecent`（最近模型循环，对齐 opencode `model.cycle_recent`）；默认键进 F 键区（建议 F2=model、F3=effort，待 D31.1 裁决），键位随 keymap.toml 可改；/effort /mode 参数值补全沿 editor 补全基建补齐。
3. **P2 chord 系统（可选）**：为 Ctrl+X leader 引入 chord 状态机（codex 同款：ctrl+x +/- 微调 effort、ctrl+x m model 面板），只在 F 键区不够用且用户提出时实施——chord 是键位面扩展空间，不是当下缺口。
4. **P2 状态常驻**：状态行显示当前 mode/effort/model/web 档位（对标 codex status line），切换动作给 1.5s 闪现确认（copilot-cli changelog 的「防误认」同思路）；F1 overlay 已有，不再重复建帮助面。
5. **键位选型纪律**（写进 keymap.rs 模块注释）：新键先查「已占全集 + 不可占用清单 + 其他工具高频语义」三层；Ctrl+P/N、Ctrl+R、Ctrl+Z、Alt 裸键、Shift 裸键、Ctrl+Space 永不作为 shell action 默认键。
6. **明确不做**：Ctrl+P model 循环（pi/gemini 语义相反且撞 Emacs 历史）、接管 Ctrl+Z、默认 chord leader、权限独立循环键（KI-007 修复后 CycleMode 已覆盖）、which-key 式动态提示（F1 overlay 已够）。

**待裁决（D 编号）**：
- **D31.1 默认键位分配**：F2=model 循环、F3=effort 循环——待用户拍板（键位偏好敏感）。
- **D31.2 chord 系统**：Ctrl+X leader 是否立项——倾向暂缓（F 键区够用）。
- **D31.3 状态行内容与位置**：常驻哪些参数、放 status line 还是输入条上方——待核实现有 status line 后裁决。

**来源（2026-12-01 核实）**：本仓 `keymap.rs`/`slash.rs`/`permissions.rs`/`known-issues.md` 上列行号（keymap 全文一手核读）；Claude Code permission-modes 与 keybindings 官方文档（https://code.claude.com/docs/en/permission-modes、https://code.claude.com/docs/en/keybindings）；codex `codex-rs/tui/src/keymap.rs` 与 `keymap_setup/actions.rs`；opencode `packages/tui/src/config/keybind.ts`；pi-mono `packages/tui/src/keybindings.ts` 与 `coding-agent/src/core/keybindings.ts`；gemini-cli `packages/cli/src/ui/key/keyBindings.ts`。

### 32. 界面折叠与输出详略设计（2026-12-01 批次，调研定案，未落地）

**需求回溯**：用户提出「界面折叠，不展示思考内容和文件编辑的 diff」，记得 Claude Code 用 Ctrl+O，要求调研构思。

**Claude Code 官方语义（一手文档核实）**：Ctrl+O = **Toggle transcript viewer / view modes 循环**（`interactive-mode` 文档）——不是单一 verbose 开关，而是详略档位切换：Normal（tool calls 折叠为摘要 + 全文回复）→ Thinking（展开思考，仅该会话产生过 thinking 后出现在菜单）→ Transcript（详细视图：逐条工具执行详情、每条 assistant 消息带时间戳与所用模型、展开默认折叠行——MCP 调用折叠为 `Called slack 3 times` 计数行、跨 session 消息折叠为 `Message from @` 预览行）。Transcript 视图内另有键位：`transcript:toggleShowAll` Ctrl+E（classic renderer）、`transcript:exit` = q/Ctrl+C/Esc（`keybindings` 文档 Transcript context）。

**hf 现状（一手核实）**：

- 折叠基建已在：`crates/cli/src/tui/fold.rs:9-31`——transcript Item 分 `Line`（输出行不折叠）与 process 项 `Thinking`/`Tool`；**Thinking 默认折叠**、Tool 按 `lines.len() <= settings.tool_inline_lines` 定初始状态；settings 只有两项 `tool_inline_lines`/`fold_thinking`（`settings.rs:32-38`）。
- 折叠交互只有「最近一条」：`Action::ToggleFold`（Tab）→ `toggle_last_process()`（`tui/mod.rs:540-542`、`:1149-1166`）从尾往前找第一个 process 项 toggle——无任意条展开、无全局档位、无 transcript 视图。
- 缺口三条：① 全局详略档位循环（Claude Code view modes 同款）；② edit/write 的 diff 默认形态控制（diff 渲染现状待核实——本轮未定位到 edit 工具结果的 diff 渲染路径，设计前需补一次源码核对）；③ 重复同类工具调用的折叠计数（`Called ×N`）。

**设计定案**：

1. **详略三档 = 渲染层投影，不写回 transcript**：`ViewMode::Normal | Thinking | All` 作为 TUI 渲染期过滤器叠加在 per-entry 折叠状态之上——Normal = 现状（thinking 折叠 + 阈值折叠 tool）；Thinking = 追加展开全部 thinking；All = 全展开。切换无损（不改 fold.rs 的 per-entry bool），Esc/再按还原。这是本设计的关键架构决策：档位是视图开关，不是数据变更。
2. **Transcript 覆盖层**（All 档的形态）：F1 键位 overlay 同级的只读覆盖视图——逐条工具详情 + 时间戳 + 模型标注（Claude Code transcript viewer 同款），q/Esc 退出。不做主 transcript 内逐条光标选择展开（hf transcript 无焦点列表架构，覆盖层已覆盖「回看任意条」需求）。
3. **折叠计数**：连续同类 process entry（同工具名连续调用）在 Normal 档折叠为 `Called <tool> ×N` 一行（Claude Code `Called slack 3 times` 同款），Thinking/All 档展开——渲染期分组，不动数据。
4. **diff 默认形态**：edit/write 工具结果在 Normal 档压缩为 stat 行（`+3 −2 file.rs`，对齐 PR 统计习惯）或首尾 N 行 + 折叠计数；展开看全 diff。形态二选一待 D32.2；实施前先补一次 edit diff 渲染现状核对。
5. **键位（D32.1 待裁决，两案）**：详略循环键撞车——hf 的 Ctrl+O 已被 ToggleWeb 占用（`keymap.rs:269-272`）。案 A（用户肌肉记忆优先）：Ctrl+O 给详略循环，ToggleWeb 迁 Ctrl+Y（gemini TOGGLE_YOLO 位，弱冲突）或 alt+o；默认键变更需 release note 与 F1 overlay 自动跟随（`hint_for` 已实时化，零额外工作）。案 B（保守）：详略循环绑 Ctrl+E（Claude Code `transcript:toggleShowAll` 同位，hf 未占，零迁移）。倾向案 B——不动既有默认键。
6. **REPL 侧**：REPL 无 fold 系统，用 settings 档位 `view_mode = normal|thinking|all`（默认 normal）控制回显详略，不做键位（REPL 无 TUI 的折叠基建，键位留给 TUI）。
7. **明确不做**：逐条光标选择展开（覆盖层替代）、折叠状态跨重启持久（会话回放按默认档）、Thinking 档的会话级条件显示（Claude Code「产生过 thinking 才出现」——hf Thinking 档永远在循环里，无 thinking 时切换无效果即可）。

**待裁决（D 编号）**：
- **D32.1 详略循环键位**：案 A（Ctrl+O 迁 ToggleWeb）vs 案 B（Ctrl+E 零迁移）——倾向 B。
- **D32.2 diff 默认形态**：stat 行 vs 首尾 N 行——倾向 stat 行 + 展开全量。
- **D32.3 Transcript 覆盖层标注面**：时间戳/模型标注是否进第一版——倾向第一版只做全展开，标注 P2。

**来源（2026-12-01 核实）**：Claude Code interactive-mode（Ctrl+O transcript viewer 与 view modes 表，https://code.claude.com/docs/en/interactive-mode）、desktop（view modes 三档定义，https://code.claude.com/docs/en/desktop）、keybindings（transcript:toggleShowAll Ctrl+E，https://code.claude.com/docs/en/keybindings）；本仓 `fold.rs:9-31`、`tui/mod.rs:540-542/:1131-1166`、`settings.rs:32-38`、`keymap.rs:269-272`。诚实边界：codex/opencode/pi/gemini 四仓本轮只补到输出上限、目录树、workspace diff 插件与工具输出清理等外围证据，未定位到各家 thinking 折叠核心实现，§32 业界参考以 Claude Code 官方文档为主。

## 33. memory / rule / role / agent 四件套盘点与记忆生命周期（2026-12-01 批次，六源调研定案，未落地）

**需求回溯**：用户问「memory/rule/role/agent 四件套还有什么作用与意义可辅助 agent 设计、还缺什么；可克隆的顶级工具/插件设计有哪些可融合」。rule/agent 两件已有定案（§27 分层注入 / §30 spawn 面），本节裁决 memory 的缺口与 role 的承载面。研究克隆：`archive/mem0`（Apache-2.0）、`archive/letta-archive`（Apache-2.0，letta-ai/letta 现役源码已迁 `letta-ai/letta-code`，经典 Python 实现在其 `archive` 分支，按 README L36 核实）。

**四件套现状与价值判断（一手核实）**：

| 件 | 现状 | 判定 |
|---|---|---|
| rule | AGENTS.md + `.agent/rules` ≤32 个 + §27 P1 章节索引（实测 -84%） | 已对齐业界，无新动作。agents.md 开放标准：无必选字段纯 markdown；morphllm 对 2.5k 仓库的六段推荐（overview / build&test 精确命令 / code style 只写偏离默认项 / testing / security / commit）hf 已覆盖 |
| agent | subagent spawn 面已定案（§30 六源深读） | 无新动作 |
| role | 无 persona 概念 | 缺口最小：并入 memory block 的 persona 区（letta 同构），不单独造 role 系统 |
| memory | MEMORY.md 两层 3KB/层（`prompt.rs:625-632`）、`/remember` 仅用户级（`capabilities.rs:74`「model proposes, /remember user-approves」）、FTS5 trigram 会话检索（`store/src/lib.rs:627`） | **唯一大缺口**：无自动提取、无更新冲突裁决、无变更审计、无 persona 承载面 |

**mem0 借鉴（archive/mem0 源码实证）**：
1. 双相流水线：extraction（消息对 → 事实）+ update（四操作裁决）——`mem0/memory/main.py:760-773`（add 入口）、`:1206-1220`（ADD 事件返回）。
2. 四操作 LLM 裁决：ADD / UPDATE / DELETE / NONE，决策规则全在提示词模板 `mem0/configs/prompts.py:176-221`；UPDATE 按「信息量更富者胜」合并（arXiv 2504.19413 伪码 FindRelatedMemory + InformationContent 比较）。
3. 变更审计表：SQLite history（memory_id / old_memory / new_memory / event / is_deleted / actor_id / role + 时间戳）——`mem0/memory/storage.py:102-126` 建表、`:150-191` add_history、`:227-255` get_history 按时间排序可回放。
4. MemoryItem schema：id / memory / hash / metadata / score / created_at / updated_at——`mem0/configs/base.py:16-27`（hash 字段即内容去重键，与 §27 hash 去重同向）。
5. 不借鉴：graph memory（Neo4j/Memgraph/Kuzu/Apache AGE 四后端，`mem0/AGENTS.md:54`）与向量检索——无向量库裁决不变。另注意 mem0 官方博客自述现行算法已退到「单遍 ADD-only 提取」保时间线：四操作是可选增强而非默认，hf P1 同理（先 ADD + 冲突提示，UPDATE/DELETE 用户批准后开）。

**letta 借鉴（archive/letta-archive 源码实证）**：
1. memory blocks：core memory = Block 集合按 label 分区（`letta/schemas/memory.py:68` Memory 模型、`:85-102` 文件块重复 label 去重）、XML 注入（`:151-154` label 作 XML tag + chars_current）——「模型永远可见、无需检索」的常驻工作记忆。
2. 每 block 有 chars_limit（`:165`/`:192`/`:852`「The character limit for each block」）——预算在结构上，不在提示词里。
3. 自编辑工具五件：core_memory_append / core_memory_replace / memory_replace / memory_insert / memory_rethink——`letta/services/tool_executor/core_tool_executor.py:319/:328/:346/:683/:743`。不变量：模型只能改分配给它的 block、limit 溢出报错——与 hf「model proposes, user approves」同构，可升级为「persona/human 区模型直接改、project 区走批准」。
4. 三层记忆：core（常驻 block）+ recall（会话检索）+ archival（向量 passage）——archival 依赖 embedding（`letta/services/passage_manager.py:148` pgvector padding）不借鉴；recall ≈ hf FTS5 已有。
5. persona/human 双 block 是 MemGPT 原始设计（letta blog「Memory Blocks」）：persona 存角色/口吻/行为契约，human 存用户偏好——直接映射为 hf 的 role 承载面。

**设计定案**：
1. **MEMORY.md → 分区 block 化**：`persona`（角色/口吻/输出契约）、`human`（用户偏好/环境）、`project`（项目约定）三区，每区 chars_limit（复用现有 3KB/层预算为默认），注入格式沿用 §27 章节索引（区标题即章节、命中加载）——role 从此有承载面；两文件向后兼容（无区标题整篇归 project）。
2. **自编辑两工具**：`memory_append` / `memory_replace`（letta core_memory_* 同形，作用于分区 label），P0 仍走「模型提议 + 用户批准」不变量（`capabilities.rs:74` 不破坏）；自动落盘仅限 turn summary 类（§26 已有，永不触碰 MEMORY.md 的既有纪律不变）。
3. **四操作裁决（P1）**：回合结束模型可提议记忆变更（ADD/UPDATE/DELETE/NOOP 四枚举 + 理由），系统用 FTS5 在现有记忆条目上找相似候选（替代 mem0 的向量 top-s），UPDATE 按「更富者胜」合并；用户批准后落盘，变更写 history 审计表（mem0 storage.py 同构字段），可回放可回滚。
4. **与 §26/§27 边界**：§26 管会话内（任务账本/当前请求保护/摘要闭环），§27 管注入管线（分层/去重/预算/manifest），本节管「记忆内容的生产-更新-审计生命周期」——block 化产出物是 §27 ContextSource 的一个来源，四操作 diff 走 §27 manifest 记账；三层不打架。

**对既有候选的改判**：C 组「长期记忆（向量/embedding 检索）」改判为「FTS5 关键词候选 + LLM 四操作裁决」先行（零新依赖）；若 C-2 Ollama embeddings 实验成功且 FTS5 候选质量不足，再重评 embedding 候选生成（仍不引向量库，条目量级下线性扫描余弦即可）。

**分相**：P0 block 化 + memory_append/replace 两工具 + 注入格式 → P1 四操作裁决 + history 审计表 → P2 条目化 top-K 注入 + 变更回放 → P3 真机陪测（persona 区模型自改 + project 区批准流的实机验收）。

**P0 落地记录（2026-12-01，同日 commit）**：`crates/tools/src/memory.rs`——`## persona|human|project` 区标题解析（大小写不敏感、无标题文件整篇归 project 区，向后兼容）；`memory_append`（bullet 追加、幂等去重、区缺失自动创建）与 `memory_replace`（区内唯一 old_string 替换，同 edit_file 纪律）两工具注册进 mvp specs，scope `user|project` 定位两级 MEMORY.md；`permissions.rs` 把两工具注册为 Prompt-gated writers（workspace-write 默认分支），「模型提议 + 用户批准」不变量保持（`capabilities.rs` Memory writes 行同步更新）；注入层零改动（`load_memory` 原文注入，区标题即 §27 可见标记）。六单测：headerless 归 project / 分区切分 round-trip / 追加建区与幂等 / 未知区报错 / 区内唯一性 / 工具写临时 home 文件。

**P1 落地记录（2026-12-01，同日 commit）**：四操作集齐——ADD=`memory_append`、UPDATE=`memory_replace`、DELETE=新增 `memory_delete`（old_string 必须唯一命中区内一行，整行删除，同 replace 纪律）、NOOP=模型不调用即弃权。裁决辅助两面：`append` 写前对全文件 bullet 建临时 in-memory FTS5 trigram 表查 top-3 相似候选（store/search.rs `memory_candidates`，查询词按词 OR 展开、<3 字符退化为子串扫描），命中即在输出附 `similar` 数组与「改用 memory_replace 合并」hint——MEMORY.md 始终是唯一事实源，无持久索引无 stale，`/remember` 或外部编辑永远可见；`replace` 对信息更贫（新文本字符数减半以上）的替换附 warning 不拒绝，操作者批准兜底。审计面：store SCHEMA v3→v4 新增 `memory_history` 表（mem0 storage.py 同构字段 memory_id/old_memory/new_memory/event/is_deleted/actor_id/role + hf 扩展 scope/label/created_at；memory_id 为条目文本 fnv1a64），三工具落盘成功后 `record_audit` 追加一行，best-effort（审计失败绝不把已批准的写入变成模型可见错误，同 mirror 语义）；`Store::memory_history(limit)` 按时间倒序读取，回放 UI 留 P2。「模型提议 + 用户批准」不变量不破（`permissions.rs` 三工具全 Prompt-gated，`capabilities.rs` 行同步）。测试 11 个新增：store 审计 round-trip / 候选排序 / 短查询退化 / 空输入；tools memory_id 稳定性 / delete 落盘与审计 / delete 歧义拒绝 / append 相似提示 / replace 更富者胜；顺带修掉工具链 1.100 新 lint 在 slash.rs/tui/stream.rs 的 3 个存量 clippy error。

**明确不做**：向量库/图数据库（Neo4j/Kuzu）；后台定时自动提取（先回合内提议）；多用户/多 agent_id 维度（mem0 的 user_id/run_id 面，hf 单用户单机）；P2 之前不做跨会话自动注入 top-K（先手测质量）；letta 的 sandbox/tool_sandbox 面与 git-backed memory（`memory.py:76` git_enabled）。

**来源（2026-12-01 核实）**：mem0 论文 arXiv 2504.19413（双相与四操作伪码）、mem0 官方博客（现行单遍 ADD-only 与四层记忆管理）；letta docs memory blocks（docs.letta.com/guides/core-concepts/memory/memory-blocks，XML 注入与 self-editing）、letta blog「Memory Blocks」（MemGPT 起源）；agents.md 开放标准、morphllm AGENTS.md Spec 2026（六段推荐 / 2.5k 仓库分析）、agentsstandard.com 分层（user→project→subdir，佐证 §27 既有分层）；本仓 `prompt.rs:625-632`、`capabilities.rs:74`、`store/src/lib.rs:627`。

## 34. content 清洗与压缩：网页正文提取与 token 级压缩选型（2026-12-01 批次，六源调研定案，未落地）

**需求回溯**：用户点名「业界顶尖 content 清洗压缩技术：可克隆项目、业界设计、学术研读的实现」。接 §28 搜索工具（URL 归一去重 / 多引擎 RRF / 冷却闸门已落地），本节管「搜索结果与 fetch 回包进上下文之前的清洗与压缩」。研究克隆：`archive/trafilatura`（Apache-2.0）、`archive/reader`（Apache-2.0）、`archive/LLMLingua`（MIT）、`archive/RECOMP`（MIT，princeton-nlp/RECOMP 已 404，现址 carriex/recomp © 2023 Fangyuan Xu）。

**hf 现状（一手核实）**：
- `html_to_markdown` 是**无 DOM 的线性扫描器**（`crates/tools/src/web.rs:758`；docstring 自述「Not a full DOM parser: unrecognised markup degrades to its text content」`:755`）；SKIP 12 标签硬剔除（`:764-767`：script/style/head/noscript/template/svg + readability 六件 nav/header/footer/aside/form/iframe）——boilerplate 粗剔除已对齐业界常见做法，但**无正文判定**：不判主内容块，nav 之外的噪音（推广段落、页内重复列表、评论区）全保留。
- `MAX_TEXT_CHARS = 20_000` 硬截断（`web.rs:16`、`:196-197`）——**从头部砍**，无相关性选择：长文档后部（结论、代码示例、基准表）直接丢失，与 §27「信息位置比在不在场更重要」的 Context Rot 结论相悖。

**清洗面（trafilatura / reader 源码实证）**：
1. trafilatura 主链（基准评测 F 0.909 / precision 0.914 / recall 0.904，官方 evaluation 文档；README L59「rule-based extractor with built-in readability/justText fallbacks」）：RAW_TREE_PRUNE_XPATH 预修剪（`trafilatura/xpaths.py:188`）→ REMOVE_COMMENTS_XPATH 页脚/评论（`:161`）→ 提取级联（`trafilatura/core.py:167-209`）→ **fallback 择优**（`core.py:213-263`：正文过短先 baseline 再 justext/recall retry，按长度比例拒绝噪声）。
2. 正文判定判据（可直译 Rust）：link density（`trafilatura/utils.py:173` 注释「link text > this fraction of total text = link farm」；`trafilatura/readability_lxml.py:155-156` node>80 字符且 density<0.25 收录、`:293-294` density>0.5 / 0.2 按权重拒绝）；`trafilatura/main_extractor.py:672-687` 按元素类型（div 带 backtracking / list / p / head / quote）分档删密度块——比 hf 的全 SKIP 更细：同一标签在正文区保留、在骨架区删除。
3. 元数据：JSON-LD 解析（`trafilatura/metadata.py:186-207` title/author/date/lang 归一化）——hf 只取 `<title>`（`web.rs:188` extract_title）。
4. reader（r.jina.ai 服务本体）：markify DOM→Markdown 规则表（`src/services/markify.ts:36-102` 跳 script/meta/style/link）+ 引用链接尾注列表（`:151-182`）+ markdown 规范化（`src/utils/markdown.ts:1-39` 链接/图片/空行/缩进）——服务形态不克隆，hf 已有的 `[text](url)` 保留策略与 markify 同向。

**压缩面（LLMLingua / RECOMP 源码实证 + 2026 学术谱系）**：
1. LLMLingua（微软）：ppl 驱动 token 过滤（`llmlingua/prompt_compressor.py:198-243` get_ppl，condition_mode before/after = LongLLMLingua 问题条件打分 `:253-298`）；token 预算表达式分配（`apply_context_budget` `:38-66`）；LLMLingua-2 = BERT 系 token 分类丢弃式（默认模型 `microsoft/llmlingua-2-xlm-roberta-large-meetingbank`，`:94`；数据蒸馏思路：主 LLM 生成 token 级保留标签训小分类器）。
2. RECOMP：抽取式 = 检索编码器句级打分（`run_extractive_compressor.py:31-63` Contriever/DPR top-k）+ BM25 变体（`:9-15`）；摘要式 = LLM 蒸馏压缩提示词。
3. 学术谱系（2026 核实）：From Long Context to Selective Memory 综述（arXiv 2610.21165，记忆中心压缩谱系）；CompLLM（arXiv 2509.19228，压缩表示可复用、LLMLingua-2 句独立压缩是其线性复杂度同类）；gist tokens（arXiv 2304.08467）/ ICAE（arXiv 2307.06945）/ LCLM（0.6B encoder 端到端 latent 压缩）——**全部需要训练或本地小模型推理，均不做**。
4. 横评选型判据（edenai 2026）：LongLLMLingua 适合 RAG（10x 压缩保 71.8% 准确率 vs 无压缩 72.3%）、LLMLingua-2 通用 8x/150ms、RECOMP extractive 最快 80ms——hf 无本地小模型，取思想不取模型。

**设计定案**：
1. **P0 截断改选择**：20K 头部砍 → 空行/标题边界切块 + 块级相关性打分（RECOMP 抽取式降级：与查询的词频交集/FTS5，零新依赖）+ 预算内选块拼装，首尾块保底——长文档后部的高价值块不再丢失；纯函数可测，不动 DOM。
2. **P1 正文判定升级**：引 scraper/html5ever 建真 DOM，`html_to_markdown` 迁移——link density 双档（0.5/0.2 + node 长度 80）按元素类型分档删除（trafilatura main_extractor 判据直译）；metadata（JSON-LD title/author/date/lang）进 WebFetchReport。
3. **P2 fallback 择优**：主算法产出 < 最小长度阈值时降级（raw 树文本 → 纯文本抽取），按长度比例拒绝噪声；fetch 报告标 `cleaned: <method>` 可观测。
4. **压缩只做两件**：预算分配算法（LLMLingua apply_context_budget 的结构化预算思想）移植进 §27 分层管线；LLM 摘要复用 compaction 七相（RECOMP 摘要式同思想）。问题条件打分思想用于 §28 搜索结果与查询的相关性排序（LongLLMLingua 问题感知的降级：词频/命中位次）。

**明确不做**：LLMLingua/RECOMP 模型依赖（本地小模型推理、编码器 checkpoint、训练标签蒸馏）；embedding/向量检索（§27 裁决一致）；gist/ICAE/LCLM/CompLLM（需训练或改模型）；reader 服务化（r.jina.ai 形态，hf 只要库内清洗）；headless JS 渲染（需要时用户可配外部 reader/proxy URL，`apply_proxy` 已有挂点）。

**分相**：P0 块级选择替代硬截断 → P1 DOM + link density + metadata → P2 fallback 择优 + 清洗标注 → 真机 A/B（同页清洗前后 token 数与信息保全对比）。

**P0 落地记录（2026-12-01，同日 commit）**：`crates/tools/src/web.rs`——`MAX_TEXT_CHARS` 超限时不再 `take(头部)`，改 `select_blocks_by_budget`：空行切块、首尾块永远保留（文档开头 + 结论/基准表正是旧截断丢的部分）、`WebFetchInput` 新增可选 `query`（查询目的），有 query 时 middle 块按词频交集分数降序入预算（RECOMP 抽取式降级，零新依赖），无 query 时均匀步进采样保分布；省略处插 `[… omitted …]` 标记 + 尾注提示传 query 偏置；`truncated` 语义不变。三单测：query 偏置保首尾 / 无 query 保首尾与 spread / 短文透传。spec 描述与 schema 同步（query 字段）。

**来源（2026-12-01 核实）**：trafilatura 官方 evaluation 文档（990 文档基准表）；edenai「Prompt Compression Comparison: LLMLingua vs RECOMP」横评；arXiv 2610.21165 / 2509.19228 / 2304.08467 / 2307.06945；brightdata「LLM-Ready Markdown Fetch Tools 2026」（reader 免费额度 20 RPM 佐证服务形态）；本仓 `web.rs:16/:196-197/:755-767`。
## 35. REPL 非阻塞化与流式可见性：阻塞输入、思考黑盒、steer 死代码（2026-12-01 批次实证；2026-12-06 批次 P0 输入半落地——回合 dock）

**实证回溯**：两个「分析一下项目」会话（`1796137631050-10816` / `1796120202470-10116`）同型终局：109 秒内 90 次工具调用（read 52 + bash 38）、assistant 全程 0 条文本、读完 `runtime/main.cpp` 后进入最终综合响应，provider 长思考期间 journal 零新增、REPL 完全无法输入——用户感知「每次到这就卡住」。磁盘证据链：history.txt 23:07:10 输入记录、compaction-stats 23:08:59 更新（回合边界后压缩执行）、journal 22:42 后静默。流层有 120s 空闲看门狗 + 2 次重试（约 6 分钟后报错返回），但用户等不到。

**更正（2026-12-05，第四个同型会话后复核）**：上文把「每次到这就卡住」归因于 provider 长思考，不成立。两个会话的模型请求数都恰好是 64，是 `max_iterations` 软着陆结束了回合（KI-015）；随后的静默是 `save_session` 自锁（KI-014，9f5b97b 于 2026-12-01 13:11 引入），与 provider 无关，用一个字的提示词也能复现。本节的 P0（流式期间可输入）与 P1（输出契约）仍然成立且必要，但 P0 的「thinking 计数」解决不了当时的症状；REPL 侧的最小并入也不足以承载常驻输入区、新会话与队列，界面方案另行设计。

**hf 现状（一手核实）**：
- `turn.rs`：`AgentEvent::Steered` 分支注释原文 "the blocking REPL cannot type mid-turn"——steer 邮箱在 CLI 是死代码，仅 TUI/编排器可用。
- thinking delta 已进 journal block 类型（`thinking` 块存在），但 CLI 流式渲染不展示思考过程，长 reasoning 阶段界面零反馈。
- compaction 抖动根因已修（滞回闸，同批 commit）：`max_estimated_tokens = 10_000` 默认 + 无窗口配置走 AbsoluteMax，preserve 尾巴超阈值时逐边界重触发；lifetime stats 曾达 27k 事件×均删 2.8 条。

**方案设计**：
1. **P0 流式期间可输入**：流式消费循环（spinner 循环）内并入 crossterm 事件 poll——Esc 触发取消（复用 CancellationToken，已有路径），可打印字符缓冲入 steer 邮箱（runtime `steer_mailbox` 已存在，§11.2 语义），回合边界 drain。阻塞 REPL 的行编辑器状态机与流式渲染互斥，需处理 ANSI 光标重绘与 IME 提交窗口。
2. **P0 thinking 可视化**：thinking delta 计数进 spinner 状态（「thinking… N tok」），已有 thinking 块累计即可，不动渲染管线；完整思考流回放留给 T1 折叠投影（§32 已设计）。
3. **P1 输出契约**：系统提示词 T1 注入「分析/调研类任务须在工具循环中分段输出中间结论」——把会话实证的行为缺陷（90 次工具调用零文本）转化为注入契约；配合 §33 记忆 block 化的项目区记录「该项目分析进度」。
4. **P2 任务编排**：read_file 读取粒度契约（禁止 60 行逐段翻页，单文件 ≤454 行须整读）进 T2 按需注入或工具 spec 描述；与 §30 subagent 设计合流——大项目分析应派发 subagent 而非主循环翻页。

**明确不做**：REPL 全量异步重写（crossterm 事件循环与行编辑器整体重构，收益/风险比差，P0 最小并入即可）；steer 的回合中途打断注入（只在安全边界 drain，沿用 §11.2 裁决）；thinking 全文渲染进主输出流（干扰 markdown 块管线）。

**分相**：P0 输入 + thinking 计数 → P1 输出契约注入 → P2 读取粒度 + subagent 合流。验收：长 reasoning 会话中可 Esc 中断、可键入 steer、spinner 显示思考计数；分析任务出现中间小结。

**落地（2026-12-06 批次，P0 的「输入」半——回合 dock，已提交 f7ef14b；真机陪测待用户）**

实现没有走本节原 P0 的「流式消费循环内并入 crossterm 事件 poll」最小补丁，也没有做「明确不做」里排除的 REPL 全量异步重写，而是 2026-12-05 更正段预告的第三条路——**回合 dock**（`crates/cli/src/dock.rs` 新模块 + `turn.rs` Sink 抽象）。回合期间 REPL 持有一个三行内嵌视口（状态行/输入行/提示行）钉在屏幕底部，回合输出经 CompanionTerminal 的锚点自愈滚动到视口上方（astrcodey/codex reflow 模式，基建 §28 P1 已有）。原「明确不做」的裁决语境是 spinner 补丁与全量重写二选一；dock 是中间形态：空闲态编辑器原样保留，raw 会话只覆盖回合期间，空闲/回合的交接仍走完整 teardown/setup。

- **回合内输入**（P0 主目标）：draft 实时编辑；Enter 入队（follow-up 队列，回合后由 loop 顶 `deliver_queued_injection` 逐条投递——§11.4 既有管线，REPL 侧首次接通）；Ctrl+S steer 进 §11.2 邮箱（`AgentEvent::Steered` 从死代码变活）；键位走 keymap（submit/steer_submit/interrupt 均可重绑），Ctrl+C 恒中断；斜杠命令行入队时被截留（`captured`），回合结束后经 `pending_line` 重新走完整 dispatch——命令永不进提示队列。
- **状态行**（§31 调参面的 REPL 落点）：spinner 相位（Thinking/Tool N/Response）、queue N、steered N、todo x/y、jobs（每个运行中 job 带时长，`JobRegistry::running_elapsed` 新增，JobHandle 记 Running 翻转时刻）、mode、web（非 on 才显示）、effort、model、ctx 百分比。
- **cooked 消费者协同**：权限提示（`DockedPrompter` 包装）与 ask_user（`interact.rs` 经 `ACTIVE_DOCK` 槽位）各自挂起 dock——停读键线程、退 raw、抹视口，结束后恢复重锚。挂起窗口内 SIGINT 仍可触发取消（dock 全程武装 tokio ctrl_c 监听）。
- **架构面**：`TurnRenderer` 输出经 `Sink`（Plain/Dock）可插拔，所有 print 点收敛到 `write`/`phase_*`；`run_turn_interactive` 变分发器（TTY→dock，管道/测试→plain 原路径），11 处调用点全部显式传 `DockEnv`。dock 失败（raw/视口建立不成功）自动回落 plain。
- **未做**：P0 的 thinking 计数（dock 状态行可挂，下一小步）；P1 输出契约；P2 读取粒度与 subagent 合流。
- **测试**：dock 模块 6 个离线单测（键位决策/slash 截留判定/状态行分段与截断/时长格式），全套 workspace 回归绿；dock 的真实终端路径无 TTY 不可测，真机陪测待用户。


## 36. jcode.sh 视觉语言移植：等宽极简站点/界面设计参考（2026-12-01 批次，一手抓取调研，低优先级）

**调研方式**：抓取 `https://jcode.sh/` 原始 HTML（103KB）与 `site.css`（9.6KB）提取设计 token，非截图目测。

**设计 token（site.css :root 实测）**：
- 字体：全站等宽 JetBrains Mono（fallback ui-monospace/SFMono/Menlo）——终端工具品牌与排版一致性；字号阶梯 0.72/0.8/0.85/0.9/0.95/1.05/1.15/1.5/2/2.25/2.5rem
- 配色：六阶灰阶双色体系——`--ink #111`（主文）/ `--muted #666`（次文）/ `--faint #999`（弱文）/ `--rule #ccc`（分隔线）/ `--wash #f4f4f4`（洗底）/ `--bg #fff`；无 accent 彩色，层级全靠灰阶与字重
- 版式：单栏居中 `max-width: 860px`，正文限宽 `60ch`；圆角仅 8px/10px 两档 + 个别 2px
- 分隔线签名细节：`linear-gradient(to right, transparent, var(--rule) 15%, var(--rule) 85%, transparent)`——两端 15% 淡出渐隐，克制感的核心来源；active 态只换 `--ink`
- 内容结构：一句话定位 → curl 安装行 → 极少导航链接（6 个以内）→ 数据对比表（基准数据说话）→ 演示媒体 → FAQ

**移植方向（hf 软件界面/官网/文档站通用）**：
1. TUI/GUI 主题 token 对齐：六阶灰阶替代现有多彩 accent；分隔线/边框两端淡出在 GPUI/终端渲染层的等价实现
2. 文档站（若立项）：860px 单栏 + 60ch 正文 + JetBrains Mono + curl 行首屏，信息密度优先于装饰
3. README/文档排版沿用：基准数据表先行、导航链接收敛

**明确不做**：全站暗色（jcode 主体亮色，hf 终端产品本身暗色，站点保持亮色对比即可）；引入彩色 accent（与 jcode 极简灰阶相悖）。

**优先级**：P3 待评估——仅当 hf 官网/文档站立项或 GPUI GUI（§23）启动时作为视觉基准；不单独排期。

## 38. 严格站点处置与搜索链路完备化：站点策略表、正文体检、相关性护栏（2026-12-05 批次实测定案；2026-12-06 批次 P0+P1+P2 落地）

缘起是用户的两个问题：知乎反爬是不是不好绕过；能不能给严格的站点起个名字，让搜索与访问都不要这些链接。本节先回答，再把 `web_search` 到 `web_fetch` 整条链路按现状、缺口、定案过一遍。§28 已定的边界不翻案：对抗性绕过不采，403/429 诚实上报，站点适配器优先于 HTML 硬闯。实测发现的五处缺陷已按纪律登记在 `docs/src/known-issues.md` 的 KI-009 至 KI-013，只登记不修复。

**实测（2026-12-05，hf 自有路径）**

方法：临时集成测试直接调用 `tools::web_search` 与 `tools::web_fetch`，与模型实际走的是同一个 client、代理解析、UA 与 robots 处理；跑完即删，不入库。网络条件：本机代理当时未生效、出口在境内，`www.bing.com` 被 302 到 `cn.bing.com`，ddg 超时进入冷却，五个境外站 `fetch failed`。所以 Bing 的数据只代表「无代理的境内网络」这一种形态；§28 边界段里「完全无代理时只剩 bing 没有实测到」由此补上。

一、知乎在中文搜索结果里的占比。3 条中文查询共 29 条命中，知乎 5 条（问答 3、专栏 2），占 17%。另跑 2 条查询各 9 条命中，都带同样的 2 条知乎。对题的「rust 所有权」结果页前 5 条里有 2 条知乎专栏，「分布式系统 学习路线」前 4 条里有 1 条。

二、抓取侧逐站表现。

| 主机 | robots.txt（经 hf） | 直接请求（curl，同 UA，无 cookie） | hf web_fetch 现状 |
|---|---|---|---|
| zhihu.com（含 zhuanlan） | 整站 Disallow，连 /robots.txt 自身也被拒 | 问题页 403 Forbidden | 报 `robots.txt disallows …`，不发页面请求 |
| mp.weixin.qq.com | 整站 Disallow | 未测 | 同上 |
| xiaohongshu.com | 整站 Disallow | 未测 | 同上 |
| weibo.com | 整站 Disallow | 未测 | 同上 |
| www.linkedin.com | 整站 Disallow | 未测 | 同上 |
| linkedin.com（裸域） | 200、text/html、123 字符的「Checking your browser before accessing linkedin.com」 | 未测 | 读不到规则，fail-open 放行 |
| douyin.com | `*` 组只禁 /follow 与若干带参 URL | 200，`Set-Cookie: __ac_nonce=…`（JS 挑战） | 200，正文 0 字符 |
| toutiao.com | 禁 /item/、/group/ 等文章路径 | 未测 | 首页 200，正文 0 字符 |
| juejin.cn | 禁 /search、/editor 等路径 | /rust 返回 302 到 / | 200，正文 0 字符 |
| bilibili.com | 只禁少数路径 | 200，请求未带 Accept-Encoding 仍返回 `Content-Encoding: gzip` | 见下文「构建差异」 |
| csdn.net | Allow: / | 未测 | 首页 200，15,398 字符真实正文 |
| reddit、x、quora、medium、facebook | 网络不可达 | 未测 | 未测 |

三、Bing 的相关性。SERP 标题回显的查询是完整的，说明 hf 没有漏传；但 8 个不同的查询里只有 2 个对题。「rust 所有权」与「分布式系统 学习路线」对题。「rust tokio」在三种参数下分别拿到牛津 Bioinformatics 期刊页、拼多多开放平台登录页、通用 Rust 首页。「rust 所有权 借用检查器 原理」「Rust异步编程教程」「rust 所有权 生命周期」拿到同一组通用 Rust 页，后两条的 9 条命中逐条相同。「如何系统学习分布式系统」带不带空格都拿到「如何」的百科词条与歌词解析，并夹带一条成人内容的知乎问题。「大模型 agent 工具调用 是怎么实现的」拿到「大」字词典。对照实验排除了 hf 自己的嫌疑：去掉 `count` 参数后离题依旧；`mkt=zh-CN` 只在对题查询上试过，结果无差别。

四、假成功。抖音、头条、掘金三站是 200 加空正文；LinkedIn 裸域的 robots.txt 是一张浏览器检查页，`parse_robots` 读不到任何规则于是放行。

五、GBK 乱码。抽样 15 个主流中文站点，13 个 UTF-8、1 个 GBK、2 个不可达。GBK 的是 pconline.com.cn（响应头不带 charset，页面 meta 声明 `charset=gbk`），经 hf 抓回 50,821 字符，其中 8,721 个是替换符（17.2%），标题也是乱码，并按成功缓存。

构建差异，记录在案以免误判。B 站视频页在 `cargo test -p heartflow-tools` 下抓回 23,121 字符乱码，起初记为缺陷，核对后不成立：reqwest 的 `gzip` 与 `brotli` 特性由 `crates/api` 声明，依赖图统一后发布版能解压（`cargo tree -p heartflow -e features -i reqwest`），单独编译 tools 时没有这两个特性才出乱码。GBK 那条不受此影响，发布版与测试构建是同一条解码路径。

**回答：知乎反爬是否不好绕过**

是，而且不值得绕。三层证据叠在一起：robots.txt 整站拒绝，说明站点方明确不让自动抓取；无 cookie 的直接请求被 403，说明即便无视 robots 也拿不到页面；页面正文靠 JS 加载并压在登录弹层后面，说明即便拿到 HTML 也没有正文。要打通只能走签名逆向、养 cookie、代理池这一路，正是 §28 已否决的对抗性路线。所以「起个名字，搜索与访问都不要」是对的判断，而且不是知乎一家的问题：微信公众号、小红书、微博、LinkedIn 的 robots 同样整站拒绝，抖音、头条是 JS 空壳。hf 现状是抓取侧已被 robots 挡住、搜索侧毫不知情，两个工具自相矛盾。

**现状链路（代码实证）**

搜索：`search::search`（`crates/tools/src/search.rs:81`）读 `HEARTFLOW_SEARCH_ENGINES` 取引擎，`fan_out`（:174）每引擎一线程并过 `health::run_gated`（并发 1、间隔不低于 120ms、失败冷却），各引擎 `fetch_hosted` 加纯解析器，收 `answered` 与 `failed`，`fuse::fuse`（`fuse.rs:98`：`url_key` 归一、跨引擎合并、RRF k=60、截到 limit），`fit_budget`（:199：标题 200 字符、摘要 500 字符、预算默认 12,000），报告。

抓取：`web_fetch`（`web.rs:535`）解析 URL，`ensure_public`，建 client，读 cookie jar，查磁盘缓存（:560，先于 robots），robots 检查（:574，只看初始 URL），每主机限速（:581），退避发送（:588，重定向在 `send()` 内由 `Policy::limited(5)` 自动跟随，:55），最终 URL 复检（:620，只做 SSRF，且发生在请求之后），读 body 至多 1 MiB，`from_utf8_lossy`（:650），HTML 转 markdown，2xx 即缓存（:675），报告。

**缺口（按危害排序，括号内是对应的 KI）**

- G1（KI-012）重定向链不逐跳检查。robots 只看初始 URL，SSRF 只在最终 URL 上事后补一次；中间跳转不检查，内网跳转的 GET 会先发出再被拒绝，以内网为中间跳转、公网为终点的链路连报错都没有。属安全相关。
- G2（KI-011）离题应答没有护栏。`parse_bing` 只校验 `id="b_results"` 容器存在，答非所问的结果照常进融合；境内无代理时 bing 是唯一应答引擎，模型拿到的是看似可信的无关链接。
- G3（KI-010）假成功。200 加空正文、200 加浏览器检查页都按成功返回；检查页正文非空，会写盘缓存 6 小时。
- G4（KI-009）搜索不感知抓取侧的可读性。整站被 robots 拒绝的链接照常占名次与限额，模型逐条抓取才被拒。
- G5（KI-013）非 UTF-8 乱码。声明 GBK 的页面以替换符返回并缓存。
- G6 Bing 请求形状与已知可用的形状不一致。不带 `Accept-Language`，不带安全搜索参数 `adlt`；`count` 无效；`bing.com/ck/a` 的跳转包装没有解包逻辑（今天的响应里没出现包装，属潜在缺口，SearXNG 的实现有处理）。
- G7 解压特性归属是隐性的。tools crate 自己声明的 reqwest 不含 `gzip`、`brotli`，靠 api crate 的特性统一才在发布版可解；`deflate`、`zstd` 两个方向都不覆盖。
- G8 模型面契约沉默。两个工具的 description 没有告诉模型哪些站点读不了、空正文是什么意思、被拒之后该怎么办。

**设计定案**

目标链路如下，标「新增」的是本节加入的步骤。

搜索：查询，引擎请求（闸门），应答结构体检（已有），【新增】相关性体检，【新增】站点策略过滤，归一去重融合，限额，字符预算，【新增】报告带 `excluded` 与说明。

抓取：URL，【新增】站点策略，SSRF，robots，缓存，限速与退避，【新增】重定向逐跳复检，读 body，【新增】正文体检（解码、压缩、挑战、空壳），缓存，【新增】报告带 `unreadable`。

一、站点策略表（G4）。编译进二进制的种子表，零依赖，不引公共后缀列表。

| 条目 | 类别 | 依据 |
|---|---|---|
| zhihu.com | Wall | robots 整站拒绝；直接请求 403；占中文结果 17% |
| mp.weixin.qq.com | Wall | robots 整站拒绝 |
| xiaohongshu.com | Wall | robots 整站拒绝 |
| weibo.com | Wall | robots 整站拒绝 |
| linkedin.com | Wall | www 的 robots 整站拒绝；裸域以浏览器检查页应答 |
| douyin.com | Shell | `__ac_nonce` JS 挑战，200 加空正文 |
| toutiao.com | Wall 加 Shell | 文章路径被 robots 拒，首页 200 加空正文 |

Wall 指 robots、403 或登录墙，Shell 指靠 JS 渲染的空壳。实测可读因而不收的有 csdn.net、doc.rust-lang.org、developer.mozilla.org、runoob.com、rustwiki.org、theajack.github.io、javaguide.cn、baike.baidu.com；bilibili.com 的 robots 放行且发布版可解压，也不收；juejin.cn 只测到首页空壳、文章页未测，暂不收（D38.7）。reddit、x、quora、facebook、instagram、medium 本机当日不可达，待补测（D38.1）；公开资料称 reddit.com 对 `*` 整站 Disallow，未取原文，按未核实处理。

匹配规则：主机（`Url::host_str()`，已是小写与 punycode）等于条目，或以点号加条目结尾。`zhihu.com` 命中 www.zhihu.com、zhuanlan.zhihu.com、link.zhihu.com，不命中 notzhihu.com；`mp.weixin.qq.com` 只命中这一个主机。粒度由条目自己表达，所以不需要公共后缀列表。条目校验：非空、至少两段、每段只含 `[a-z0-9-]`、不是 IP 字面量；非法条目写进 `note`，不阻断。

扩展入口是环境变量 `HEARTFLOW_WEB_BLOCKED_SITES`，逗号分隔，叠在种子之上，只增不减。选环境变量而不是 config.toml 有两个理由：tools crate 按依赖拓扑不能依赖 provider 的 config；既有 web 旋钮（`HEARTFLOW_SEARCH_ENGINES`、`HEARTFLOW_WEB_CACHE`、`HEARTFLOW_COOKIE_JAR`）全是环境变量。不改写成 `-site:` 查询：改查询会改变结果页本身，各引擎语法也不一，过滤放在结果侧才可控。

二、搜索侧过滤（G4）。位置在 `search_with` 收完 `answered` 之后、调用 `fuse` 之前，对每个引擎的列表 `retain`。名次语义保持「只对留下的 URL 递增」，与 `url_key` 解析失败不占位是同一条纪律（`fuse.rs:102-120`）。报告新增 `excluded`（条目到被剔除的唯一 URL 数，空则不序列化，同 `failed` 的做法），`note` 追加一句说明。P1 再让引擎多要 50%（`limit` 加其一半，封顶 25）补偿预期剔除；Bing 不论 count 只给一页约 10 条，这一项收益有限。

三、抓取侧拒绝与重定向（G1、G4）。拒绝位置在解析 URL 之后、`ensure_public` 与缓存查询之前。先于缓存是为了让后加的条目对已缓存的副本同样生效。错误文案带下一步：`zhihu.com is on the blocked-site list (anti-bot wall); web_fetch cannot read it — look for the same content on another site or pass the link to the user`。对 Wall 类站点 robots 现在已经会拒，策略表的增量有三点：省掉每主机一次 robots.txt 请求；文案从「robots 不允许」变成「该站点读不了、请换来源」；Shell 类站点 robots 拒不了，由策略表给出确定结论。

重定向分两步。P0 在 `final_url` 上补站点策略与 robots 复检，命中即报错并带上最终 URL，不返回正文也不缓存；请求此时已经发出，这是止损，不是防护。P1 改成逐跳手动跟随（`redirect::Policy::none()` 加自写循环，上限 5 跳），每个 `Location` 在发送前过站点策略、`ensure_public`、robots 三道检查。robots 的检查要在循环里同步取 robots.txt，reqwest 的 redirect 回调跑在运行时线程上做不了阻塞请求，所以不能走回调。P1 落地后「内网跳转先发出再被拒」的窗口才真正关上。

四、正文体检（G3、G5）。纯函数，输入 status、content-type、最终 URL 与解码后的正文，输出不可读的原因。

- `binary`：content-type 不是文本类（image、octet-stream、pdf、zip 等），或正文含 NUL。文案点名类型，PDF 提示未支持。
- `undecodable`：替换符占比超过 5%。解码链落地后只剩真二进制会命中，是解码的兜底。
- `empty`：2xx 的 HTML，提取正文去空白后不足 80 字符，判为「页面由 JS 渲染，web_fetch 读不到」。
- `challenge` 与 `login`：短正文（不足 600 字符）命中标记。英文标记如 checking your browser、just a moment、verify you are human、enable javascript and cookies、ddos protection、challenge-platform、`__ac_nonce`、`__ac_signature`；中文标记如人机验证、安全验证、滑块验证、正在验证您的浏览器、浏览器安全检查、访问过于频繁、请完成验证、登录后查看。限定短正文，是为了不让长页面里一个登录表单或一句「验证码」被误判。

落点是 `Ok(report)` 加 `unreadable: Option<String>`，None 时不序列化，形状不变，同 `cookieJarWarning` 的做法。不转成 `Err`，因为状态码、标题与最终 URL 对模型仍然有用。命中体检的一律不缓存。非 2xx 的处理不变。

解码链按这个顺序：Content-Type 的 charset，BOM，前 1024 字节里的 `<meta charset>` 与 `<meta http-equiv>`，严格 UTF-8 校验，`chardetng` 嗅探加 `encoding_rs` 解码。两个 crate 已是 runtime 的直接依赖，在 Cargo.lock 里，tools 加为直接依赖不引入新下载。`raw=true` 的语义不变。

五、相关性护栏与 Bing 请求形状（G2、G6）。词项是查询按空白切分后转小写；拉丁词项取前 5 个字母做前缀匹配以容忍词形与拼写纠正，CJK 词项整串子串匹配。命中率是在该引擎结果集任一条的「标题、摘要、URL」里出现的词项数除以词项总数。命中率不超过 1/2 判离题。用今天看到的结果回放：「rust tokio」的牛津期刊页与拼多多页是 0/2，通用 Rust 页至多 1/2；「rust 所有权 借用检查器 原理」的通用 Rust 页至多 1/4；「Rust异步编程教程」的雨课堂页是 0/1；「如何系统学习分布式系统」是 0/1；对题的「rust 所有权」与「分布式系统 学习路线」都是 2/2，通过。处置分三档：另有对题引擎时应答，离题引擎不进融合，列入 `failed` 并写明 `answered off-topic: 1 of 4 query terms found in its 9 results`，沿用既有通道；全部应答引擎都离题时结果照给，`note` 置顶说明；不进冷却闸门，因为这不是拒绝而是答非所问，冷却会误伤下一个查询。阈值是起始值，上线前要用带标注的查询集校准。

Bing 的请求形状向 SearXNG 当前实现对齐（2026-12-05 读 `searx/engines/bing.py`，AGPL-3.0-or-later，只取协议事实，不取代码）。加 `Accept-Language`：查询含 CJK 用 `zh-CN,zh;q=0.9,en;q=0.5`，否则 `en-US,en;q=0.9`。这一项对出口在境外的代理网络最有用，否则中文查询拿到的是出口地的 locale。加 `adlt=moderate`：今天一条中性查询里出现了成人内容。去掉 `count`，§28 边界段已记它对无 cookie 客户端不生效，今天复测相同。解包 `bing.com/ck/a?…&u=a1<base64url>`，www 与 cn 两个主机都处理。`mkt` 不加。不发任何会话 cookie，即使它能改善相关性，那属于对抗性绕过。

六、解压归属（G7）。tools crate 自己声明 `gzip` 与 `brotli`，api 已在依赖图里启用，零新增 crate；需要解压的一方自己声明，不再隐性依赖兄弟 crate 的特性。`deflate` 与 `zstd` 要新增 crate，是否值得看实际遇到的频率（D38.5）。`undecodable` 判定留在体检里作兜底。

七、模型面契约（G8）。两个 spec 的 description 同步。`web_search` 说明读不了的站点已剔除、`excluded` 的含义、转交的链接不要去 fetch。`web_fetch` 说明被策略拒绝是带原因的错误、`unreadable` 各类的含义与下一步。

**分阶段**

P0 止血，全部在 `crates/tools`，零新依赖：站点策略表与匹配；搜索侧过滤、`excluded` 与 note；抓取侧先于缓存的拒绝；最终 URL 的策略与 robots 复检；正文体检与 `unreadable`、不缓存；两个 spec 文案。新增 `crates/tools/src/site_policy.rs`，体检函数从 `web.rs` 拆出。

P1 正确性：重定向逐跳手动跟随；正文解码链；tools 声明 `gzip` 与 `brotli`；搜索向引擎多要 50%。

P2 质量：相关性护栏；Bing 请求形状四项。

P3 多样性：带密钥的搜索 API 引擎（Brave、Tavily、Exa，BYOK，沿 §28 P1 的 BYOK 后端判决），以及面向境内用户的 SearXNG 自建指引（D38.6）。

接口面同步义务：两个报告结构新增字段、新增环境变量、spec 文案变化，落地时须同步 README、docs/src 的 tools.md 与 env-vars.md、AGENTS.md 的 web_search 段与环境变量表、bucket notes、wiki.json，并重跑 `bash scripts/gen-llms.sh`。

**测试与验收**

离线测试全部是纯函数，不碰网络：

- 策略匹配：后缀、大小写、punycode、`mp.weixin.qq.com` 只命中单主机、notzhihu.com 不命中、非法条目进 note。
- 搜索过滤：剔除发生在融合之前（被剔除项不占名次）、`excluded` 按 URL 去重计数、无剔除时 JSON 与现状逐字节一致、全部剔除时走「no results」并带说明。
- 抓取拒绝：命中条目的 URL 在缓存查询之前返回错误，以缓存目录没有新增文件来断言。
- 体检：五类各有 fixture（LinkedIn 检查页原文、抖音 `__ac_nonce`、空壳、`image/png`、GBK 乱码样本）；长页面不误判（正文含「登录」与「验证码」的 2 万字符页面不判 login 或 challenge）。
- 解码链：头部 charset、meta charset、BOM、纯 UTF-8、非法序列兜底，五个样本。
- 相关性：今天的离题样本以标题与摘要做成脱敏 fixture，全部判离题；对题的多词查询（如「kubernetes ingress nginx 配置」）不被误判。
- 重定向：逐跳判定函数的三道检查各有拒绝样本，跳数上限。

真机验收走 hf 自有路径：

1. `HF_LIVE_QUERY="rust 所有权" cargo test -p heartflow-tools live_search -- --ignored --nocapture`：hits 里没有知乎，`excluded` 报 zhihu.com，其余都是可抓页面。
2. `web_fetch` 知乎 URL：错误点名策略表并带换来源指引。抖音、头条、掘金：`unreadable` 有值，缓存目录里没有对应文件。
3. `web_fetch https://www.pconline.com.cn/`：替换符为 0，标题可读。
4. 境内无代理下重跑今天的查询：离题的要么在 `failed` 里被点名，要么 note 置顶，不得以正常结果的形态出现。
5. 带标注的 40 条中英文查询上，相关性护栏把对题判成离题的不超过 1 条。
6. 一个 302 到整站 Disallow 主机的公开跳转链接：报告错误并带上最终 URL；P1 之后目标站没有收到页面请求。

**不做**

对抗性绕过一律不做：签名逆向、会话 cookie 伪造（包括用来治 Bing 离题）、住宅代理、anti-detect 浏览器、验证码识别、仓内浏览器渲染，沿 §28。默认不接入第三方 reader 中转（r.jina.ai 一类）：每个 URL 都会交给外部服务，中转本身也可能在替用户绕墙，是否作为可选能力见 D38.6。不引入公共后缀列表依赖，不做 `-site:` 查询改写，不提供移除种子条目的开关。相关性的语义判重、按查询意图自动路由站点适配器、搜索结果翻页与时间范围过滤都不在本节。

**待裁决**

- D38.1 种子范围：实测过的 7 条直接入表；境外 6 家等可达网络下补测 robots 与页面表现后再定。
- D38.2 被剔除的结果给模型看多少。建议按站点计数，另附至多 3 条「标题加 URL」供模型转交用户在浏览器打开：知乎上常有最好的中文回答，直接丢掉对用户是损失，转交不花抓取，模型即使无视提示去 fetch 也只是立即返回的拒绝。备选是只给计数。
- D38.3 环境变量名与只增不减：建议 `HEARTFLOW_WEB_BLOCKED_SITES`，只增。
- D38.4 相关性阈值与处置：建议不超过 1/2 判离题，多引擎时剔除、单引擎时保留并加 note，不进冷却。
- D38.5 解压特性：建议 tools 自行声明 `gzip` 与 `brotli`；`deflate` 与 `zstd` 需新增 crate，看实际频率。
- D38.6 带密钥的搜索 API 与 reader 中转：是否立项；密钥走环境变量，同 provider 密钥的纪律，只报来源不打印值。
- D38.7 掘金与头条的收录证据：各抓一篇文章页（`/post/`、`/item/`）补证后再定。

**来源（2026-12-05 核实）**：本仓 `crates/tools/src/search.rs`、`search/{fuse,normalize,health,engines,sites}.rs`、`web.rs`、`lib.rs` 上述行号；`crates/tools/Cargo.toml:21` 的 reqwest 特性，`cargo tree -e features -i reqwest` 对 heartflow 与 heartflow-tools 两个包的输出；SearXNG Bing 引擎源码 https://github.com/searxng/searxng/blob/master/searx/engines/bing.py（AGPL-3.0-or-later，只取协议事实）；SearXNG 相关讨论 https://github.com/searxng/searxng/issues/2797；reddit.com robots.txt 的公开讨论（r/bigseo，2025-06，经检索摘要得知，未取原文，按未核实处理）。探测用的临时测试文件已删除，未入库。

**落地（2026-12-06 批次，KI-009 至 KI-016 一并，已提交 ace0fd6）**

P0+P1+P2 一批全部落地，实现面与定案的偏差只有两处，都记录在案：重定向没有先做 P0 止损再改 P1，而是直接落了 P1 的逐跳手动跟随（`redirect::Policy::none()` + 自写循环上限 5 跳，每跳发送前过站点策略、`ensure_public`、robots，`Url::join` 支持相对 Location），P0 的最终 URL 补检被它取代；tools 把 `chardetng` 与 `encoding_rs` 声明为直接依赖（定案四的预言成立——两者已在依赖图里，零新增下载）。

- **站点策略表**（G4/KI-009）：`crates/tools/src/site_policy.rs`，种子 7 条照定案一，`HEARTFLOW_WEB_BLOCKED_SITES` 只增、非法条目（IP 字面量、单段、坏字符）进 note。搜索侧在 `search_with` 融合前 retain，名次只对存活者递增，报告新增 `excluded`（条目→唯一 URL 数，空则不序列化）；抓取侧在解析之后、SSRF 与缓存之前拒绝，文案带换来源指引。
- **正文体检**（G3/KI-010）：`body_sanity` 纯函数五类（binary/undecodable/empty/challenge/login），落点 `unreadable` 字段（None 不序列化），命中一律不缓存；挑战标记先于空壳判定（挑战页可见文本通常不足 80，具体结论优先）；可见文本按字符数不按字节（CJK 三字节差三倍）。缓存命中在正文前缀宣告 age。
- **解码链**（G5/KI-013）：`decode_body` 按权威序 Content-Type charset → BOM → meta charset（前 1024 字节）→ 严格 UTF-8 → chardetng+encoding_rs。
- **重定向**（G1/KI-012）：见上。
- **相关性护栏与 Bing 形状**（G2/KI-011）：词项命中率 ≤1/2 判离题；离题引擎在有对题同伴时不进融合、进 `failed`（写明 n/m），全部离题时照给并 note 置顶；不进冷却。零结果引擎不判离题（空集无证据）。Bing 去 `count`、加 `adlt=moderate`、`Accept-Language` 随查询脚本；`ck/a?u=a1<base64url>` 解包（www/cn），不伪造 cookie。
- **web_fetch 选块与分页**（KI-016）：选块单元加级（空行块→标题行切→行边界 ≤1200 字符→字符硬切），首块恒保、尾块 ≤400 字符才保底；新增 `offset` 入参与 `nextOffset` 出参（页一带偏置、后续页为首个被省略单元起的连续窗口）；query 零命中正文明说；缓存命中正文宣告。两个 spec 文案按定案七同步。
- **测试**：tools 161 个离线用例（种子匹配/剔除计数/抓取拒绝不触网/五类体检/解码五样本/护栏三态/解包三例/选块与分页/预算饥饿复现），runtime+cli 全套随批次全绿。D38.5 解压特性（gzip/brotli）**未做**：解码链落地后 undecodable 兜底已覆盖乱码面，解压特性另批处理。D38.1–D38.4/D38.6/D38.7 待裁决项维持原状（种子范围、转交条数、env 名已按建议值实现——`HEARTFLOW_WEB_BLOCKED_SITES` 只增、阈值 1/2）。同批的 KI-014/015 修复见 `known-issues.md`。

## 39. 回合 dock v2：三区分离、滚动区域插入、定制面与折叠设计位（2026-12-06 批次，三源研究定案；v1 当日返工）

**缘起**：用户真机验收 §35 P0 回合 dock 后报两症——「输入框、bar、agent 的输出重叠在一起」「md 渲染的标题还是没显示出来」；另要求：参考社区同类优秀 TUI（克隆代码分析）、多设计必要的定制 API、给 Claude Code 式 Ctrl+O 折叠（思考/输出/工具细节）留设计位。

**根因（一个 bug 两症）**：v1 `write_above` 对每个完成行都把光标移回**同一个**视口顶行再打印——一批 N 行里前 N-1 行被末行覆盖；markdown 块的首行（通常即标题）被删＝「标题不显示」，输出与 dock 互相覆写＝「重叠」。教训：内嵌视口上方的输出插入不能依赖「写完再 heal 重锚」，必须从机制上保证 dock 行永不被写。

**三源研究**（archive/ 浅克隆，同日）：

- **openai/codex**（Apache-2.0，Rust + ratatui，同栈同形，最优先）：`codex-rs/tui/src/insert_history.rs` 的 Standard 模式即正解——DECSTBM `SetScrollRegion(1..viewport_top)` 把滚动区域限制在 composer 上方的屏幕行，光标停在区域末行，每行前发 `\r\n` 在区域底滚动一行、落一行；溢出自然进终端原生 scrollback，composer 行**从未被写入**；写入前按宽度预折行（URL 保真的自适应折行策略），`write_buffered` 单次突发写，光标位置中立。composer 视觉：`Block::default().borders(TOP|BOTTOM)` 灰色细线上下框住输入区，`composer_gap` 在其上方保留一行提示/间隔行；状态行是独立 widget（截断带省略号 + 超链接投影 + 按尺寸缓存的布局）。折叠：`transcript_view/disclosure.rs` 的 `Disclosure { expanded: HashSet<工具组id>, focused, detailed, live_ids }`——默认收起、按组展开、detailed 全展开、活动组单独追踪；Ctrl+T 开 transcript overlay（已提交 cell + 只渲染的 live tail，带缓存键），键位提示串 `ctrl+o t/f4 inspect activity`（Ctrl+O 是 leader 前缀）。transcript 是完整阅读面（search/select/copy/bookmark/footer）。本仓自身注释里引用的 astrcodey resize-reflow 与 maki-ui present 纪律已在 §28/编辑器落地，不另克隆。
- **charmbracelet/crush**（**FSL-1.1-MIT——只借鉴设计思想，未取任何代码**）：全屏 alt-screen + viewport 滚动阅读；状态条 = TTL 瞬态消息（默认 5s）+ keyed 消息（属主清除前常驻）+ mode 徽章 + help 提示行；diff 折叠、thinking 窗口独立于主输出流。验证了本 dock `note_at` TTL 瞬态提示的取向（本仓 2s，crush 5s，均可调）。
- **sst/opencode**（MIT）：转录/输入/状态三分面同构，无超出 codex 的新机制，未深读。

**v2 实现**（当日落地，已提交 f7ef14b）：

- **分离机制**：`insert_above` 采用 codex Standard 模式（本仓以 `csi()` 裸序列出口实现 DECSTBM/RI——crossterm 0.29 无此命令，codex 是自制终端封装）；批内每行前置 `\r\n`（raw 模式必须 `\r\n`）；dock 不在屏底（area.y==0）时退化为普通写 + heal（罕见边界）。dock 行从机制上不可达，anchor heal 只服务 resize。v1 的 heal 依赖整体废除。
- **三区视觉**：四行布局 = 空行（间隔）→ 横线+状态行（状态段 accent 色，行内余宽以 muted `─` 填满——codex composer 边框与 crush 状态徽章的折中，最简且不吞行）→ 输入行（`› ` + textarea）→ 提示行。`DockLayout { status, hints }` 决定行数（2/3/4 行），IME 锚点随布局行号走。
- **批序保真**：`complete_lines` 纯函数切分完成行/残留半行，多行块顺序不乱——单测点名 v1 覆盖 bug（`batching_keeps_line_order_and_leaves_the_partial`），横线填宽与行数随开关亦有单测。
- **定制面（API）**：`[settings]` 新三旋钮 `dock_enabled`（关掉即回 plain 滚动渲染）/`dock_hints`/`dock_status`，随 settings.toml 用户/项目两层覆盖与回合边界热重载既有管线走，`hf config export settings` 自动带出；键位面 submit/steer_submit/interrupt 全走 keymap 可重绑；主题 heading/accent/muted 三 token 已入 dock 用色。状态段是 `DockStatus` 结构化数据（queue/steered/todo/jobs+时长/mode/web/effort/model/ctx），后续加段是加字段加一段渲染，不动机制。
- **测试**：dock 单测增至 9 个（键位决策/截留/状态段/横线填宽/截断/批序/布局行数/时长），全套 workspace 回归绿，panic 预算 debt=0（v1 的 expect 已在此前批次改降级）。
- **真机**：非 TTY 路径（hf prompt）不受影响 exit 0；dock 的 DECSTBM 路径需要真终端，**用户陪测清单**：① 输出与 dock 三区分离、无重叠；② 长输出的标题行完整显示；③ 回合中输入/入队/steer/中断；④ `/status` 截留后回合结束执行；⑤ ask_user/权限弹出与恢复；⑥ 缩放终端后 dock 重锚。

**折叠设计位（明确留位，不在本批实现）**：Ctrl+O/折叠沿 §32（Claude Code 三档 view mode）与本节 codex Disclosure 模型合流——dock 状态行加 `inspect` 提示位，回合历史以「已提交 cell + live tail」建模后，折叠态挂在工具组 id 上（默认收起、按组展开、detailed 全开），转录阅读面（滚动/搜索）沿 codex transcript_view 分层（视图持阅读态，应用持历史）。实现位次排在 §35 P0 剩余（thinking 计数，dock 状态行小步）与 §32 详略档位之后。

**来源（2026-12-06 核实）**：codex `codex-rs/tui/src/{insert_history.rs,custom_terminal.rs,bottom_pane/chat_composer.rs,composer_gap.rs,bottom_pane/status_line.rs,chatwidget.rs,transcript_view/disclosure.rs,keymap.rs}`（Apache-2.0，浅克隆 archive/codex）；crush `internal/ui/model/status.go`（FSL-1.1-MIT，只读设计，未复制代码，浅克隆 archive/crush）；opencode（MIT，浅克隆 archive/opencode，未深读）。许可证对代码取用的约束已如实记录：仅 codex 机制被参考实现（实现为本仓自有代码，未复制），crush 无代码取用。

**返工记录（2026-12-06 第二次真机验收）**：v2 上机仍有**晃动**与**闪屏**，输入条不在屏底。三症同源于锚点管理，与插入机制正交：

- **晃动**：`insert_above` 写完光标停在历史区末尾（dock 区外），下一次 `redraw()` 的 `heal_anchor_drift` 探到光标在视口外即**重新推导视口矩形**（伴随 `append_lines` 滚屏 + `clear_region(AfterCursor)` 擦除）——dock 被拖到光标处再弹回，每批输出一次。插入机制钉住 dock、heal 又拖走，两机制互相打架。codex 的 insert_history 注释明言「cursor-position-neutral」，正为此。修法：插入突发末尾 `MoveTo` 还原 dock 的 IME 锚点（`ime_anchor` 抽出为 `redraw`/`insert_above` 共用），heal 从此恒为早退 no-op。
- **输入条不在屏底**：`with_inline` 在当前光标处锚定，转录短时 dock 浮在屏中。修法：`pin_bottom`——begin/resume 先查 `crossterm::terminal::size()` 并 `MoveTo(0, screen_rows - height)`，视口落在最后 `height` 行；尺寸读不到时退回光标锚定。
- **闪屏**：区域切换 + 批量写 + 帧差分的多段转义在 WT 上露出中间帧。修法：`print_above` 全程包 `BeginSynchronizedUpdate`/`EndSynchronizedUpdate`（编辑器 maki present 纪律同源），DEC 2026 兼容终端整段一次上屏。

三条都是「终端所有权纪律」的细则而非设计变更：插入光标中立、视口钉底、绘制走同步帧，已并入上文机制描述。

**同批追加（2026-12-06，用户截图验收反馈）**：

- **工具实时计时**：`DockStatus.tool_started`（Instant）由 `set_tool` 在 ToolUse 落值，状态行的工具段走秒（`Tool 4: `bash` · 2.4s`，一分钟内显到十分位，之后并入 `fmt_elapsed`），150ms tick 逐帧重染；`set_phase` 清表——计时只属于工具段。结果行的最终时长照旧。操作者原话是「放在 tool 4 同一行，实时计时」：dock 面上工具行即状态行，达成；plain 面保持起始行+完成时长（scrollback 行不可原地重绘）。
- **日志路由**：`init_logging` 的 writer 换成 `dock::LogWriter`（MakeWriter）——活 dock 在场时 WARN/ERROR 经 `print_above` 进历史区（行缓冲拼装 fmt 的分段写），不再以 stderr 直写光标处（实测一例 `repair_tool_pairing` WARN 落在转录中间、写穿 dock）。无 dock 时保持 stderr。陷阱记录：`resume()` 曾持 dock 锁调 `tracing::warn!`，LogWriter 再入同一非重入锁即死锁——守卫先 drop 再告警，锁内不得日志（同会话状态锁的绊线教训同源）。
- **诊断提示**：dock 建立失败回落 plain 时打一行 `· dock unavailable this turn; plain renderer`——静默回落从外面读起来就是「dock 坏了」。用户截图实为 **plain 渲染路径**（thinking 原文直印、`· tool N` 转录行、无 dock 帧），即旧二进制或回落态，非 dock 行为。

**同批第三段（2026-12-06，markdown 渲染完备，用户点名标题）**：

- **标题阶梯（文档式，去 `#` 标记）**：H1 加粗+下划线、H2 坐色条 `▌ ` 后加粗、H3 加粗、H4+ 加粗斜体，全走 heading 色。参照系：codex 保留 `#` 标记仅分级样式（源忠实派），glow/mdcat 一派去标记走文档观感——对话流里源标记是噪音，采后者。两投影（project_ansi / RtProjector）同改，`write_styled` 的 KI-006 标题角色升级为带层级参数；`glyphs::HEADING_BAR` 入中央注册表。
- **任务列表**：`[x]`→`✔ `（success 色）、`[ ]`→`◌ `（muted 色），替换原裸文本 `[x]`。
- **删除线**：`ENABLE_STRIKETHROUGH` 开启，`Node::StrikeStart/End` 两节点；ANSI 侧 SGR 9/29 开合（与行内样式自然复合），ratatui 侧 strike_depth + CROSSED_OUT 修饰符复合。
- **嵌套列表**：bullet 分级 `• `/`◦ `/`▪ `（一级保留 `glyphs::BULLET`）。
- **测试**：4 个旧锚点更新（syntax subset/heading layout/ratatui heading/heading role）+ 新增阶梯用例与批序用例；cli 432 全绿，全门过。
- **主题根因补记**：用户报「Dracula 配色没显示」的根因是 `~/.heartflow/theme.toml` 不存在（内置 Dracula 预设靠 `palette = "dracula"` 选中），已代写该文件；截图的橙色是默认黑泽明家族，非缺陷。
- **第二轮真机反馈两修（同日）**：① `***粗斜体***` 不生效——`write_styled`/`text_style` 的互斥阶梯让 strong 分支吞掉 emphasis，改为 strong+emphasis 同真时复合 BOLD|ITALIC（strong 色），两投影同步；② 行内代码带字面反引号——`` ` `` 标记去除，只留 inline_code 色（与编辑器观感一致，源码里标记仍在）。`ColorTheme`（render.rs）补 `success()` 访问器供任务勾选着色。回归用例：复合断言（ANSI + ratatui 修饰符）+ 无反引号断言。


## 40. 提示词与记忆架构复盘：检索打分、压缩占位交付、记忆晋升路径（2026-12-06 复盘入档，2026-12-07 行号复核，未落地）

**方法**：以一次真实任务（请求原话「来个md示范」）的实际注入与续接行为为样本，逐条回到代码定位机制。只写能定位到行号的部分，无法确认的实现标注为推断。

**一句话结论**：检索层用子串打分撑上下文预算，压缩层声称逐字保留却只给占位，记忆层有四本账但没有任何晋升路径。结构（单一出口、分级注入、todo 投影、权限隔离）是成立的；问题集中在打分规则、摘要交付、跨层仲裁三处实现细节。

### 40.1 实测：一个 3 词请求如何拖进 6 KB 契约（已逐行复核）

请求原话「来个md示范」，实际注入的工作区约束是 `AGENTS.md:73-267`——「接口面」整节（约 200 行 CLI/REPL/ACP/权限公共契约；73 行是 `## 接口面` 标题，268 行是下一节 `## 上下文注入纪律`，2026-12-07 复核）。

机制可以完整还原：

1. `context_budget.rs:174`（`request_tokens`）把连续 ASCII 字母数字串当 token，**长度下限是 2**（`ascii.len() >= 2`）；CJK 按字符两两成二元组。
2. 「来个md示范」切出三个 token：`来个`、`md`、`示范`（控制流逐步核对：来/个入 cjk 缓冲，遇非 CJK 的 `m` 时缓冲满 2 先吐 `来个`；`md` 攒满 2 在遇 `示` 时吐出；末尾吐 `示范`）。
3. `md` 在「接口面」正文命中（`.md` 文档引用、`llms-full.txt`、路径等），`occurrences`（`context_budget.rs:216`）把单 token 计数封顶 4，该节拿 4 分。
4. `match_sections`（`context_budget.rs:249`）只要求正分，标题命中 ×3、正文命中 ×1，取前 3 节（`MAX_ON_DEMAND_SECTIONS = 3`、`MAX_ON_DEMAND_BYTES = 6_144`，`context_budget.rs:352/354`），命中即注入整节正文，不做段落级裁剪。

结果：一个两字符的通用后缀 `md` 把一整节公共接口契约拉进上下文。这不是语义相关，是子串撞车。更糟的是它带方向性误导——模型会以为自己正在改动公共契约，从而做出不必要的文档同步动作。

### 40.2 问题一：检索打分（P0）

**证据**：`context_budget.rs:174`（token 规则）、`:216`（子串计数）、`:249`（打分与配额）、`:352/354`（节数与字节上限）。

**机制缺陷**：

- 最低 2 字符且无停用词表。`md`、`go`、`ai`、`ui`、`db`、`sh` 这类高频短串天然是噪声源。
- 子串匹配不做词边界。`md` 会命中 `cmd`、`md5`、`markdown`；`go` 会命中 `cargo`、`algorithm`。
- 命中粒度是整节。标题命中权重 3、正文命中权重 1，但没有「只注入索引行、不注入正文」的中间档。
- 分数是绝对量，没有归一化。一个 3000 字的节里出现 4 次短 token，与一个 80 字的节里出现 4 次长 token，得分相同。

**设计方向（草案，待裁决）**：

- D40.1 停用词表与下限：ASCII 最短长度提到 3，另配小停用词表（`md/go/ai/ui/db/sh/js/ts` 等）；CJK 二元组保留但可配停用二元组（「可以」「这个」类）。表编译进二进制，零依赖。
- D40.2 词边界：ASCII token 匹配要求命中位置前后是非字母数字字符（`find` 命中后查邻字符），杜绝 `cmd/md5/markdown` 型撞车。
- D40.3 中间档：标题命中（权重 3 的那类）改为「只注入该节的索引行（路径+行号区间+gist）+ 显式 read_file 契约」，正文命中才注入整节——复用 §27 T1 索引行格式，零新机制。
- D40.4 归一化：分数除以节的体量（如 `score / max(1, section_bytes / 1024)` 的命中密度），长节不再靠体量攒分。
- D40.5 验收：构造对抗样本集（「来个md示范」类两字符通用后缀请求 ×N），断言不再整节注入接口面；对题请求（「改权限策略」「步数预算怎么配」）仍命中对应节。全部离线纯函数可测。

### 40.3 问题二：压缩占位交付（复盘点名，本节仅锚点级展开）

**已核实锚点**：`conversation.rs:699` 的回放占位文案 `"[{tool_name} result omitted from replay: {total} chars; re-run the tool or read the file if it is still needed]"`（`build_replay_messages`，verbatim tail 之外的 tool_result 正文折占位；:646-647 图像附件折成只报 KB 的文本占位）；`prompt.rs:928` 对模型的全部解释只有一句 "recent and pinned messages survive verbatim"。

**缺口**：占位文案让模型「重跑工具」，但被压掉的历史其实已经可回溯——§18 S1 的 `session_read(source = "archive")` 就是读源。占位文案与压缩摘要末尾都没有指向它。这正是 §18 S1 落地记录里预留的 **§19 P3（压缩摘要末尾的指针文案）**：「它的承诺现在有了兑现对象」。升级时先落 §19 P3（小改动：占位文案与压缩摘要各加一句指向 session_read），再做复盘者点名的更大命题——「声称」与「交付」的契约对齐（prompt.rs:928 的措辞是否如实描述折叠行为，待深研）。

### 40.4 问题三：记忆层四本账、无晋升路径（复盘点名，账本对位是推断）

**已核实锚点**：`prompt.rs:638` `load_memory` 只读用户层与项目层 MEMORY.md 两层（公平夹紧后注入）；Session.turn_summaries 快照账本恢复时注入 ≤5 条且永不写 MEMORY.md（§26 P2 纪律）；`memory_history` 审计表只记 agent 经 memory_* 工具的已批准写入（§33 P1）；todo 账本随快照走、每回合投影（§26 P1）。

**推断（标注：四本账的具体所指按上述代码锚点对位，与复盘者原意可能有出入）**：四本账——①用户层 MEMORY.md ②项目层 MEMORY.md ③turn_summaries 摘要账本 ④memory_history 审计账——互不晋升：摘要账本按纪律永不进 MEMORY.md；审计账只防错不提炼；没有「同一坑在跨会话反复出现 → 建议晋升为持久记忆」的**通用**机制。**2026-12-08 表述更正**：「无晋升路径」不成立——plan 复盘收尾的 `record_pitfalls`（slash.rs:1999）已经是一条自动晋升特例：任务失败且被跳过（SKIPPED 标记）即静默写入用户层 MEMORY.md，`remember_note`（slash.rs:1959）行级去重。准确的说法是**没有通用管线**：这条特例埋在 plan 收尾里、静默写不过审批（与 §33「模型提议+用户批准」纪律有张力）、且不覆盖其余信号。**升级前置撤销**：三处争议语义（账本定义/晋升判据/落层规则）已改判为配置与单点纯函数，默认关闭，不再等对齐——设计见下方 P2 后半设计改判段。

### 40.5 分相

- **P0（小批可落）**：D40.1 停用词/下限 + D40.2 词边界 + D40.4 归一化——全部在 `context_budget.rs`，纯函数，离线测试可覆盖，注意 T1 索引行与 `hf capabilities` 契约不受影响。
- **P1**：D40.3 标题命中改索引行注入（动 build_turn_context 的 T3 投影，须回归 §27 的 6KB/回合预算语义）。
- **P2**：§19 P3 占位指针文案（问题二的第一步，已落地）；问题三的记忆晋升管线——设计改判为默认关闭的可配置骨架（见 40.4 末与 P2 后半设计改判段），骨架排期待裁。

**P0 落地（2026-12-08）**

- **D40.1**：`MIN_ASCII_TOKEN = 3`（md/go/ai/ui/db/sh 全是两字符，长度线一次杀完）+ `ASCII_STOPWORDS` 12 个纯功能词 + `CJK_STOP_BIGRAMS` 18 个通用二元组（怎么/什么/这个/如何 等）。跨词跨接的二元组（个怎/么弄）不被停用表处理——那是二元组切分的固有噪声，交给密度守卫。
- **D40.2**：`occurrences` ASCII 分支加词边界——命中位置的邻字符须非 `[a-zA-Z0-9]`；`_ - . /` 计为边界（`step-budget` 含 `budget` 成立，`mode` 里的 `mod`、`provider` 里的 `ide` 不成立）。
- **D40.4**：`DENSITY_SCALE = 4096`，存活线≈每 4KB 一次直接命中。**校准教训**：首版取 1024，真仓复现探针立刻抓到回摆——本仓对题请求「回合步数预算怎么配置」的对题正文（[turn] max_iterations 段）恰在约 13KB 的「接口面」大节里，raw ~11 在 1024 下被饿死（对题节不命中比杂散节误命中更糟）。4096 的判据集：约 13KB 的接口面节 raw 11 → score 3 存活；8KB 节单次杂散提及 → 0 淘汰。
- **验证**：真仓 AGENTS.md 探针（临时集成测试，跑后即删）——「来个md示范」0 hits（改动前 `md` 封顶 4 分直接命中接口面整节 6KB）；同一对题请求命中 3 节含接口面。**同一个大节，无关请求不进、对题请求进，即 §40.1 的目标形态**。单元测试 5 个新增（复现/停用词表/词边界/密度饿死/密度排序），runtime 367、cli 433 全绿；fmt、clippy(-D warnings)、panic 预算（debt=0）全过。

**P1 落地（2026-12-08，同日第二段）**

- **D40.3**：`ContextHit.title_only`（正文零命中、得分纯来自标题的节）在 `render_hits` 降级为索引行——路径、行号区间、gist 加显式 read_file 契约，与 T1 渐进披露同构；正文命中的节保持整节注入，6KB/回合预算语义不变。
- **暗账修正（D40.3 落地时暴露）**：`title_only` 最初结构上不可达——`split_sections` 切出的 body **包含标题行本身**，标题命中必然同时是正文命中；即标题 token 一直被二次计分，×3 权重实为 ×4。修正为正文计分跳过标题行（content = body 去掉首行），标题权重回到设计值。第一个 P1 单测跑挂即暴露，测试先行在此兑现。
- **文档注释事故修复（同批顺带）**：P0 提交里 `DENSITY_SCALE` 的文档注释被多次编辑弄成重复两遍、`match_sections` 旧文档错挂到常量上——「同文件批量编辑会静默丢改动」的本仓教训在自己身上再犯一次，本次修复。
- **验证**：context_budget 15 测试全绿（P1 新增 2：标题撞车降级渲染索引行并拒绝注入标题行正文 / 正文命中保持整节）；真仓探针复跑——P0 形态不变（「来个md示范」0 hits）、对题命中不变（3 节含接口面）。真实文件目前所有 `##` 标题词都在正文复现，title_only 暂无天然触发点，它是防「标题撞车」的安全网。runtime 369、cli 433；fmt、clippy(-D warnings)、panic 预算（debt=0）全过。

**P2 落地（2026-12-08，前半）**

§19 P3 占位指针交付完毕：压缩续接消息在有实际丢弃时末尾追加 session_read archive 指针；tool_result 与图像两个回放占位把 recall 路径（session_read）排在重跑/重附之前；测试断言三处跟进，压缩「后变小」不变量的退化夹具同步放大（见 §19 末 P3 落地记录）。后半的设计改判见下段。

**P2 后半设计改判（2026-12-08）：记忆晋升管线——争议语义全部配置化，「对齐前置」撤销**

复盘者问「可以灵活调整吗」，答案是可以：把三处争议语义从设计承诺降为配置项与单点纯函数，特性默认关闭，骨架即可排期。这是灵活性的根——**默认关闭意味着任何争议都不生效，错了的代价是零**。

- **命名改判**：不叫「四本账晋升」（账本对位是 40.4 标注的推断），叫**记忆晋升管线**：信号源 → 聚合去重 → 候选 → 提议面 → 批准写入 → 落层。管线只认信号源接口，账本是信号源实现之一——复盘者心里的账本若与对位不同，增删信号源即可，管线零改动。
- **信号源首批三个，全是纯函数、全部来自既有账本**：`summary_repeats`（turn_summaries 跨回合重复条目，聚合复用 store/search.rs `memory_candidates` 的 FTS5 trigram 相似度——§33 P1 现成）、`read_ledger_hot`（ReadLedger `times` 超阈值的文件——「该项目动手前先读 X」是可晋升知识的典型形状）、`plan_pitfalls`（收编既有 `record_pitfalls` 特例）。新信号源不改管线。
- **配置面**：`[memory.promotion]` 表（两层覆盖 + 热重载走既有管线）：`enabled` 默认 **false**（发版零行为变化）、`min_repeats` 默认 3、`window_turns` 默认 20、`per_turn_proposals` 默认 1（沿 §27 P3 封顶纪律）、`mode` 默认 `notice`。
- **提议面两档（mode 可配，第二个灵活点）**：`notice` = 回合末可选提醒组新增一个源（§27 P3 的封顶/冷却机制直接复用），文案给候选加「/remember 或让我 memory_append 落住它」，操作者完全掌控；`agent` = 候选作为 reminder 注入，agent 自行发起 memory_append。两档都不自动写盘，写路径永远过既有审批（§33 Prompt 门 / 操作者 /remember）。
- **落层判据单点**：`decide_layer(candidate) -> User|Project` 纯函数，默认规则（仓库路径/构建命令/项目约定 → project；操作者偏好/环境/跨项目习惯 → user）可争议没关系——一个函数，错了改一个函数，且写入过批准，人随时纠正。
- **审计闭环**：晋升写入走 memory_append → memory_history 审计表（§33 P1 现成），提议→批准→落盘全程可回放，未来调阈值拿审计数据回放评估——调参本身可验证。
- **不变量红线**：§26 摘要账本仍永不直接写 MEMORY（管线只读）；§33 模型提议+用户批准不破；§27 封顶与沉默默认不破。唯一既有例外是 `record_pitfalls` 的静默写——收编进管线时顺带过审批面（或至少进配置开关），特例转正。
- **成本**：骨架 ≈ 配置表 + 三个纯函数源 + 一个提醒接入点 + 落层函数，约 300–400 行 + 测试，一个小批次；默认关，无需陪测即可安全发版。排期待裁。

**P2 后半骨架落地（2026-12-12）**

按设计改判段全量兑现，实测 320 行生产码 + 11 单测（cli 10 + provider 1）：

- **配置面**：`[memory.promotion]` 表五键（enabled/min_repeats/window_turns/per_turn_proposals/mode）全部 Option 纪律，两层逐字段覆盖，坏值 warn+skip，0 视为未设（沿 `[turn]` 先例），`to_toml_string` 导出。provider `MemoryPromotionConfig`。
- **信号源三纯函数**（crates/cli/src/promotion.rs）：`plan_pitfalls`（SKIPPED 过滤，与 record_pitfalls 同判据）；`read_ledger_hot`（输入为数据非账本，纯函数可测）；`summary_repeats`（复用 store `memory_candidates` FTS5 trigram 相似度，**查询先过 runtime 新导出的 `query_keywords`**——落地即踩坑：不滤停用词时「the/why/does」这类 OR 词把所有目标连成一簇，§40 P0 的停用词表正是为此而生，导出复用而非重写第二份漂移副本）。
- **候选形状**：`PromotionCandidate{source,text,key}`——key 与重复计数解耦（3x→4x 不重扰），pitfall key=原文、hot-file key=路径、repeat key=目标小写。
- **落层单点**：`decide_layer` 纯函数（路径分隔符/12 个构建命令标记/12 个源码扩展名 → project，否则 user），文档注释明示「默认规则可争议=改一个函数」。
- **提议面**：`render_proposals` 两档（notice 指向 /remember + 标注落层；agent 指示 memory_append——Prompt 门仍在，写入永不绕审批）；接入 turn.rs `optional_reminders` 第四源（最低优先级，deferred→recent→drift→promotion），§27 封顶 2 条在外层继续兜底；冷却账本 `SessionState.promotion_proposed`。
- **特例转正**：slash.rs 两处 plan/spec 收尾改 `route_pitfalls(state, cwd, &memory)`——enabled 时挂 `SessionState.promotion_pending` 由下回合提醒消费，关闭时保留原静默写（默认行为逐字节不变）。
- **基建**：`ReadLedger` 变 `Arc` 共享（SessionState 持有，executor 构造时 clone——**运行时重建不丢重读历史**；构造函数签名加 `reads` 入参而非内部锁，因为 main.rs 在 `ConversationRuntime::new` 参数位内联 `lock_state`，guard 临时活到整条语句结束，内部再锁会撞 debug 重入绊线，KI-014 同款）；`ReadLedger::hot_entries(threshold)` 按路径求和取热。runtime `context_budget::query_keywords` 新导出。
- **测试**：config 解析/合并/导出/坏值（provider 1）；pitfall 过滤/聚簇一次性/退化阈值/窗口排除/热文件形状/落层规则/聚合封顶与冷却/两档渲染/关→静默与开→一次性/pitfall 路由与消费（cli 10）。测试纪律自查：初稿让测试改写真实 `~/.heartflow/config.toml`——立即返工为 `_with_settings` 注入式内核 + settings_for 薄壳，测试零文件触碰；窗口测试初稿的 18 条「噪声」彼此全同自己构成合法聚簇，改为只断言旧聚簇是否被窗口排除。
- 全仓测试绿，fmt/clippy(-D warnings)/panic 预算（debt=0 justified=7）全过。诚实边界：CJK 目标在 trigram 索引下聚簇弱（二字组低于 trigram 下限），是索引固有限制，已在 promotion.rs 文档注释里写明不掩饰；journal 尚未成为信号源（§41 后续）；`memory_read`（§18 B3）不在本批。

### 40.6 来源

复盘者提交的复盘文档（2026-12-06，本节 40.1/40.2 正文为其结论的逐字保留，行号按 2026-12-07 HEAD 复核并修正）；`crates/runtime/src/context_budget.rs`、`crates/runtime/src/prompt.rs`、`crates/runtime/src/conversation.rs`、根 `AGENTS.md` 当前行号；§18 S1 / §19 / §26 / §27 / §33 既有裁决（见本文件对应节）。

## 41. 工程日志内置化（workbuddy 范式）与 2026-12 agent 能力全景：hf 特色功能目录（2026-12-08 调研批次，只记录不执行）

**缘起**：用户点名借鉴 workbuddy——把遇到的坑、用户需求偏好、工程日志内化成日期格式 md，落在工作目录 `.heartflow/` 下；并要求全面调研现阶段各家 agent 的特色能力，盘点 hf 还有哪些功能可开发，面向未来提供接口或自研特色以突出能力与独特性。同日确认「灵活调整＝参数可调」：本节全部设计一律表驱动参数化，默认关闭。

### 41.1 工程日志（journal）：范式实证与 hf 设计

**一手范式（本机 `.workbuddy/memory/` 实读，2026-09 起累积 14 个月）**：`YYYY-MM-DD.md` 日结文件（16–64KB/日）+ 一份策展 `MEMORY.md`。日志的分节形状：分主题小节（`## 标题`）承载调研/落地/复盘；**踩坑条目带修法与「下轮别再漏判这点」**；**认知修正**（推翻旧判断注明日期与依据）；门禁数字实录；诚实边界（未 commit/未做/为何不做）；用户指令原文引用。策展层是长期约定（推送铁律、构建坑、已否决勿翻案、工程决策）。这套文件就是此前多个 hf 批次的一手证据来源（§39 的 dock 返工记录、ratatui-textarea 迁移的 DataCursor 坑都在里面）——范式已被实战验证。

**第三方验证（2026-12-08 检索）**：社区以 skill 形式做同一件事——Claude Code 的 Work Log skill（时间戳任务与文件变更日志）、`agent-dev-journal`（per-project Journal.md + 决策日志 + 转录）、doug.sh《Give Your Coding Agent a Journal》（markdown 日志是 harness 最简有效的记忆形态）、Reddit 实践（每会话写 DECISIONS.md 换多日任务连续性）、Tisty（号称捡起工作比重读全文件省 99% token）。**结论：需求已被社区验证，但无一家主流 agent 内置**——都以插件/skill 外挂，不能接触回合摘要、预算事件、权限拒绝这些内部信号源。内置化是 hf 的真实差异点。

**hf 设计（全部参数化，`[journal]` 表，两层覆盖 + 热重载走既有管线）**：

- 落盘：`<workdir>/.heartflow/journal/YYYY-MM-DD.md`，追加式，只增不改（同 §19 归档纪律）。`journal.enabled` 默认 **false**；`journal.dir` 可调；`journal.max_bytes_per_day` 默认 65536。
- 信号源（`journal.sections` 逐段开关）：①回合摘要——turn boundary 把 TurnSummary brief 压成一条 bullet（目标/改动/命令/未完成/下一步，§26 P2 现成）；②坑——budget stop（KI-015 的 TurnStop）、权限 Catastrophic 拒绝、工具错误簇熔断、wrap-up 触发、压缩事件（含 dropped 规模）；③用户偏好——steer 修正、队列改派、权限拒绝后的用户选择、/remember 原文、/mode //effort 切换（行为信号，非猜测）；④会话事件——start/exit（cwd、provider/model、session id，跨会话当日连续性的锚点）。所有写入 best-effort（同 remember_note 纪律：日志失败绝不影响回合）。
- 消费面三向：①**人**：git 可提交（`.heartflow/` 在 gitignore，journal 可选择性 un-ignore——用户裁决）、人类可读的日结工程志；②**agent 自己**：新会话读当日日志（read_file 即可）获得跨会话当日连续性——session recall（§18）跨会话、journal 跨会话且按日结构化；③**晋升管线**（§40 P2 后半）：journal 是晋升信号源与人类审计面——`summary_repeats` 直接扫 journal 文件，重复出现的坑经批准晋升 MEMORY.md。write–maintain–retrieve 生命周期（2026 memory 产品共识）就此闭环：write=journal+memory_append、maintain=审计+去重+晋升、retrieve=MEMORY 注入+session_read+journal 检索。
- **注入纪律（红线）**：日志默认**不注入**回合上下文（`journal.inject_today_head` 默认 false——日志是给人/git/检索的，不是给模型灌的；开了也只注当日尾部 N 条，走 T3 预算）。与 §26「摘要账本不写 MEMORY」同构：journal 不冒充记忆，晋升才进 MEMORY。
- **独特性论证**：对 §18 session recall 的差异——recall 面向 agent 取回原文转录，journal 面向人 + agent 的**日结蒸馏面**；对 Cursor memories/Windsurf/Devin knowledge 的差异——那些是黑盒抽取，hf 是明文日期文件（可 git、可 diff、可手编、可被 FTS5 检索——`hf search`/session_search 扩一个面即可搜日志）；对 mem0/letta 的差异——零依赖无向量库，纯 markdown，本地优先。

### 41.2 2026-12 agent 能力全景 × hf 现状（对标扫描）

外部事实（2026-12-08 检索 + §37 既有扫描）：Claude Code 12-07 加 Remote Control、`/sandbox` 内置沙箱、hooks 扩到约 30 个生命周期事件（被企业用作 agent governance）、Agent SDK 嵌套子代理 + SessionStore + fail-closed hooks；Codex 12 月预览加 memory 与 future work scheduling（叠加既有 cloud tasks 与 best-of-N）；A2A 1.0 稳定规范（2026-03，150 组织，入 Agentic AI 基金会）与 MCP（10k+ servers）并称企业 agent 栈；Windsurf 并入 Cognition 成 Devin Desktop（整合潮）。memory 产品共识：mem0（事实抽取）/letta（自编辑运行时）/Zep/cognee，竞争在 write–maintain–retrieve 生命周期。

| 能力域 | 各家 | hf 现状 | 判决 |
|---|---|---|---|
| 上下文分级注入 | 无一家做节级按需注入（全量或黑盒压缩） | §27 已落地，实测 -84% | **hf 领先**，叙事点 |
| 会话回溯（含压缩归档） | Claude Code SessionStore/Cursor transcripts 内部面 | §18 S1 工具化 + §19 归档 | **hf 领先**（agent 可自检索） |
| 步数预算与收尾 | 各家有上限无预警+无工具收尾 | KI-015 四件 | **hf 领先**（细节见 §40 前批次） |
| 工程日志 | 社区 skill 外挂 | 本节设计（41.1） | **内置化机会** |
| hooks 生命周期 | Claude Code ~30 事件，企业 governance 用 | 无 | **缺口，A级候选**（见 41.3） |
| 记忆晋升 | Cursor memories/Devin knowledge 黑盒抽取 | §40 管线已设计默认关 | 已设计，骨架待裁 |
| 子代理编排 | Claude Code subagents/嵌套、Codex 并行 | §30 已定案未落 | 补强项（B 级） |
| best-of-N | Codex gpt-5-codex 显式特性 | plan 任务环有重试/换策略/升级，无并行择优 | **A级候选**（任务环天然衔接） |
| 沙箱 | Claude Code /sandbox、Codex 容器 | §37 已调研（MXC/AppContainer 判据） | B 级（判据现成） |
| A2A 出站 | A2A 1.0，150 组织 | hf acp 是入站（被客户端驱动） | B 级未来接口 |
| cloud tasks | Codex Cloud | 本地优先定位 | **不做**（违背定位） |
| 插件市场 | Claude Code plugins | 生态规模不足 | 观察 |

### 41.3 hf 功能目录（按独特性×契合度×成本分级）

**A 级（独特性强、契合现有架构、小批可落，全部参数化默认关）**：

1. **工程日志内置化**（41.1 设计）——「agent 的工程日志」无一家内置；hf 的集成深度（回合摘要/预算事件/权限拒绝为源、FTS5 检索、晋升管线联动）是外挂 skill 做不到的。首发差异化叙事：「hf 会写工程日志」。
2. **hooks 生命周期面**：事件少而精（turn_start/turn_end/tool_pre/tool_post/permission_denied/budget_stop/compact/session_start/session_end，八个够用一年），JSON 上下文喂外部命令；与 journal **共用同一事件源**（一次埋点两个消费者——journal 是 hooks 的内置订阅者）。企业 governance 是 Claude Code 验证过的真实需求，Windows 本地 agent 里无人做。
3. **best-of-N 任务档**：plan.rs 任务环升级——同一任务 N 个新鲜上下文并行尝试（§30 spawn 面的基础设施可复用）+ 既有确定性 verify 择优；预算参数 `[plan] best_of_n` 默认 1（=现状）。Codex 验证了需求，hf 的 verify 已是择优判据，差并行与裁决。
4. **记忆晋升管线骨架**（§40 P2 后半已设计）：`[memory.promotion]` 全参数表，默认关。

**B 级（能力补强，中批）**：5. 子代理编排（§30 定案：btw 侧聊/spawn/best-of-N 的并行底座）；6. A2A 出站 adapter（hf acp 已是 ACP 入站；A2A 出站让 150 组织生态的编排器可调度 hf——未来接口，等生态信号再动）；7. checkpoint 时间线 UI（基建已有，缺浏览/对比面）；8. 沙箱（§37 判据：MXC → AppContainer → Kilo 实操）。

**A 级 #2 hooks 生命周期面落地（2026-12-13）**

骨架全量兑现，约 300 行生产码 + 11 单测（hooks.rs 9 + executor 接线 1 + 权限不变量 1）+ provider 配置 1：

- **配置面**：`[[hooks]]` 数组表逐条规则（event/command/match/timeout_ms），两层**拼接**合并（不去重——同文规则=两次触发是操作者自己写的），坏条目整条跳过 warn（未知名/空命令/非表项），timeout 0 视为未设，导出面回写 `[[hooks]]`。provider `HooksConfig`/`HookRule`，`HOOK_EVENTS` 九枚常量。
- **信任分层按来源固定（§44 P1 兑现）**：配置文件安装=installed，sink 两档——observe（全事件）+ deny（仅 `tool_pre`，exit code 2 拒绝，stderr 截 500 字符作 tool_result 错误回给模型）；规则不可自声明更高信任；会话内临时层（self-authored）与变更 sink（改入参）不做。**fail-open 纪律**：spawn 失败/超时/非 deny 非零退出一律 tracing warn 继续——hook 是顾问不是权威，权限策略输入永不包含 hooks（main.rs 不变量测试钉 policy 决策表 + tool_exec executor 级 deny 接线测试双钉）。
- **执行器**：spawn 经 runtime 新导出的 `resolve_shell`（与 bash 工具同一 HEARTFLOW_SHELL 语义，不重推第二份）；stdin 喂 JSON payload；stderr 线程排水防管道死锁；`try_wait` 50ms 轮询到 deadline 后 kill；payload 序列化超 56KB 丢 `tool_input` 字段。
- **埋点七处**：`tool_pre`/`tool_post` 在 `AgentToolExecutor::execute`（门禁先于一切分发，native 与 MCP 同盖；bus 在 build_runtime_with_mcp 构造，runtime 重建自动刷新，**全宿主生效**含 ACP/prompt/jobs）；`turn_start`/`turn_end`/`budget_stop` 在 `run_turn_interactive_in` **单一漏斗**（REPL/TUI/docked/piped 同覆盖，零签名变更）；`session_start`/`session_end` 在 REPL 启动行与 `exit_with_resume_hint`，与 journal 同埋点两消费者（journal 直写未重构——渐进，turn summary bullet 仍在 save 路径直写）。
- **诚实边界**：`permission_denied` 与 `compact` 留枚举不埋——策略与压缩都在 runtime 循环内，cli 无可见点（`AgentEvent` 无对应变体；策略是具体结构体非 trait，装饰器要动 runtime 面），后续单独小批；§41.3 原文「八个事件」列表实为九枚，按列表实现并在 HOOK_EVENTS 文档注明。
- **测试**：临时目录夹具真 spawn（Windows pwsh / unix sh 双形状）——payload stdin 到达、无匹配不 spawn、matcher 按工具名收窄、exit 2 deny 携 stderr、exit 1 fail-open、挂起钩 300ms 天花板被杀、200KB 输入丢字段不卡管道、空 bus 零成本；executor deny → ToolError 端到端。**测试教训**：临时目录名别拼线程名——`::` 是 Windows 路径非法字符（mkdir 必崩），用进程内计数器。
- 全仓门禁绿（fmt/clippy -D warnings/panic debt=0）；文档六面同步。

**C 级（不做/观察）**：cloud tasks（违背本地优先）、voice、插件市场（生态不足）、模型内嵌训练（轻量定位）。已领先点（对外叙事清单）：分级注入 -84%、agent 自检索会话回溯、步数预算收尾链、站点策略表、回合 dock、turn_usage 口径。

### 41.3+ 增补（2026-12-08 第二轮用户反馈，两项入目录）

- **UI 中文化（B 级，建议做、分层做）**：现状全部界面文案为英文（usage 行标签、dock 状态/提示行、notice、slash 输出）。**分层原则是设计核心**：模型面文本（系统提示词、工具描述、给模型看的错误文案）**保持英文不译**——模型对英文指令的遵循度更高，且译文会破坏 prompt cache 前缀稳定性；**UI chrome 可译**——高频面先行（usage 行段标签、dock 提示行/状态段、关键 notice），消息目录（一个 i18n 模块 + en/zh 两个内嵌表，零新依赖）+ `[ui] lang` 参数（默认 en，热重载切换）。成本估计：目录 ~100 条内 + 加载器 + 高频面替换，一个中批；插值用字段槽位避免逐条手拼。不做：会话内容/工具输出不译（那是模型产物）。
- **md 渲染段落间距参数**（同族观感项）：现状 ParagraphEnd 输出双换行（段间一空行，惯例正确但用户观感偏宽）。提 `[settings] md_spacing = normal（默认，现状）| compact`（段间单换行），ANSI 与 ratatui 两投影同改，真机验收观感后定默认值。
- **遥测 glyph 档（本批已落地）**：`[status] icons = true` 时 usage 行段标签换 glyph（↓/↑ 代 in/out、↻ 代 cache、Σ 代 session、进度条去 ctx 字样），同数字更省宽。默认关（字面标签）。背景图观感排查结论（2026-12-08）：hf 发 truecolor 不感知终端背景；截图中的可读性问题来自 WT 背景图亮区压低中亮度角色（金箔/雾灰）的对比度——属终端配置，建议调低 backgroundImageOpacity 或换暗图；「高对比主题预设（背景图友好）」记为 C 级候选。两项均参数化默认现状，零行为变化。

**骨架落地（2026-12-09，批次一：写入面 + 注入面，工作区已合理 commit）**

- **[journal] 配置表**（provider/config.rs JournalConfig）：enabled/dir/max_bytes_per_day/inject_today_head 四参数，Option 纪律同 [summary]，`hf config export config` 带出；**enabled 默认 false——发版零行为变化**。
- **写入面**（cli/src/journal.rs）：`# UTC 日期` 标题 + `- HH:MM:SS bullet` 追加式日结；回合摘要 bullet（goal≤80/changed 列表/next≤160，next 自带 KI-015 截停标记）经 **DiskSaver 拒点**（REPL/TUI 单一回合边界咽喉）写入，时间戳（AtomicU64）去重防重放；会话 start（model+cwd）与 exit（saved/failed）事件在 REPL 装配/exit_with_resume_hint 接线；单 UTC 日字节上限（默认 64KiB）超限跳过当日后续条目（文件永不截断）；全程 best-effort，写失败绝不影响回合。
- **注入面**：build_turn_context 增 journal_head 段——`inject_today_head = true` 时注入当日尾部 ≤8 条/1.5KB（默认 false，红线：日志不进上下文除非明确要求）。
- **测试**：6 个单测（建文件带标题/关开关与空文本不写/字节上限不截断文件/时间戳去重与旧记录拒绝/长字段截断/注入开与关），provider round-trip 测试同步；cli 442、provider 85 全绿；fmt/clippy/panic 预算全过。
- **两个自查抓出的 bug，教训入档**：①日期日历数学在 journal.rs 重新发明写错（mp 公式 (d+5)/153，产出 `2026-04-253.md`）——main.rs 已有正确的 civil_from_days，修复=删复制代码改调 `crate::current_date()`，**同一算法仓库里已有就复用，别抄写**；②注入尾判空写成 `used > out.len()`——used 是含已推入内容的运行总数，恒等 out.len()，比较恒假导致 tail 静默变 None——修复为 pushed 计数。两个都是探针（eprintln 进 today_tail）一次定位。
- **诚实边界**：只覆盖 REPL/TUI 宿主（DiskSaver 咽喉）+ REPL start/exit；ACP/prompt 宿主接线、坑/偏好信号源（权限拒绝、steer 修正）、FTS5 检索联动、晋升管线接 journal 为后续批次。

### 41.4 参数化纪律（本节总纲）

回应「灵活调整＝参数可调」：本节全部功能一律 `config.toml` 表驱动（`[journal]`/`[memory.promotion]`/`[hooks]`/`[plan] best_of_n`），两层覆盖 + 回合边界热重载走既有管线，**默认关闭 = 发版零行为变化 = 零陪测门槛**；争议语义永远是配置项或单点纯函数，不是设计承诺。§40 P2 后半（[memory.promotion]）与本节同纪律。

### 41.5 来源（2026-12-08 核实）

本机 `.workbuddy/memory/` 14 个月实读（范式一手）；检索：Claude Code changelog（Remote Control/Haiku 5.5，code.claude.com/docs/en/changelog）、sandbox（infralovers.com 2026-12-01）、hooks 与 30 事件（code.claude.com/docs/en/hooks、claudefa.st、Endor Labs governance）、Agent SDK（developersdigest.tech）、Codex memory + future work scheduling（community.openai.com）、cloud tasks/best-of-N（openai.com、learn.chatgpt.com）、Apps SDK/AgentKit（constellationr.com）、A2A 1.0 与 MCP 10k（credal.ai 转引）、journal 社区实践（mcpmarket.com/tools/skills/work-log、github.com/lmcjt37/agent-dev-journal、doug.sh/posts/give-your-coding-agent-a-journal、reddit r/ClaudeCode DECISIONS.md 实践、apps.microsoft.com Tisty）、memory 产品横评（cognee.ai、vectorize.io mem0-vs-letta、agently.dev）、格局（braintrust.dev、sitepoint.com、goremy.ai；Windsurf→Devin Desktop）。§37 既有扫描（sandbox/SDD/crawl/记忆对照）不重复。检索为搜索摘要级，未逐篇深读原文，行号级核实待立项批次。

## 42. 工作路径专注与隔离：约束发现的边界审计（2026-12-08 用户反馈实测，只记录不执行）

**用户反馈**：在启动文件夹里工作，agent 却开始读上层目录的内容，与下达的任务无关，污染上下文——「对工作路径的要求应该专注一点，是不是隔离没设计好」。本节实测定位四个泄漏面，设计全部参数化（`[workspace]` 表，默认行为零变化）。

### 42.1 现状审计（代码实证 + 探针实测，2026-12-08）

设计意图比直觉的好：AGENTS.md 祖先链发现**已有 git 根边界**——`ancestor_chain`（prompt.rs:398）自 cwd 向上遇到最近的 `.git` 即停并反转链，**无 .git 时截断为 cwd 单层**（不爬到文件系统根）。探针实测坐实两条正例：①`outer/repo/sub`（仓库根有 `.git`）只注入仓库根 AGENTS.md，仓库外的上层标记不进；②无仓库的 `plain/child` 只注入 child 本层，上层标记不进。

**实测坐实的三个泄漏面**：

- **G1 git 快照全域**：站在 `repo/sub/deep` 启动，system-prompt 里出现仓库根的无关脏文件名（探针：`unrelated-junk.txt` 在 `sub/deep` 视角的提示词中命中）。`git status` 是仓库全域口径，大仓/monorepo 里所有无关角落的脏文件都进上下文——与「读上层无关内容」的体感直接对应。
- **G2 意外巨型仓**：边界只在 `.git`，链长无上限。用户在家目录/Downloads 误 `git init` 是常见事故，此后该树下任何 cwd 的祖先链都是「家目录→cwd」全链，链上每层 AGENTS.md 全文注入（≤8KB 走全文）。monorepo 里这是特性，误初始化时是污染。
- **G3 读无边界 + 可观测性弱**：read/glob/grep 无工作区概念，`../` 自由读（只读工具恒 Allow）；配合 G1/G2 注入的上层内容，模型会顺藤摸瓜走进去。且 ≤8KB 的上层 AGENTS.md 走全文注入，注入了哪个文件、来自哪层，常规流程不可见（>8KB 的索引面有路径，小文件没有）。

**边界确认（不改）**：`.agent/rules`、skills、MEMORY 两层是 cwd + 用户主目录，用户全局注入是刻意设计，不属于「上层泄漏」。

### 42.2 设计定案（`[workspace]` 表，两层覆盖 + 热重载，默认零行为变化）

- `git_status_scope = repo`（默认，现状）| `cwd_subtree`：后者把快照改成 `git status -- <cwd 相对路径>`——站在深层只见本子树脏文件，monorepo 专注的根治。**P0 首选**：一个 flag、纯函数可测、收益直接对应本次反馈。
- `instruction_scope = git_root`（默认，现状）| `cwd` | `depth:N`：`cwd` 是最强专注档（只读本目录约束）；`depth:N` 封链长防意外巨型仓（N 默认不设）。
- `read_scope = unrestricted`（默认）| `workspace`：后者 read/glob/grep 限工作根，越界在受限权限模式转 Prompt。读默认放行是 Unix 惯例；专注是 opt-in，不是默认惩罚。
- **可观测性（与参数无关，直接做）**：启动行与 `/status` 列出「本会话注入的约束文件与来源层」（含 ≤8KB 全文注入的来源路径）；§27 的 ContextManifest 已有数据，缺的只是呈现。
- 一致性：工作根（workspace root）成为单一概念——config 项目层、`.heartflow/` journal（§41）、漂移清单（§26）、`read_scope` 的界，全部同义同一个发现函数，不再各说各话。

### 42.3 分相

P0 = `git_status_scope` + 可观测性（小批：一个 flag、一个呈现面，纯函数可测）。P1 = `instruction_scope` 两档。P2 = `read_scope`（动权限策略，须 invariant 测试钉「AGENTS.md 内容不进权限判定」不变量仍成立）。验收探针沿用本节三例（git 边界正例 ×2、全域脏文件反例 ×1）。

**P0 落地（2026-12-10，`git_status_scope` + `instruction_scope` 两档一并）**：

- runtime（prompt.rs）：`InstructionScope`（GitRoot 默认 / Cwd）与 `WorkspaceScopeParams{instruction, git_status_subtree}` 传参结构；`ProjectContext::discover_in` / `discover_with_git_in` / `discover_with_git_scoped` 三级委托；`discover_instruction_files_in(cwd, scope)` Cwd 档把祖先链截断为本层；`read_git_status(cwd, subtree_only)` subtree 时给 `git status --short` 追加 `-- .` pathspec。**漂移检测（workspace_context_inventory 的 git 哈希）刻意保持全域口径**——漂移检测要看见全仓变化，不是提示词投影。
- 加载链：`load_system_prompt` / `load_system_prompt_with_manifest` 加 `workspace` 尾参，cli 三调用点（`hf system-prompt` 两分支、`build_runtime_with_mcp`）经 `resolve_workspace_scope` 读合并后的 `[workspace]` 表映射传入。
- provider：`[workspace]` 表两字符串字段 `git_status_scope`（repo 默认 / cwd_subtree）与 `instruction_scope`（git_root 默认 / cwd），非法值 warn+skip，逐层合并，导出面回写；`depth:N` 与 `read_scope` 未做（原 P1 的一半与 P2）。
- 测试：runtime 两单测——`cwd_instruction_scope_reads_only_the_working_directory`（嵌套树外层 AGENTS.md 不进、默认口径仍进）、`cwd_subtree_git_status_hides_root_junk`（真仓 `-- .` pathspec 排除仓库根脏文件）。**夹具教训 ×2**：①无 `.git` 边界时祖先链刻意不逃逸 cwd，默认口径对照要在夹具里放 `.git`；②git 会把全 untracked 目录折叠成 `?? ./`，subtree 反差夹具要在子目录里放一个已提交文件防折叠，否则断言看不见单文件名。
- 门禁：全仓 1222 passed / 0 failed，fmt/clippy/panic（debt=0 justified=7）全绿。
- 余项：可观测性呈现（ContextManifest 已有数据，缺 `/status` 与启动行呈现，原 P0 后半）；`instruction_scope=depth:N`；`read_scope=workspace`（P2，动权限策略）；`[workspace]` 热重载（config 重建 runtime 已覆盖，无需专行）。

**可观测性呈现落地（2026-12-11，余项第一格）**：

- runtime（prompt.rs）：`WorkspaceContextBrief` + `InstructionFileBrief` + `InstructionProjection`（Inline / Index{sections}）与 `workspace_context_brief(cwd, home, workspace)`。与漂移清单（`workspace_context_inventory`）的关键分野：inventory 刻意走默认 GitRoot 全域口径喂漂移比对，cwd 档会话下会列出并未注入的祖先文件；brief 接收 `WorkspaceScopeParams`，投影的是**真正注入的**资产集（指令文件带来源路径与字节、rules 路径、skills 数、两层 memory 有无、git 快照有无与口径）。§42 G3 缺口（≤8KB 全文注入小文件无来源路径）由此补上。
- 防漂移：`render_instruction_files` 的投影判定抽出为共享 `classify_instruction_file`，渲染与 brief 同走一个分类器，呈现与注入永不分叉；`memory_present` 镜像 `load_memory` 的 trim-then-empty 语义。
- cli：`SessionState.workspace_brief`（Option，纯内存不入 snapshot，`context_inventory` 同先例），捕获点在 `build_runtime_with_mcp` 的 prompt 构建之后——同一时刻同一 scope，Err 静默降级 None，观测失败绝不阻断启动；REPL/TUI/`/clear`/`/model`/`/effort`/config 热重载全部 runtime 重建点自动刷新。两个呈现面共享 `workspace_brief_summary` / `workspace_brief_details`（main.rs，slash.rs 经 crate 根 glob 桥接）：**启动行**在 `print_repl_preamble` 之后打印（dock 建立前裸 println，preamble 同先例）；**`/status`** 在原状态行后接摘要 + 缩进明细（`print_mcp_status` 的「一行 summary + 缩进明细」同构，模块 `println!` 宏保 sink 路由）。摘要格式 `context injected: agents N · rules N · skills N · memory … · git repo|cwd-subtree|none`，`instruction=cwd` 标签仅非默认出现（dock「偏离默认才显示」惯例）。
- 测试：runtime 三单测（scope 截断、投影三态分类、rules/memory/git 报告含空白 memory 判无）+ cli 四单测（摘要段拼装、非默认标签与缺席态、路径相对/全路径与投影文案、home 缩写、human_bytes）。门禁 fmt/clippy/panic 全绿。
- 边界遵守：brief 纯观测，doc comment 写明永不进权限判定（§27 P4 不变量不受扰）；呈现不引用 depth:N / read_scope（未落地）；git 段只描述注入快照口径，与漂移检测全仓口径在文档里明确分账。
- 不做（本批边界）：漂移提示（drift note）上屏另行立项；TUI header 呈现留位（brief 已捕获随时可接）；`/context` 新命令留位（§27）。

### 42.4 来源

用户反馈（2026-12-08）；`crates/runtime/src/prompt.rs:398` ancestor_chain 与 `:417` discover_instruction_files 实读；探针三条（临时目录真机 `hf system-prompt --cwd`，跑后已删）。

## 43. ACP 更新计划、常用能力覆盖与 agent 特色化调研（2026-12-08 批次，计划定案；承接 §20 附录缺口矩阵）

### 43.0 权限补强小批（2026-12-10 用户真机反馈：「命令要确认多次」「完全允许的开关没有了」）

根因两处叠加：①`session/request_permission` 只发 AllowOnce/RejectOnce 两个选项——SDK 的 PermissionOptionKind 早有 AllowAlways/RejectAlways，「完全允许」按钮从未提供；②hf 侧零记忆，选了 Allow once 也不记，同类工具每回合重问。

落地：forward_outbound 发四选项（allow / allow_always / reject / reject_always）；PermissionMemory 按**工具 kind**（permission_kind_key 手写 snake_case 映射，防 SDK serde 改名悄悄遗忘所有已记忆选择）逐会话记 allow/reject 集合，命中直接裁决不再打扰客户端，对侧 remember 覆盖不累积；记忆活在本连接进程，重启清零无持久化（会话本就 per-connection）。会话模式选择器的 Full access（session/set_mode → set_runtime_mode_policy）与此互补：一个是弹窗级 always，一个是会话级全放。三单测钉住选项清单/按 kind 记忆与冲突覆盖/键与 wire 形状一致。Zed 真机抽验待用户：弹窗应出现「Allow always for this session」，选择后同类工具不再弹。

### 43.1 更新计划（四个批次，全部沿用 acp 内存线路 harness 验收 + Zed 真机抽验）

**批次 A（P0 小批）：available_commands_update（G-ACP3）——已落地（2026-12-09）**

- **SDK 升 5.7.0**（2026-12-07 发布）：5.6.1 无 `AvailableCommandsUpdate` 类型（schema 在独立 crate agent-client-protocol-schema，1.23.1 才入 `SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate)` 与 `AvailableCommand{name,description,input:Unstructured{hint}}`），升级即得，无新依赖。
- **白名单**（slash.rs `ACP_COMMANDS`，11 条）：/help /save /sessions /remember /search /checkpoints /compact /clear /summary /effort /web——无状态或磁盘态命令；**裁决差异两处**：/mode 不入列（客户端有原生 mode 选择器，`session/set_mode` 是它的通道），/jobs 不入列（ACP 宿主未装配 JobRegistry）；REPL 深状态命令（/plan /open /queue /restart 等）与 `!CMD` 不入列。
- **宣布**：session/new 响应后即发 `available_commands_update`（响应先行，公告随后——与 session/load 的「respond 后发回放」同形态）；参数提示 `Unstructured{hint: 命令名}`，描述取 editor::COMMANDS 单源。
- **分流**：`/` 前缀 prompt 在宿主分流到 `dispatch_acp_command`（slash.rs）——handler 的 println 输出经 slash.rs 的 thread_local **Capture** 转发为 reply chunk（复用 TUI 的 sink 基建，ACP 面零新机制）；白名单外命令如实回「needs the blocking REPL」。**命令永不转模型**；dispatch 不进 in_flight 槽（无可取消回合），会话当场归还。
- **AcpSession 增 `selection` 字段**：/clear 重建 runtime 与 /effort 的 env 模式判读需要它（此前 ACP 会话不保存 selection）。
- 验收：harness 新测试 `slash_prompt_dispatches_in_the_host_and_commands_are_announced`——session/new 后断言公告含 /remember /compact /save 且不含 /plan /open、参数提示存在；`/remember`（空参）断言 usage 行经 reply chunk 流出、回合 end_turn 且**不触模型**（无 provider 下完成回合即证明）；`/nope` 断言 honest note。cli 436 全绿；fmt/clippy(-D warnings)/panic 预算（debt=0）全过。Zed 面板命令菜单可见可执行待真机抽验。

**批次 B（P0 中批）：Session Config Options / model_config（G-ACP1+G-ACP2）**
- 前置裁决：SDK 5.6.1 的 Config Option 类型在 **v2 模块**（`SetSessionConfigOption`/`config_option_update`），hf 现 V1 API——先做 **v1/v2 并存评估**（SDK 已双轨），或按协议「过渡期两者可并存」以 v1 手拼 JSON 起步、SDK 大版本跟进。
- `session/new` 响应声明三组 configOptions：`model_config`（catalog 当前 provider 模型列表动态生成，catalog 即数据源）、`effort`（none~max）、`web`（on/off/local）。
- `SetSessionConfigOption` 处理：模型切换复用 `/model` 切换的 selection 变更路径（ACP 面裁决为**会话级临时**——不写 provider.toml/config.toml，避免被驱动会话污染持久配置；持久化仍走终端 `/model`）；effort/web 映射既有 SessionState 原子量，下回合生效。
- `session/set_mode` 保留并存（过渡期协议允许），标 deprecated 注释。
- 验收：harness 断言 configOptions 声明与 set 往返；Zed UI 出现选择器且切换后 usage 行模型段变化（真机抽验）。

**批次 B（P0 中批）：Config Options / model_config（G-ACP1+G-ACP2）——已落地（2026-12-09）**

- **前置评估结论**：SDK 5.7.0 的 **v1 面已全支持**——`session/set_config_option` 方法注册在 v1 requests（schema 1.23.1），`NewSessionResponse`/`LoadSessionResponse` 均带 `configOptions` 字段；无需 v2 迁移，开 `unstable_session_options` feature（纯编译门，空实现）即可。
- **声明三组选择器**（`session_config_options`）：`model_config` 类目 Model=模型下拉（catalog 当前 provider 模型列表动态生成，仅 Profile selection——env-anthropic 无目录无 effort 旋钮，只声明 web）；ThoughtLevel=effort 五档；web 三态（Other 类目）。current value 标当前值，客户端 UI 直接渲染。
- **应用**（`apply_config_option`）：model/effort 改会话 selection 并经 `rebuild_session_runtime` 重建会话 runtime（transcript 与 session id 保留——同 /clear 路径），**会话级永不持久化**（被驱动会话不污染 provider.toml/config.toml，持久化仍走终端 /model）；model 宽容语义同终端 /model（catalog 外 id 也接受）；effort 校验五档枚举；web 翻 tool_exec 原子量下回合生效。`session/set_mode` 保留并存（权限模式走既有通道）。
- **wire 契约**：响应即刷新——`SetSessionConfigOptionResponse` 携带全量刷新后的 configOptions，客户端 UI 原地更新；ValueId fallback 允许 value 为裸字符串 id。
- **测试**：harness `config_options_declared_and_applied_over_the_wire`——声明断言（三 id 齐）/set effort=max → /effort 命令回读 max（应用可见）/set model=deepseek-v4-pro ok/未知 configId 报 JSON-RPC 错；附带修复批次 A 测试漏读公告行的次序问题。cli 443 全绿；fmt/clippy/panic 预算全过。Zed/JetBrains UI 下拉真实渲染待真机抽验。

**批次 C（P1）：模式反向通知 + mcpServers + ask_user 三件（G-ACP4/5/9）**
- `current_mode_update`：hf 侧模式变化（含 set_mode 与内部变更）反向通知客户端。
- `mcpServers`（session/new 入参）：客户端声明的 MCP server 接进 McpToolset（与项目 config 合并去重，read_only 标记沿用；§27 deferred 机制天然承接超量）。
- **ask_user 经 ACP 面复活**（新发现缺口）：现状 ACP 宿主未装配 questioner，`ask_user` 直接报 "requires an interactive session"——用 ACP elicitation 机制把问题推给客户端 UI（SDK 已含 elicitation 通知类型），或退化为 request_permission 形态选项问询。
- 验收：harness 各一例 + Zed 真机抽验。

**批次 D（P2，随协议节奏）：HTTP transport + v2 迁移收尾（G-ACP7/2 尾）**
- 等 ACP v2 出草案稳定版与 SDK 双轨收敛后做；`hf acp --serve` 远程形态是 §30 多会话与 IM 桥（43.3）的物理前置。

### 43.2 ACP 常用能力覆盖矩阵（2026-12-08 对照，批次后打勾）

**批次 B 线面测试的 Linux 事故闭环（2026-12-13，三个 dependabot PR 连红根因）**

PR #33/#34/#35 的 CI 全部红在同一个断言：`config_options_declared_and_applied_over_the_wire` 的三选择器检查只拿到 `["web"]`（442 passed / 1 failed，三次独立复现）。依赖升级是无辜的——根因是批次 B 测试的非密封性：`resolve_selection(None, None)` 吃 ambient 配置，跑机无用户 config 时 selection 落 env-anthropic，而 `session_config_options` 对 env 只声明 web。2026-12-10 的占位密钥补丁只修了 spawn 半边（客户端构造），没修 selection 半边。dependabot PR 是套件在 Linux 上的唯一执行点（ci.yml 只挂 pull_request，main 零 CI），所以三周来只在 bot PR 上红。修复：harness 三个测试统一改 `seeded_profile_selection()`——Profile 钉编译内置 deepseek seed（`builtin_base_url`），`provider_by_host` 命中目录，三选择器任何机器确定性声明；本机 acp 9 测试全绿。附带修正：三个 PR 的依赖升级本身未被本批判定（jsonschema 0.65/windows-registry 0.101 待真实采纳时本地全量门禁验证后合入）。

| 能力 | 协议状态 | hf 现状 | 批次 |
|---|---|---|---|
| initialize（协议版本/能力声明） | v1 稳定 | ✅ loadSession+image+embedded_context | — |
| session/new、session/prompt | v1 稳定 | ✅ | — |
| **session/load（转录回放）** | v1 稳定 | ✅（比早期记录新） | — |
| session/cancel（在飞可达） | v1 稳定 | ✅（12-01 加固） | — |
| session/request_permission | v1 稳定 | ✅ | — |
| session/update：message/thought/tool_call+update/plan/notice 七变体 | v1 稳定 | ✅ | — |
| **available_commands_update** | v1 稳定 | ❌ | A |
| **config options / model_config** | v1 首选机制，model_config 已稳定 | ❌ | B |
| session/set_mode | v1（**已标废弃**） | ✅（并存过渡） | B 收尾 |
| current_mode_update | v1 | ❌ | C |
| mcpServers（session/new） | v1 | ❌（接受即弃） | C |
| elicitation（客户端 UI 问询） | v1（SDK 含类型） | ❌（ask_user 报错） | C |
| fs/terminal 客户端能力 | v1 可选 | 刻意不声明（自有工具面完整） | — |
| HTTP transport | v2 草案 | ❌ | D |
| session info / config_option_update | v2 | ❌ | D |

覆盖小结：v1 核心对话面（prompt/cancel/permission/load/七变体）已全覆盖；缺口集中在**配置与命令的客户端 UI 对接**（批次 A/B 补齐后，hf 在 IDE 里即「完整 agent」而非「阉割版终端」）与 v2 新面。

### 43.3 agent 特色化调研（结合各家：聊天/编码/IDE/云端四类）

**四类 agent 的特色能力谱系**（2026-12 调研，§37/§41 累积 + 本批检索）：

- **聊天 agent**（ChatGPT/Claude chat/Gemini app）：自动记忆提取与个性化（ChatGPT memory）、项目知识库（Claude Projects/GPTs）、canvas/artifacts 富交互、语音。
- **终端编码 agent**（Claude Code/Codex CLI/Gemini CLI/Aider）：skills、hooks（~30 生命周期事件）、subagents/嵌套、沙箱、best-of-N、git 纪律与 repo map、checkpoint。
- **IDE agent**（Cursor/Windsurf-Devin Desktop/Copilot/JetBrains ACP agents）：memories 黑盒抽取、background agents、tab 补全、diagnostics 联动。
- **云端自治 agent**（Devin/Codex Cloud/Antigravity）：knowledge/playbooks 沉淀、并行任务、事后 PR 流。

**hf 特色化方向（按「别人没有×契合现有架构」排序）**：

1. **工程日志**（§41.1 已设计）——四类里**无一家内置日结 md**；社区以 skill 外挂验证需求。hf 内置化 + FTS5 检索 + 晋升管线联动，是最强差异化叙事。
2. **会话回溯随 agent 走**（已落地）——`session_search/read` + 压缩归档，IDE 内置 agent 均无；ACP 面原样可用。
3. **记忆晋升管线**（§40 已设计，默认关）——letta 是 agent 自编辑，Cursor 是黑盒抽取；hf 的「管线提议 + 人类批准 + 审计可回放」是第三条路。
4. **IM 桥（新候选，聊天类借鉴；2026-12-08 生态复核后路径改判）**：Telegram/Slack 桥把 IM 消息变成 prompt 驱动 hf——「手机上下任务，回家看交付」。hf 已有的 queue/mission/schedule 基建就是为异步驱动设计的。**生态复核结论：无跨 IM 平台的标准协议**（各家 Bot API 各自为政），但**桥生态已成型且有桥直接说 ACP**——①OpenACP（自托管桥，把 agent 作为 **ACP subprocess** spawn，流式 tool_call 上聊天、审批走内联 Approve/Deny 按钮，支持 Telegram forum topics/Discord threads/Slack threads，registry 含 Claude Code/Gemini CLI/Codex/Copilot/goose/Junie 等）——**hf 已是 ACP server，核心面（流式 update/request_permission/prompt）全满足桥所需，理论上可被 OpenACP 直接驱动，自研 [bridge] host 降级为兜底**；②CLI 包装系桥（tunaPi、Chat Agent Bridge 等，包装 claude -p/codex exec 式 headless 一次性调用，会话连续性弱于 ACP 常驻）；③第一方先例：Anthropic 官方 Telegram 插件（pairing/allowlist/access 策略 `/telegram:access`）；④平台适配库（AI SDK Chat Platforms：Slack/Teams/Discord/Telegram/WhatsApp 适配器）与 AI gateway 模式（一 agent 多平台常驻）。**接入路径改判：先验证 OpenACP 对 hf 的兼容性**（registry 对本地自定义 agent 命令的支持待核；若桥依赖 ask_user 类能力则等批次 C elicitation），缺口再自研；参数化 `[bridge]` 表，默认关。「本地优先 + 完整工具面 + 会话持久」的 IM 驱动 agent 仍是空位。
5. **hooks 生命周期面**（§41 A 级已列）——Claude Code 验证的企业治理需求，Windows 本地 agent 空位；与 journal 共用事件源。
6. **best-of-N 任务档**（§41 A 级已列）——Codex 验证；plan 任务环 + 确定性 verify 天然衔接。
7. **不做**（沿既有裁决）：云端并行任务、语音、插件市场、tab 补全（编辑器职能）。

**特色化叙事一句话**：终端是全功能站，IDE 是无头引擎，IM 是遥控器——三个入口共享同一份记忆、会话、工具纪律；这份「三入口一本体」的完整性，现阶段没有第二家。

### 43.4 来源

SDK 5.6.1 本地源码实读（v2 模块 SetSessionConfigOption/ResumeSession、elicitation 通知类型）；agentclientprotocol.com（Session Config Options、Session Modes 废弃说明、model_config 稳定公告 2026-06-24、v2 草案）；Zed external agents 文档；JetBrains ACP 文档（Add Custom Agent 入口）；hf acp/mod.rs 实证（七变体、loadSession、ask_user 无 questioner）。检索为摘要级，行号级核实随批次落地。

## 44. IronClaw（nearai/ironclaw）深读：个人 AI 助手全景对标与 hf 借鉴判据（2026-12-10 批次，浅克隆源码实证，只记录不执行）

**缘起**：用户点名借鉴 Claude work / workbuddy / Qoder work / OpenClaw 一类的「个人助理/长任务」工作体设计，指定浅克隆 `nearai/ironclaw` 思考对 hf 的收益。IronClaw 与 OpenClaw 同属「IM 驱动的本地个人助理」赛道的 Rust 实现（NEAR AI 出品），且**恰好是 hf 的正面镜像**：它是「常驻服务 + 多通道 + 记忆中心」的个人助理，hf 是「项目工作区 + 编码工具纪律」的编码 agent——同栈同语言（Rust），同许可族（MIT OR Apache-2.0，hf 可自由借鉴设计；本批只取设计不取代码，不入 NOTICE）。

**克隆**：`archive/ironclaw`（浅克隆，b0b999d，v1.2.0，5011 文件，MIT OR Apache-2.0 © NEAR AI）。研究方法：README/Architecture + 按 crate 读 AGENTS.md/README（ironclaw_memory、ironclaw_hooks、ironclaw_safety、ironclaw_identity、memory-native 扩展包、channels 文档）。

### 44.1 项目画像：ironclaw 是什么

**定位**：「your secure personal AI assistant」——本地常驻服务 + WebUI + 多通道（REPL/HTTP webhook/WASM 通道 Telegram+Slack/Web 网关 SSE+WS）的个人助理。核心诉求四条：数据本地加密、无遥测、**自扩张能力**（agent 现场造 WASM 工具）、防注入纵深。架构：Channels → Agent Loop（意图路由）→ Scheduler（并行作业）+ Routines Engine（cron/事件/webhook）→ Orchestrator（Docker 沙箱容器，orchestrator/worker 分离 + per-job token）→ Tool Registry（内置/MCP/WASM）。

**工程规模与治理**：十个 crate 家族（app/contracts/domains/events/extensions/kernel/lanes/loop/product/substrates），35 个 CI job、11 个 workflow；治理密度是本仓所读项目里最高的——每 crate 一份 `AGENTS.md`（crate 本地规则，2026-08 从 CLAUDE.md 收编）+ README（family/layer、use-when/don't-use-when、依赖五件内五件外、invariants、测试命令）+ 复杂域另有 `CONTRACT.md`；`crates/AGENTS.md` 是家族路由图；`.claude/rules/*.md` 按主题路径作用域化（架构层矩阵/cargo features/数据库奇偶/错误处理/事件/生命周期/评审纪律/safety/测试分层/工具证据/类型落位）；**架构测试 crate**（`ironclaw_architecture_tests`）把 crate 依赖白名单写成必过测试（如 memory crate 只许依赖 host_api 与 prompt_envelope），违规即编译期测试失败；「cargo features 是最后手段」写进根规则并列四种准入形态。

### 44.2 四个最值得 hf 消化的设计

**1. 信任分层的 hooks 框架（ironclaw_hooks）——hf hooks 面（§41 A 级）的正确形状**
四类信任等级（builtin/trusted/installed/self-authored）由 hook 的**来源固定、hook 自己不可声明**；错误等级的实现「类型层面不可铸造」（sealed sinks：Privileged/Restricted 门与变更 sink、Observer 只观察 sink）；全部 loop 端口以装饰器中间件链包装（HookedLoop*Port），每次端口调用先过策略再达 runner；hook 代码本体跑 WASM 沙箱；谓词语言 + libsql/postgres 持久谓词后端。对照 §41 的「hooks 八事件」：**hf 应采信「信任等级按来源固定」这一核心判据**——内置钩（编译期）=trusted，用户安装=installed，会话内临时=self-authored，等级决定可用 sink（观察/变更/拦截）；事件名八枚不变。附带发现：**ironclaw 的记忆整理就是一条 after_turn hook**（assistant 装配 memory-curation hook）——与 hf「晋升管线走 hook 通道」的直觉同构，双向验证。
- hf 现状缺口：§41 列了「hooks 八事件」但未设计信任模型——ironclaw 证明「按来源固定等级 + 类型层封印」是这个领域的成熟解。

**2. provider 中立的记忆接缝（ironclaw_memory）——hf 记忆晋升的终局形态参考**
整个 crate 刻意是「家族最薄」：只有 `MemoryService` trait + `/memory` 路径语法（MemoryDocumentScope/Path/Context，**边界校验 fail-closed，无未检构造器**）+ **prompt 写安全词汇**（operation/source/severity/reason codes/policy trait/event sink——形状由契约定义、执行由 provider 负责）+ **共享一致性套件**（test_support：native 与 mem0 两个 provider 跑同一套 conformance 测试证明可互换）。依赖白名单由架构测试强制（「memory provider 只许 provider 包和 binary 点名」还有 shrink-only 残迹台账）。
- 对 hf：§40 晋升管线的 journal/晋升目标不需要换——但「prompt 写安全词汇」的形状（每次记忆写操作带 source/severity/reason code 并落审计）值得直接并入 hf 的 memory_append/replace 审计表语义；「一致性套件」思想适用于 hf 未来若做 journal 检索 provider 可互换。

**3. ironclaw_safety 的「模型视图脱敏」——hf redact.rs 的升级判据**
检测与**执行分离**（safety crate 只检测和脱敏，containment 是 kernel 职责）；`SafetyLayer` 组合 sanitizer+validator+policy+leak_detector 一次调用；两个 hf 没有的深招：①`redact_model_input_text` 能识别**偏移前缀字符转储**——shell 输出把凭据逐字符加空格重排以绕过模型边界的对抗手法，直接在模型视图打回 `[REDACTED_HOST_PATH]`；②`redact_model_input_url` 对 userinfo 与凭据查询参数做 URL 感知脱敏而 `data:` 图片载荷逐字节不动。
- 对 hf：hf 的 redact.rs 已有全量清洗（4 处 panic-ok），但「对抗性重排检测」与「URL 感知脱敏」是未覆盖面——列入 §44 P2 判据（先观测真实泄漏案例再立项，不预做）。

**4. governance 三件：路径作用域规则 + 架构测试 crate + shrink-only 残迹台账**
①`.claude/rules/*.md` 按主题作用域化且声明「canonical for its topic」——比 hf 单一大 AGENTS.md 更可维护，但 hf 的分级注入（§27）已达成同等效果（索引+按需全文），**方向验证而非追赶**；②**架构测试 crate** 把依赖边界写成编译期测试（违规即红）——hf 的「runtime 不引用协议类型」目前靠人守，可以加一个 architecture test 钉死（低成本高收益，列入 P1 判据）；③「残迹台账」（shrink-only ledger）——退役词汇的名字占用被测试钉死防复用，过于重型，hf 不需要。

### 44.3 对照表：ironclaw 能力 × hf 现状 × 判决

| 能力 | ironclaw | hf 现状 | 判决 |
|---|---|---|---|
| IM 通道 | WASM 通道 Telegram/Slack + webhook | 无（§43.3 IM 桥已论证 OpenACP 先行） | 验证既有路径；不自研 WASM 通道 |
| 常驻服务/WebUI | 后台服务 + SSE/WS 网关 | 终端优先，刻意不做 | 不做（违背定位） |
| 记忆 | MemoryService 接缝 + native/mem0 双 provider + 一致性套件 | MEMORY.md 注入 + FTS5 + 晋升管线（§40） | 借「写安全词汇」形状；接缝模式备而不用 |
| hooks | 信任分层（来源固定）+ 密封 sink + WASM hook 引擎 | 无 | **P1 借鉴**：信任等级按来源固定 |
| 工具沙箱 | WASM 容器 + capability 权限 + Docker orchestrator | 工具进程内执行 + 权限 Prompt | 观望（WASM 运行时重依赖；§37 沙箱判据另查） |
| 自扩张工具 | agent 现场造 WASM 工具入 registry | 无 | 观望（依赖 WASM 沙箱先行） |
| 凭据保护 | 加密凭据库 + host 边界注入 + 泄漏检测 | redact_for_save + 凭据来源只报不印 | P2 判据：对抗重排检测与 URL 脱敏 |
| 防注入 | 模式检测+消毒+策略执行 | §27 信任边界纪律（AGENTS 不进权限判定） | 部分对标；safety 深招 P2 |
| 后台自动化 | Routines（cron/事件/webhook）+ Heartbeat + 自修复 | /schedule + /jobs（内存） | 验证既有；持久 claim/lease 观望 |
| 意图路由 | Router 分类 command/query/task | 无显式路由（用户显式指令） | 不做（hf 哲学：不做隐式意图猜测） |
| 治理 | 路径规则+架构测试 crate+残迹台账 | 单 AGENTS.md + 分级注入 | **P1 借鉴架构测试**；残迹台账不做 |

### 44.4 判决汇总与分相

- **P1 判据（小批可落）**：①hooks 设计采纳「信任等级按来源固定+类型层封印 sink」为核心判据（§41 hooks 面动工时执行）；②architecture boundary test——把「runtime 不得引用协议类型」「memory provider 只许指定 crate 点名」这类既有纪律写成编译期测试（新 crate `ironclaw` 无关，hf 侧 tests/architecture.rs 即可）。
- **P2 判据（观测后立项）**：③safety 的对抗重排检测与 URL 脱敏（redact.rs 升级，等真实泄漏案例）；④journal 写安全词汇（operation/source/severity 进审计表）随晋升管线批次。
- **不做**：WebUI/常驻服务/云端编排/WASM 沙箱/自扩张工具（均违背本地优先轻量定位，ironclaw 是重服务形态，hf 是单二进制工作区 agent——**互为镜像，不必互抄**）。
- **来源（2026-12-10 核实）**：`archive/ironclaw`（浅克隆 b0b999d，v1.2.0）；README（Philosophy/Features/Architecture 节）；crates/{domains/ironclaw_memory,loop/ironclaw_hooks,substrates/ironclaw_safety,domains/ironclaw_identity,extensions/packages/memory-native}/README.md 与 AGENTS.md；kernel/ironclaw_processes/README.md；docs/channels/overview.mdx。许可证 MIT OR Apache-2.0——**本批只取设计判据不取代码，不入 NOTICE**；未来若移植具体实现须按根 NOTICE 纪律补双许可声明。

### 45. 架构升级调研：记忆 / 上下文 / 安全 / 思考智能与内存换性能（2026-12-10 批次，调研入档，未落地）

> 四轴并行网络调研（学术 + 大厂工程 + 开源实现）+ 本仓代码现状勘察（crates/tools/src/memory.rs、crates/store/src/{search,model}.rs、crates/runtime/src/{context_budget,prompt,command_risk,compact,session}.rs、crates/cli/src/{permissions,tool_exec}.rs）。总判据：单二进制、不训练、FTS5 先行不引向量库、倾向用内存换性能与能力。全链路结论先立此存照：①注入防御的学界共识是「清洗/检测不可靠，落点在系统层策略」（共享表征模型内完美防御不可达，arXiv 2606.27567）——为既有「系统保证优先」路线背书；②KV 缓存命中是 harness 最大的隐性成本杠杆（cache read ≈ 0.1x 基价，DeepSeek 命中省 90%）；③无界循环占 agent 失败的 69%（arXiv 2607.01641），熔断是性价比最高的安全件。

#### 45.1 记忆升级（现状：MEMORY.md 三区 block + FTS5 trigram 相似候选 + 四操作 + SQLite 审计表；缺口：全文注入、无衰减、无链接、无时间维度、晋升管线只有设计）

| # | 方向 | 依据 | 机制与判据 | 复杂度 |
|---|---|---|---|---|
| A1 | 记忆条目化 top-K 注入 + CoALA 四类标注 | CoALA (arXiv 2309.02427) | 注入面从「三区全文」改为检索 top-K 条目；每条 bullet 带 working/episodic/semantic/procedural 标注分区检索，治理检索噪声 | ~100 行 |
| A2 | 双时态字段 | Zep/Graphiti (arXiv 2501.13956) | 每条记忆带 t_valid/t_invalid（事实有效期）与 t_recorded（摄入时间）双时间戳；新事实与旧事实矛盾时置 invalid 保留演化史而非删除；落 SQLite 审计表同构 | ~100 行 |
| A3 | 时间衰减 + 命中计数 | OBLIVION/FADEMEM (arXiv 2604.00131) | 检索得分乘 e^(-λt)，λ≈0.001（半衰期约 29 天）；命中一次计数+1 并刷新衰减基准——衰减作用于得分不物理删除 | ~80 行 |
| A4 | 经验记忆复用（Reflexion/CLIN） | CLIN (arXiv 2310.10134) | 「任务→教训→可行做法」文本化情景记忆，成功后写入、关键词检索注入；CLIN 因果抽象文本胜 Reflexion 23 分；与 §41 journal 坑/偏好信号源、§40 晋升管线三线合流 | ~200 行 |
| A5 | sleep-time compute（空闲期整理） | Letta (letta.com/blog/sleep-time-compute) | 空闲期后台批整理：去重、矛盾合并、抽象提炼、预计算关联；与 §44 ironclaw memory-curation hook 同构——走 hooks 通道实现 | ~150 行 |
| A6 | A-MEM 链接演化 | A-MEM (arXiv 2502.12110) | 新记忆生成描述/关键词后自动链接历史相似条目（FTS5 召回 + LLM 判断），触发旧条目上下文改写；写后异步 | ~250 行 |
| A7 | PPR 共现图重排 | HippoRAG 2 (arXiv 2502.14802) | FTS5 种子 → 内存邻接表 Personalized PageRank 扩散重排，多跳联想检索；PPR Rust 自写百行级 | ~400 行 |
| A8 | HNSW 兜底 | usearch / hnsw_rs (crates.io) | 仅当记忆条目 >1 万或语义改述召回成为实测瓶颈才引入（768 维 1 万条约 30MB RSS）；纯 Rust 免 Python | ~150 行 |

#### 45.2 上下文管理与清理（现状：T0-T3 分级注入 + hash 去重 + 块级选块 + 压缩滞回闸 + 静态前缀边界；缺口：tool result 不清除、压缩调用非缓存安全、打分无时间维度、FTS5 临时表每次重建）

| # | 方向 | 依据 | 机制与判据 | 复杂度 |
|---|---|---|---|---|
| B1 | tool result microcompact 清除 | Claude Code context editing (platform.claude.com/docs/en/build-with-claude/context-editing) | **已存在（2026-12-10 复核改判）**：`build_replay_messages` 已将 verbatim 尾之外的工具结果与陈旧图像折为占位符并保留 tool_use 配对（conversation.rs），与 microcompact 同构；缺的只是压缩 fork 的缓存安全（B2） | — |
| B2 | 缓存安全压缩 fork | Claude Code prompt caching (claude.com/blog/lessons-from-building-claude-code-prompt-caching-is-everything) | 压缩请求与父对话完全同前缀、末尾追加压缩指令——只有新增 token 付费，压缩调用不再全价 | 低 |
| B3 | 前缀稳定性审计 | StreamingLLM attention sink (arXiv 2309.17453) | 分层纪律：静态系统提示+工具 → 项目上下文 → 会话 → 消息；时间戳/易变内容绝不进前缀；会话内永不增删工具（deferred 桩代替移除）；状态更新走 system-reminder 消息 | 低 |
| B4 | 选块打分加时间衰减 + 命中计数 | context rot (research.trychroma.com/context-rot) | context rot 实证：18 模型远未满窗召回即不可靠；打分函数加 e^(-λt) 与 read_ledger 命中计数（A3 同构） | 低 |
| B5 | SQLite mmap 常驻替代临时表 | Tantivy mmap 实证 (braintrust.dev/blog/nitro) | memory_candidates 每次建内存 trigram 临时表改为 WAL + PRAGMA mmap_size 常驻——热数据 OS page cache 驻留，免每次建表 IO | 低-中 |
| B6 | LLM-as-judge 压缩门禁 | K-Precision 度量 (ACM 3805696.3846019) | 压缩前后「可答性」抽检：压缩率单指标误导，三维评估（困惑度/忠实度/下游任务）中最经济的是同模型一句追问门禁 | 中 |
| B7 | context folding | AgentFold (arXiv 2510.11967) | 最近笔记之前的历史替换为「任务+笔记」、其后工具输出原样保留——比全量压缩保真、比保留全部省 token；压缩算法的另一档位 | 中 |
| B8 | 重排器 | ll-core 先例 (docs.rs/crate/ll-core) | bge-reranker ONNX 内嵌数百 MB 违背单二进制——观望；ll-core 内嵌 ms-marco-MiniLM 是可行先例，待 B4/B7 落地后实测召回不足再评 | 观望 |
| B9 | GraphRAG | 成本账 (arXiv 2506.05690) | 索引 token 5.8 倍、构建 40 倍耗时、收益集中多跳与全局问题——单二进制 CLI 不做 | 不做 |

#### 45.3 安全防护与错误避免（现状：权限模式 + 命令风险四级 + redact + git 快照 + 文件锁；缺口：无循环熔断、无自动快照触发、无污点传播、Windows 无进程级沙箱、错误响应不分型）

| # | 方向 | 依据 | 机制与判据 | 复杂度 |
|---|---|---|---|---|
| C1 | doom loop 熔断 | 循环失败实证 (arXiv 2607.01641) | **已存在（2026-12-10 复核改判）**：`stop.rs` StopPolicy 双臂（同指纹连击 3 次 + 滑窗 10 内重复 4 次，batch 哈希 name+input）+ S6 全错批次保险丝（conversation.rs）——与论文对策同型，指纹管重复、64 步预算管总量 | — |
| C2 | 错误分级重试表 | agentguard 分类 (pypi.org/project/agentguard-llm) | **已存在（2026-12-10 复核改判）**：`classify_stream_error` 按状态码分级（401/403→Auth、408/409/425/429/5xx→Transport、404/413/422→Other 不重试）+ 回合内 transport 线性退避重试（MAX_TRANSPORT_RETRIES）+ autopilot 429 不入 blocked streak；余项=503 换路（provider 降级切换）未做，P2 观测 | — |
| C3 | 预工具自动 git 快照 | Codex hooks 模式 (codex.danielvaughan.com/2026/04/25/...) | **已存在（2026-12-10 复核改判）**：§6 checkpoints——写类工具前自动 shadow-git 快照（main.rs 私有仓 per project），`/checkpoints` 列出 | — |
| C4 | .git 与自身配置只读不变式 | Codex 跨平台不变式 | .git 恒只读、环境变量脱敏剥离 token 类、symlink 先解析防逃逸——写成架构测试钉死 | 低 |
| C5 | 不可信内容统一包装 + 污点最小子集 | Spotlighting (arXiv 2403.14720) + CaMeL (arXiv 2503.18813) | 网页/文件外部内容统一 delimiting 包装并挂污点标记；污点值禁入命令参数与网络请求参数（CaMeL IFC 的最小可落子集）；注意 ADI 攻击证明纯文本标签可伪造——污点绑定必须在 harness 内部结构而非提示词文本 | 中 |
| C6 | 工具调用结构化日志 + 回放 | 事故后分析地基 | 每次工具调用（tool/args/结果摘要/耗时）落结构化日志，与 §41 journal 埋点、§18 回溯共用——事故复盘从「猜」变「查」 | 低 |
| C7 | Windows 受限令牌沙箱 | Codex Windows DACL (codex.danielvaughan.com/2026/05/03/...) | CreateRestrictedToken（deny-only SID、剥离特权）+ 工作区 DACL + Job Object 父亡清理；注意 Codex 实际用受限令牌而非 AppContainer——安装期需特权是落地门槛，P2 观测后立项 | 中 |
| C8 | 威胁建模 checklist | MAESTRO × OWASP AST10 (owasp.org/www-project-agentic-skills-top-10/) | MAESTRO 七层威胁→控制矩阵作安全评审 checklist；hf 侧重 Layer 3 框架与记忆层 | 文档件 |
| C9 | 检测器路线 | Gemini 防御经验 (arXiv 2505.14534) | 注入检测器 FPR 偏高只能作信号不作门禁；InjecGuard 类触发词偏置误杀近随机——不立项，C5 系统层路线为准 | 不做 |

#### 45.4 思考智能与性能（现状：effort 三档 + 64 步预算 + plan/todo 账本 + steer 队列；缺口：无 verifier、无 best-of-N、无 plan 复审、无预读缓存）

| # | 方向 | 依据 | 机制与判据 | 复杂度 |
|---|---|---|---|---|
| D1 | 终态机器 verifier + 失败才 best-of-N | MAV (arXiv 2502.20379) | 编译通过/测试/exit code 充当 verifier（不必是模型）；任务收尾机器校验不过才触发 2-3 分支局部回溯——终态 verifier 把误通过率 57%→21% | 低 |
| D2 | plan 同模型二次审 | plan 验证实证 (arXiv 2509.02761) | plan 档产出后同模型一句「找出该计划三个最可能失败点」复审再进执行；固定计划信息对高复杂任务 +7.2pp | 低 |
| D3 | 信息充分性追问 | SIM-RAG (arXiv 2505.02811) | 分析类任务交答案前自问「现有信息是否充分，缺什么」——一段提示词的契约升级（§35 P1 输出契约合流） | 低 |
| D4 | 难度自评驱动 effort | ASRR (arXiv 2505.15400) | 任务开头自评难度分档映射 effort 三档——logprobs 熵类方案（DEER/EAT）国产 API 不开放，用提示词自评替代 | 低 |
| D5 | 并行 subagent orchestrator-synthesizer | Anthropic 多代理系统 (anthropic.com/research/multi-agent-research-system) | 任务描述自包含、subagent 只回提炼结论、synthesizer 收敛；token 约 15 倍——仅高价值并行任务启用，与 §30 spawn 面合流 | 中 |
| D6 | 目录树快照 + rg 结果 LRU | Claude Code 预取模式 | mtime 失效的目录树快照常驻 + 搜索结果 LRU——交互延迟大头；配合 B5 mmap 常驻同一批做 | 低 |
| D7 | 预读/推测执行 | SpecBox (arXiv 2607.23933) | 回合开始预读 git status/manifest（无竞态窗口内并行）；MCP 工具列表预握手提前到会话建立时 | 低 |
| D8 | simhash 工具输出去重 | Manku 2007 经典 | 工具输出缓存近重复检测（汉明距离 ≤3），重复读同一文件近似内容不再二次全量注入——与 read_ledger 语义互补 | 中 |
| D9 | 启动纪律 | Codex Rust 冷启动 <200ms | 忌启动同步 spawn 子进程；MCP 连接已异步——保持并写进架构测试 | 纪律件 |

#### 45.5 判决汇总与分相

**复核改判（2026-12-10 落地批）**：P0 六件逐项对照源码后，C1/C2/C3/B1 四件确认**已存在**（45.3/45.2 各行标注）——初版调研的「缺口」判断系勘察深度不足，实作前逐行复核纠偏。真实缺口为 B2/B3/B4 三件，已于本批落地；A3 记忆衰减因注入面为全文直读（无打分位）移入 P1 与 A1 条目化合流（审计表 created_at 已备）。

- **P0 已落地（2026-12-10）**：B2 缓存安全压缩 fork（summarize_dropped_via_llm 重用父对话前缀——系统提示+回合段+工具集+回放投影全同、指令作末尾 user 消息，模型摘真对话含工具调用，且为紧随的主请求预热前缀）→ B3 前缀不变式测试（compaction_fork_reuses_the_main_request_prefix 钉住 fork 前缀==主请求前缀纪律）→ B4 T3 选节命中账本（match_sections_with_hits + SessionState.t3_section_hits 会话内存活，先验只强化已正相关节、每记录命中 +0.25 单位封顶 4 次）。
- **P1 第二轮（记忆与验证成型）**：A1 条目化注入 + CoALA 标注 + A3 时间衰减（同一批落地，打分位随条目化产生）→ A4 经验记忆库（与 §41 信号源合流）→ A2 双时态字段 → D1 终态 verifier → D2 plan 二次审 → B5 SQLite mmap + D6 快照/LRU → C4/C9 架构不变式测试 → C5 污点最小子集。
- **P2 观测后立项**：A5 sleep-time 整理（走 §44 P1 hooks 通道）→ B6 压缩门禁 → B7 folding → C6 结构化日志 → D5 并行 subagent → D8 simhash → C7 Windows 沙箱 → C2 余项 503 换路。
- **不做**：B9 GraphRAG、C9 注入检测器、训练类压缩方案（SAC/LongAttnComp）、AppContainer 优先路线。
- **三线合流注记**：A4 经验库 = §40 晋升管线 = §41 journal 信号源 = §44 ironclaw memory-curation hook——四份路线指向同一接缝，落地时一次设计四个消费面；B4 与 A3 是同一衰减/命中函数的两个调用点（B4 已落，A3 随 A1）；C6 与 §18 回溯、§41 埋点共用。

**来源（2026-12-10 网络核实，未克隆仓库）**：记忆轴 arXiv 2310.08560 (MemGPT) / 2504.19413 (mem0) / 2501.13956 (Zep) / 2405.14831 与 2502.14802 (HippoRAG 1/2) / 2502.12110 (A-MEM) / 2505.22101 (MemOS) / 2309.02427 (CoALA) / 2310.10134 (CLIN)；上下文轴 anthropic.com/engineering/effective-context-engineering-for-ai-agents / platform.claude.com/docs/en/build-with-claude/context-editing / claude.com/blog/lessons-from-building-claude-code-prompt-caching-is-everything / arXiv 2309.17453 (StreamingLLM) / 2510.11967 (AgentFold) / research.trychroma.com/context-rot / arXiv 2403.12968 (LLMLingua-2)；安全轴 arXiv 2503.18813 (CaMeL) / 2505.22852 / 2403.14720 (Spotlighting) / 2406.13352 (AgentDojo) / 2606.27567 (防御不可达) / 2607.01641 (循环失败) / 2505.14534 (Gemini 检测经验) / codex.danielvaughan.com 沙箱与回滚系列 / owasp.org AST10；思考轴 arXiv 2504.13828 (TTS 综述) / 2502.20379 (MAV) / 2509.02761 (plan 验证) / 2505.15400 (ASRR) / 2505.02811 (SIM-RAG) / anthropic.com/research/multi-agent-research-system / arXiv 2607.23933 (SpecBox) / 2607.03333 (SPORK)。许可证核实：本文档仅采设计判据与论文思想，未移植代码，不入 NOTICE。

## 45. FreeHand（微软极简 harness）与 REDox（CAPCOM token 数据引擎）深读：面向数据编程对 hf 数据存储的借鉴评估（2026-12-10 批次，浅克隆源码实证，只记录不执行）

**缘起**：用户点名克隆 microsoft/FreeHand 与 CAPCOM-TD-OSS/REDox，问它们对 hf 的**数据存储**、「组合大于继承」与**面向数据编程**有什么帮助、可否合理借鉴移植。两仓均已浅克隆入 `archive/`（FreeHand @ HEAD，MIT © Microsoft；REDox @ HEAD，Apache-2.0 © CAPCOM CO., LTD.）——只取设计判据不取代码，不入 NOTICE。

### 45.1 FreeHand（微软 AgentOpt 系列）：「把决定留给模型」的极简 harness 实证

**定位**：Python 极简编码 harness（PyPI `freehand-ai`，2026-12 开源 + arXiv 论文）。全系统提示词实测 **1159 字节**（约 200 词）：一句身份、一句循环描述、一个 bash 工具、一段「可编辑上下文」契约、一行回合遥测约定、一句结束条件——没了。基准五项三模型族上得分最高、成本最低（$3.41/task）、平均最快，胜过 Codex/Claude Code/Gemini CLI/OpenCode/Pi/DeepSeek Harness。**自带校准警告**：fuller harness 在弱模型下仍然更好——「把决定留给模型」只对能做好决定的 frontier 模型成立。

**机制核心（src/freehand/runtime/agent.py + prompt.md 实证）**：①**模型可编辑的 transcript 文件**——框架每回合把发送给模型的输入项写进 `transcript.json`，模型可以编辑它（删除/缩短/重组任何内容），改过的文件就是下一回合实际发送的内容（API 拒绝则回滚并显示错误）；②工具输出中段截断（tool_output_max_chars）；③`.state/` 存 transcript.last_good.json 与 last_error.txt（上一个好版本可回退）；④每回合框架追加一行遥测（回合号/上下文大小/tokens/成本/耗时）；⑤回复不带工具调用即结束任务。

**对 hf 的判定**：
- **已验证领先**：回合末遥测行（hf usage 行含 ctx/Σ/turn/ran，比 FreeHand 更全）；「回复不带工具即结束」（hf StopReason::end_turn 同语义）；快照时间旅行（hf checkpoints+archive 比 FreeHand 的 last_good.json 更完整）。这三项 hf 不需要动。
- **真正的新判据——模型可编辑上下文文件**：FreeHand 的核心赌注是把 transcript 的编辑权交给模型自己。hf 的对应面：MEMORY.md 模型可编辑（已有）但**与上下文分离**；journal（§41）由框架写、模型只读；transcript 完全框架管（§27 红线）。可借鉴的实验形态：journal 的 `inject_today_head` 之外加一个**模型可编辑的当日工作区文件**（如 `.heartflow/journal/today-notes.md`，模型可用 edit_file 改写自己的当日笔记，下一回合原样可见）——这与 §27「框架管注入」不冲突（注入的是模型自己写的笔记，不是框架拼接）。**判据为实验性 P2**：先在自身工作流试用（本 session 即可用 journal 手工模拟），有正收益再参数化。
- **基准方法论可借鉴**：FreeHand 的评测口径（五基准×三模型族，平均分/成本/归一化时间三指标）值得 hf 未来做 harness 对比时复用；其「weaker models 下传统 harness 更好」的校准结论直接支持 hf 对国内模型的保守姿态。
- **明确不借**：无沙箱裸奔（hf 有权限门禁与 §37 判据）；桌面/WebUI 形态。

### 45.2 REDox（CAPCOM REX 技术）：token DOM/IR 数据引擎对 hf 数据存储的评估

**定位**：.NET 的高性能结构化数据引擎（NuGet CAPCOM.REDox，Apache-2.0）。核心：把 JSON/JSON5/CBOR/MessagePack/TOML/XML/HTML/CSV/INI 解析为**紧凑定长 token 数组 + 结构索引**（`DToken` 为打包 64 位值：类型高位 + 载荷；`MakeJump` 令牌做开闭链接与 `$id/$ref` 乱序绑定），同一 IR 供读取/原地编辑/格式转换/序列化/自动并行反序列化共用。基准宣称对 System.Text.Json 顺序反序列化最高 ~1.8×、并行 ~2.8×、序列化 ~1.6×，分配显著更低（canada.json 2.56MB vs 8.53MB）。

**「组合大于继承」的具体形状**：`DataConverter<T>` 面向抽象 `DataReader`/`DataWriter` 而非具体格式——每个格式是一个 converter 组合件而不是序列化基类的子类；兼容层（System.Text.Json/Newtonsoft/DataContractJson）也作为组合件挂在同一 IR 上。这正是 hf 已有设计的同构验证：hf 的 provider 抽象（`ProviderSelection`→方言 adapter）、`TurnSaver` trait + `DiskSaver`、`ToolExecutor` trait、Sink Plain/Dock、`MemoryService` 式接缝（§44 ironclaw 同判据）——**hf 的组合纪律与 REDox 同构，无需改造**。

**对 hf 数据存储的逐面评估（诚实判定）**：
- **会话快照**：hf 每回合原子重写全量 JSON（simd-json）。token DOM 的「解析一次多读者复用」在 hf 的写主导负载上收益有限——真正的热点已由 `.jsonl` 追加段解决（保存点之后的消息只追加不重写）。**判定：不移植**；但 REDox 的「定长 token 支持随机访问与并行反解析」思想为未来「快照局部读」保留判据。
- **journal/transcript 追加段**：已是 append-only jsonl——与 REDox 的 token 流同构方向一致，无需改。
- **trivia/格式保全**：REDox 的注释保全编辑对 hf 的 MEMORY.md（人手编辑+模型编辑混合面）有微弱相关性——hf 用 markdown 纯文本追加已天然保全。判定：已有。
- **SQLite 镜像**：FTS5 已提供检索面；token IR 不改变镜像逻辑。判定：不动。
- **多格式转换**：hf 无多格式需求（JSON 单一权威）。REDox 的价值在「同一 IR 多格式」，hf 单格式不适用。

**总判定**：两仓对 hf 的**数据存储本体均无可移植增量**——hf 的追加段+原子快照+FTS5 镜像架构在其负载规模下已是合理解；REDox 的价值是**思想对照**（扁平 IR+跳跃链接+结构索引的读写分离、组合件式格式转换器）与「组合大于继承」的再验证（hf 已在同构纪律上）。FreeHand 的价值在 **harness 哲学校准**（极简派证据 + 弱模型校准警告）与一个实验性新判据（模型可编辑当日笔记，P2）。

### 45.3 来源（2026-12-10 核实）

`archive/FreeHand`（浅克隆 @ HEAD，MIT © Microsoft；src/freehand/prompt.md 全文实测 1159 字节；runtime/agent.py transcript 机制；README 基准声明与 AgentOpt 系列）；`archive/REDox`（浅克隆 @ HEAD，Apache-2.0 © CAPCOM CO., LTD.；README 架构与基准声明；src/REDox/DToken.cs/DTokenType.cs/DDocument.Enumerator.cs token/jump 结构实读）。检索为源码直读，无行号漂移风险；两仓均只取思想判据。

## 47. Luban（focus-creative-games）深读：配置管线与 AI Native 打包对 hf 的借鉴评估（2026-12-10 批次，浅克隆源码实证，只记录不执行）

**缘起**：用户接续 §45 的提问方向，点名研究 focus-creative-games/luban（国内主流游戏配置管线，MIT © Code Philosophy Technology Ltd.，v5.x）。浅克隆入 `archive/luban`（931 文件，README/AGENTS/skills/源码直读）。

### 47.1 项目画像

luban 是**构建期的静态配置管线**：定义（XML `Defines`，程序维护 Schema）与数据（Excel/CSV/JSON/YAML/Lua，策划填写）分离 → `DefAssembly`（bean/enum/table，支持 OOP 继承与多态）→ 校验（ref 引用完整性 `int#ref=table`、range/path/size/set/regex/non-default，`--strict` 发布建议，Validator 插件化 `ValidatorAttribute`+`ValidatorManager`）→ 数据+代码双生成（binary/json/bson/lua/yaml 数据；c#/java/go/cpp/lua/python/ts/rust/php/erlang/godot 代码，生成物零反射抗混淆）。5.0 起转向 **AI Native**：六个官方 Agent Skills（luban-schema-design/add-table/excel-fill/generate-debug/runtime-load/validator——教 agent 安全地设计 schema/填表/调试生成/校验）、`-c schema-json` 机器可读 schema、`--errorFormat json` 结构化报错（Diagnostics：MessageCatalog+AgentResult）、`Luban.Agent` CLI、`Luban.Mcp` MCP server。测试用 golden 套件（tests/golden + `LUBAN_UPDATE_GOLDEN=1` 就地刷新）。

### 47.2 对 hf 的借鉴评估（数据存储 / 组合大于继承 / 面向数据编程）

- **定位对照（先说清不可移植的根因）**：luban 处理的是**构建期静态配置**——定义不变、数据人填、产物在构建时生成后只读；hf 的主体是**运行时动态状态**——会话快照/journal 每回合原子演进。luban 的「schema→校验→生成→只读分发」管线对运行时状态**没有移植面**（hf 无策划填表场景，会话状态不可能构建期生成）。真正可借鉴的是它的三个元模式，而非管线本体。
- **元模式一：AI Native 打包四件套（最值得抄的形状）**。luban 5.0 的 agent 友好化 = ①机器可读 schema（`-c schema-json`）②结构化报错（`--errorFormat json`，Diagnostics 三件套：MessageCatalog 统一错误码/AgentResult 机器可解析/LubanException 分层）③官方 Agent Skills 教 agent 安全操作（六个 SKILL.md 覆盖 schema 设计/加表/填表/调试生成/运行加载/校验器书写）④MCP server 把操作暴露给 IDE。对 hf 的映射：**hf 的配置面可以配齐同一套四件套**——`hf config schema`（config.toml/provider.toml 的机器可读 JSON Schema，声明字段/类型/默认/校验）+ 配置解析错误的 JSON 格式化（ConfigError 已有类型，缺结构化输出）+ 官方 skills 教 agent 安全编辑 config.toml/provider.toml/MEMORY.md（哪些键热重载、哪些永不持久化、provider.toml 的缓存价字段——正是 §41 journal 信号源与 §40 晋升管线需要的「安全编辑知识」）+ hf 已有 MCP client 与 ACP（缺的是把配置操作暴露为 MCP server 的选项，P2）。**判据：P1/P2**——skills 部分成本极低（纯 markdown，hf 已有 .agent/skills 注入机制，写三五个 SKILL.md 即可随仓库分发），schema 部分中批。
- **元模式二：golden 套件 + 就地刷新环境变量**。luban 的 `LUBAN_UPDATE_GOLDEN=1` 模式（改导出行为后一键刷新 golden，CI 对照）比 hf 现状（usage_line/markdown 测试逐字符串断言，改动后手工更新）更省事。hf 可给 usage_line/render_markdown/config export 这类「输出即契约」的测试加 `HF_UPDATE_GOLDEN=1` 就地刷新开关（P2 小判据，测试基建成本约几十行）。
- **元模式三：ref 完整性校验思想**。luban 的 `int#ref=table` 在生成期校验引用完整性。hf 的对应面是 provider.toml 的 model id 与 catalog、`#ref` 式的配置引用（如 provider.toml 的 model 必须在 models 列表）——hf 已在 resolve_spec 里做（catalog 未命中仍宽容应用）。判定：已有等价，无需改。
- **「定义与数据分离」的再验证**：hf 已把「目录（provider.toml，宇宙注册表）」与「活动配置（config.toml）」分离——与 luban 的「Schema（程序维护）与 Data（策划填写）」分离同构。判定：方向验证，无需改。
- **明确不借**：Excel/CSV 源格式、13 语言代码生成、本地化 L10N、游戏引擎适配、hybridclr 热更兼容——全部是游戏域特性。

### 47.3 来源（2026-12-10 核实）

`archive/luban`（浅克隆 @ HEAD，MIT © Code Philosophy Technology Ltd.，v5.x）；README（核心特性/AI Native 节）、src/Luban.Core 结构（Datas 十六种运行时值/Defs 定义族/Diagnostics 三件套/Validator 插件化）、ai/skills 六个 SKILL.md、src/Luban.Validator.Builtin 校验器集、golden 测试说明。许可证 MIT——只取元模式判据不取代码，不入 NOTICE。

## 48. 搜索工具实测复判与引擎面增强（2026-12-10 用户九次实测 + 四家调研，批次落地）

**用户实测结论**（9 次 web_search，fixture=Jai 时间线 / zig comptime / tokio cancel safety）：①ddg 每次都是 bot challenge（html.duckduckgo.com 直接拿 202 挑战页）——「并发多引擎」实际退化为 bing 单引擎；②出口 302 落 cn.bing.com，`setlang/cc/mkt` 未发、Accept-Language 独木难支，英文查询整个落进中文索引（ziglang.org/zh-CN、菜鸟、知乎、百度百科在前，官方英文文档在后）；③site:/引号短语被中文市场 bing 改写无视；④区分词失效（tokio cancel safety 查出日本男团百科）；⑤时效性为零（Jai 只捞到 2022 infoq.cn）。同时确认工具工程面扎实：engines/ranks、failed 透明、excluded 报告、KI-011 离题检测真触发且自陈、char_budget/truncated/nextOffset 分页、robots 与黑名单执行到位。**用户定位**：「粗筛线索可用，事实核验不行；事实用 web_fetch 打官方源或结构化 API——hn.algolia 一次请求拿到带日期分数的列表，质量远超搜索」。

**四家调研**：

- **searxng**（浅拉 bing.py/duckduckgo.py 引擎源）：bing 的 `mkt` 是官方文档点名的**主 locale 信号**（"Specifying the market helps Bing route the request"），`setlang`+`cc` 辅助，`cc=us/cn/ru` 不发（"bing just sends junk for these"）；**bing 的 HTML 端点没有服务端时间过滤**（"time-range results are not supported since they depend on JavaScript"）——freshness 在 bing 上无解是结构性的。ddg 的 2025 Q3/Q4 收紧后，过 bot 挑战的唯一现实路径是 curl_cffi 的 `impersonate=firefox` **TLS 指纹伪装**——reqwest（rustls）不可能通过；ddg 在 hf 的技术栈下是死引擎，留在清单里只为有代理出口的机器。
- **opencode**（archive 本地）：websearch 是**五家 API 型引擎插件**（Exa/Tavily/Firecrawl/Parallel/TinyFish，全部 API key）——现代 agent 的主流路线是「搜索即 API」，HTML 硬闯是下策。印证 hf 的结构化适配器方向（§28 P2）。
- **spider**（spider-rs，Rust 最快爬虫库）：并发抓取 + chrome 渲染 feature，loopback 10 万页 3.9s——未来若做 batch crawl 功能是现成依赖候选；对 web_search 无直接增益（agent 要的是「查询→结果」不是自建索引）。
- **stract**（StractOrg，Rust 全栈搜索引擎）：tinkerer 向完整搜索（爬虫+索引+排名）——思想对照，无移植增量。

**批次落地（2026-12-10）**：

1. **bing 国际化（G1 根治）**：`bing_locale(query)` 随查询脚本发三件套——Accept-Language + `mkt`（CJK→zh-CN，非 CJK→en-US）+ `setlang`；`cc` 按纪律不发。重定向落到 cn.bing.com 且查询非 CJK 时，**ensearch=1 重试一次**（cn.bing 自己的国际结果开关）。
2. **hn 引擎（G5 落点）**：`hn.algolia.com/api/v1/search`（tags=story），JSON 无标记无挑战；snippet 前置日期+分数+评论数（`2026-12-01 · 412 points · 180 comments`），Ask-HN 无 url 时回退 item 页（object_id 拼接）；无 title 或无 url 且无 object_id 的条目丢弃。别名 hackernews。
3. **freshness 参数（G5 补强）**：web_search 工具新增 `freshness`（day/week/month/year，enum）；SearchEngine trait 加 `freshness: Option<&str>` 形参，**支持服务端过滤的引擎才消费**——searxng 透传 `time_range`，hn 换算 numericFilters `created_at_i>` 下限，ddg/bing/arxiv/github/crossref/wayback/wikipedia 显式忽略（`_freshness`）；未知词在 web 层丢弃。聚合层（search/search_with/fan_out）全程透传不 rewriting 查询。
4. **工具描述路由教诲**：description 写明 hn/适配器是事实与时效的首选、HTML SERP 是粗筛、CN 出口的 bing 行为——模型第一次选工具就走对路。
5. 测试 ×5：bing_locale 脚本分流、freshness_window 四档+未知、hn 解析（日期/分数/评论/item 回退/两类丢弃）、hn 窗口算术、freshness 全链透传（Probe 引擎捕获两次调用）。tools 167 全绿。

**余项**：公共 SearXNG 实例多关 JSON（记忆：无 JSON）——searxng 引擎依赖自建/局域网实例；Brave API 引擎（免费 2000 q/月，opencode/goose 同款路线）待用户要 key 再立项；ddg 正式移除清单待用户裁决（冷却机制已兜底，留着无害）。
