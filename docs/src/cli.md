<!-- llms-desc: hf 命令行用法：全局 flag、子命令（chat/prompt/search/system-prompt/config/doctor/init/models/acp）、stdin 管道、--jsonl 结构化输出与退出码。 -->

# CLI 用法

```text
hf [--provider NAME] [--model MODEL]              进入交互 REPL（等价 hf chat）
hf -c|--config FILE ...                           全局参数，任何子命令皆可附加：把 FILE 作为最高优先级配置层合并（位于项目/用户 config.toml 之上，--provider/--model 仍胜出）；TOML，路径以 .json 结尾则按 JSON 解析
hf [--provider NAME] [--model MODEL] prompt TEXT  单次提问，流式输出
hf -p TEXT                                        prompt 的短写法（等价 hf prompt TEXT，stdin 语义相同）
hf prompt -q|--quiet TEXT                         只打印答案（去掉进度/用量行，脚本友好）
hf prompt --json TEXT                             输出 {text, usage, session_id} 结构化 JSON
hf prompt --jsonl TEXT                            逐行 JSON 事件流（§20）：session 首行，text_delta/thinking_delta/tool_use/tool_result/usage/notice 带单调 seq，done/error 收尾；stdout 纯 JSONL，诊断走 stderr
echo TEXT | hf prompt "指令"                       stdin 作为上下文与指令拼接（Unix 管道）
hf search QUERY [--limit N] [--json]              跨会话全文检索历史（非交互，可管道）
hf --resume[=SESSION.json] [--run /compact]       恢复会话（省略 PATH 进选择器），--run 恢复后立即执行 slash 命令
hf config export [SURFACE] [--output FILE]        导出某一面配置（不含密钥）；SURFACE=config（默认）|theme|keymap|settings|provider（provider 面导出合并后的模型目录）
hf config import FILE                             导入配置（自动备份 .bak）
hf doctor [--fix] [--ai]                          诊断环境（含历史库完整性）；--fix 应用安全修复，--ai 请内置模型给修复建议
hf init [--force]                                 在当前目录生成 AGENTS.md 指令骨架（已存在不动，--force 覆盖）
hf --provider NAME models [--balance]             provider 自举：列模型、报当前模型上下文窗口，发现的模型回写进 ~/.heartflow/provider.toml 目录；--balance 才查余额（省额度）
hf system-prompt [--cwd PATH] [--date YYYY-MM-DD] 打印系统提示词
hf capabilities                                 打印能力矩阵（§27 P4）：system 保证 vs agent 判断，每条附代码位置
hf acp                                            服务一条 ACP v1 stdio 连接（§20）：Zed/T3 Code/Orca/JetBrains/自研 GUI 等 ACP 客户端驱动 hf 作为 agent；prompt 支持文本 + 图像 + 内嵌文本资源块，todo 账本作为 Plan 更新推送（客户端广告 plan 能力时），权限由客户端裁决（acp 模式），stdout 纯 JSON-RPC，日志走 stderr；stdin EOF 后宽限 750ms 再退出（管道客户端的挂起响应先写完）
hf -v | -V | --version                            打印版本号
```

`hf -p` 是 `hf prompt` 的短写法，参数与 stdin 语义完全一致。`hf prompt` 的 TEXT 省略时从 stdin 读提示词；`hf search` 的 `--limit` 默认 20。

`hf doctor` 校验配置解析、目录可写、provider 与密钥，并对历史库跑完整性体检。`--fix` 建缺失目录、把坏配置备份移开。`--ai` 请内置模型给修复建议。历史库体检的判据见 sessions.md。

## 交互契约与退出码

- **交互式**：无参数或 `hf chat` 打开 REPL（唯一能弹确认的模式）。
- **恢复**：`hf --resume[=PATH] [--run "/cmd"]` 重开已存会话（省略 PATH 进选择器；值形式必须用 `=`）。
- **单次**：`hf -p "TEXT"` 是 `hf prompt "TEXT"` 的短写法（参数、stdin 语义完全一致）。
- **非交互**：子命令（prompt/search/…）绝不阻塞等人。因无 tty 应答确认，`prompt` 在 `HEARTFLOW_PERMISSION_MODE` 的权限模式下跑工具，默认 `full`（自动放行）；无人值守只读管道设 `HEARTFLOW_PERMISSION_MODE=read-only`。例外：**命令风险分级（§29.1）在所有模式下生效**——`full`/`loop` 也不放行毁家目录/文件系统根/凭据存储的命令（绝对拒绝，任何确认不解锁），爆炸半径无法静态判定的破坏性命令（如 `git clean -fd`）在无人值守下拒绝并要求模型收窄目标或说明理由，同一命令盲目重试会再次被拒。

| 退出码 | 含义 |
|--------|------|
| 0 | 成功 |
| 1 | 运行时/提供方错误（流、配置解析、失败的回合） |
| 2 | 用法错误（参数非法，由解析器发出） |
