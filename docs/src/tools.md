# 原生工具与外部 CLI 感知

## 工具行为

- `apply_patch` 做跨多文件的事务式编辑。先全量校验，再写入。任一 `old_string` 缺失或有歧义，整批不落盘。
- `web_fetch` 带 SSRF 防护。只接受 http/https。拒绝内网、回环、云元数据地址。HTML 抽取为 markdown，保留标题、列表、代码与链接结构。
- `web_search` 是免 key 的多引擎检索。默认并行查 DuckDuckGo 与 Bing，按倒数排名融合（RRF，k=60）合并，每条结果带命中引擎集合与各引擎排名，多引擎共识的页面排在单引擎靠前结果之前。同一 URL 的跟踪参数（`utm_*`、`fbclid` 等）、锚点、尾斜杠、index 文件与 locale 前缀变体只出现一次；path 与 query 的大小写、http 与 https 保持区分。失败的引擎在 `failed` 里点名原因并进入冷却，不静默替换。`char_budget`（默认 12000 字符）显式限制进上下文的体量，超出时从排名最低处截断并置 `truncated`。引擎清单由 `HEARTFLOW_SEARCH_ENGINES` 配置，可追加 `searxng:<实例地址>`（实例须开放 JSON 输出）。
- `write_file`、`edit_file`、`apply_patch` 的输出用 `similar` 生成真正的行级带上下文 unified diff，不是整文件旧新转储。
- `search_files` 用 `nucleo` 做模糊路径检索。
- `search_documents` 仅当外部 `rga` 在 PATH 上时才下发。它直读 zip/tar/docx/pdf/epub 内的文本。

## 外部 CLI 感知

外部 CLI 工具按需感知。系统提示词只广播主机上确已安装的非交互文本过滤器：`jq`、`yq`、`gron`、`jc`、`rg`、`fd`、`tree`、`tokei`、`hyperfine`、`difft`、`xsv`、`gh`。

约定首次使用前先运行 `<tool> --help` 学习当前 flag，不臆测参数。

交互式与装饰性 TTY 工具归人类终端，不进 agent 提示：`fzf`、`git-delta`、`less`。原因是这些能力已由原生 `search_files` 与 `apply_patch` 覆盖。
