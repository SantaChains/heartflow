# 致谢与第三方代码

本项目部分工具脚本与设计取舍参考 jcode。jcode 采用 MIT License，Copyright (c) 2025 Jeremy Huang。

- `scripts/check_panic_budget.py` 衍生自 jcode 的同名脚本。三模式棘轮骨架（`--list`、`--update`、门禁比对）沿袭自 jcode。按花括号计数跳过内联 `#[cfg(test)]` 模块的手法也沿袭自 jcode。
- 本项目在其上扩展了 justified 第三类与 `panic-ok: <理由>` 标注机制。刻意合理的 panic 与待消除的真债由此可区分。
- 若干架构取舍的比对评估见 `best.dev.md`：预算棘轮、命令风险分级、压缩两档阈值、隔离影子环境。其中引用的 jcode 源码均标注文件与行号。
- jcode 的 MIT 许可全文随仓库记录于根 `NOTICE`。上游原文在 `1jehuang/jcode/LICENSE`。
- 本项目自身以 Apache License 2.0 开源。Apache-2.0 覆盖本项目代码，MIT 覆盖衍生部分，两者不冲突。
