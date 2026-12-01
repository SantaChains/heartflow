# "黑泽明"配色色卡（已归档）

> 状态：2026-12 起站点主题切换为 Catppuccin（见 [book.toml](book.toml)），本配色不再使用。
> 完整可回退的 CSS 保留在 [kurosawa.css](kurosawa.css)（git 追踪，随时可通过恢复 book.toml 的 `additional-css` 引用启用）。

设计母题取自黑泽明电影的物象与色彩（《乱》《影武者》《梦》）：
漆器墨底 + 和纸米白正文 + 朱红（乱/伊贺）+ 金（影武者六瓣纹章）+ 翡绿（罗生门林间）
+ 靛蓝灰（暮色/竹虎）+ 暮紫（梦之黄昏）。暗色为主，与终端 `theme.rs` 同一色家族。

## 核心色

| 色样 | 色值 | 名称 | 用途 |
|:---:|:---:|:---|:---|
| <span style="display:inline-block;width:1.2em;height:1.2em;border-radius:3px;background:#1a1611;border:1px solid #5a5148"></span> | `#1a1611` | 漆器暖黑 | 页面底色 `--bg` |
| <span style="display:inline-block;width:1.2em;height:1.2em;border-radius:3px;background:#e4d9c3;border:1px solid #5a5148"></span> | `#e4d9c3` | 和纸米白 | 正文 `--fg` |
| <span style="display:inline-block;width:1.2em;height:1.2em;border-radius:3px;background:#e3b341;border:1px solid #5a5148"></span> | `#e3b341` | 金 crest | 侧栏当前章节 / 图标 hover / 搜索标记 / warning |
| <span style="display:inline-block;width:1.2em;height:1.2em;border-radius:3px;background:#d6714b;border:1px solid #5a5148"></span> | `#d6714b` | 朱红 | 链接 |
| <span style="display:inline-block;width:1.2em;height:1.2em;border-radius:3px;background:#8fb57a;border:1px solid #5a5148"></span> | `#8fb57a` | 翡翠 | 行内代码 / tip |
| <span style="display:inline-block;width:1.2em;height:1.2em;border-radius:3px;background:#6fa8c7;border:1px solid #5a5148"></span> | `#6fa8c7` | 靛蓝灰 | note 引用块 |
| <span style="display:inline-block;width:1.2em;height:1.2em;border-radius:3px;background:#b096c4;border:1px solid #5a5148"></span> | `#b096c4` | 暮紫 | important 引用块 |
| <span style="display:inline-block;width:1.2em;height:1.2em;border-radius:3px;background:#cf6b4a;border:1px solid #5a5148"></span> | `#cf6b4a` | 深朱红 | caution 引用块 |

## 层次结构色

| 色值 | 用途 |
|:---:|:---|
| `#14100c` | 侧栏 / 主题弹窗 / 代码块面板（最深底） |
| `#241d18` | 搜索框 / 主题 hover / 行内码底 |
| `#2f281f` | 表头 / 引用块边框 |
| `#2a231c` | 表格边框 |
| `#1d1813` | 表格斑马纹 / 搜索结果高亮底 |
| `#5a5148` | 边框 / 侧栏不存在章节 |
| `#8a7f6f` | 图标 / 搜索结果头 |
| `#c1863a` | 侧栏标题下划线 |
| `#3a4a6b` | 靛蓝：脚注定位 |
| `rgba(20,16,12,0.55)` | 遮罩层 |

## 设计要点

- 全部颜色落在同一暖色温度上，代码块面板用 `#14100c` 替换 tomorrow-night 默认冷灰，保持画面统一。
- 与 Rust 侧 `crates/*/src/theme.rs` 的终端配色属于同一色家族（暖黑 + 金 + 朱红）。
