# 原生工具与外部 CLI 感知

## 工具行为

- `apply_patch` 做跨多文件的事务式编辑。先全量校验，再写入。任一 `old_string` 缺失或有歧义，整批不落盘。
- `web_fetch` 带 SSRF 防护。只接受 http/https。拒绝内网、回环、云元数据地址，且重定向逐跳手动跟随，每一跳在发送前过站点策略、SSRF、robots 三道检查（内网跳转的请求永远不会发出）。HTML 抽取为 markdown，保留标题、列表、代码与链接结构。长页按块选择而非硬截断：块按空行与标题行切到 ≤1200 字符，`query` 给幸存块排序，截断报告带 `nextOffset`，再次抓取时传 `offset` 即可翻页；`query` 全程零命中会明说；缓存命中在正文前缀宣告 age，`refresh=true` 强制走线。2xx 但读不了正文时（JS 空壳、人机验证、登录墙、二进制、解码失败）报告带 `unreadable` 原因且不写缓存。站点策略表（知乎、微信公众号、小红书、微博、LinkedIn、抖音、头条）的页面直接拒绝并给换来源指引，`HEARTFLOW_WEB_BLOCKED_SITES` 可只增追加。非 UTF-8 页面按 Content-Type charset → BOM → `<meta charset>` → UTF-8 → 嗅探的顺序解码。
- `web_search` 是免 key 的多引擎检索。默认并行查 DuckDuckGo 与 Bing，按倒数排名融合（RRF，k=60）合并，每条结果带命中引擎集合与各引擎排名，多引擎共识的页面排在单引擎靠前结果之前。同一 URL 的跟踪参数（`utm_*`、`fbclid` 等）、锚点、尾斜杠、index 文件与 locale 前缀变体只出现一次；path 与 query 的大小写、http 与 https 保持区分。失败的引擎在 `failed` 里点名原因并进入冷却，不静默替换；答非所问的引擎（结果集含至多一半查询词项）在对题引擎在场时不进融合、进 `failed` 写明命中数，全部引擎离题时结果照给并在 note 置顶说明（不进冷却——离题不是拒绝）。站点策略表里的链接在融合前剔除并按条目计入 `excluded`，不要再抓。`char_budget`（默认 12000 字符）显式限制进上下文的体量，超出时从排名最低处截断并置 `truncated`。引擎清单由 `HEARTFLOW_SEARCH_ENGINES` 配置，可追加 `hn`（Hacker News 官方 API，结果自带日期与分数）、`searxng:<实例地址>`（实例须开放 JSON 输出）与结构化站点适配器（arxiv/github/crossref/wayback/wikipedia[:lang]）。`freshness` 参数（day/week/month/year）只对带服务端时间过滤的引擎生效（hn、searxng），HTML SERP 无视它。定位提醒：CN 出口下 HTML SERP 是粗筛不是事实源——事实核验与时效查询优先 hn/站点适配器或直接 web_fetch 官方源。
- `write_file`、`edit_file`、`apply_patch` 的输出用 `similar` 生成真正的行级带上下文 unified diff，不是整文件旧新转储。
- `search_files` 用 `nucleo` 做模糊路径检索。
- `search_documents` 仅当外部 `rga` 在 PATH 上时才下发。它直读 zip/tar/docx/pdf/epub 内的文本。
- `session_search` 让 agent 回溯已保存的会话：按短语检索全部历史会话，现行转录与压缩归档都覆盖，命中带会话 id、位置与上下文，输出封顶 6000 字符。
- `session_read` 分页读一个会话，省略 `session_id` 读当前会话；`source="archive"` 取回被上下文压缩移出的更早历史，`compact=true` 每条压成一行。输出封顶 12000 字符。两者都只读，细节见 [会话与历史库](sessions.md)。

## 外部 CLI 感知

外部 CLI 工具按需感知。系统提示词只广播主机上确已安装的非交互文本过滤器：`jq`、`yq`、`gron`、`jc`、`rg`、`fd`、`tree`、`tokei`、`hyperfine`、`difft`、`xsv`、`gh`。

约定首次使用前先运行 `<tool> --help` 学习当前 flag，不臆测参数。

交互式与装饰性 TTY 工具归人类终端，不进 agent 提示：`fzf`、`git-delta`、`less`。原因是这些能力已由原生 `search_files` 与 `apply_patch` 覆盖。
