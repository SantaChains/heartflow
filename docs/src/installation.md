<!-- llms-desc: 五条安装通道（scoop / mise / crates.io / git / 便携 zip）与源码构建步骤；命令名是 hf。 -->

# 安装

Windows amd64 便携包与 crates.io 包随每次发布自动产出，五条安装通道：

**scoop（Windows，推荐，带自动更新）**

```powershell
scoop bucket add heartflow https://github.com/SantaChains/heartflow
scoop install heartflow
```

**mise（Windows，GitHub Release 后端）**

```powershell
mise use -g github:SantaChains/heartflow
```

mise 会自动选中 `heartflow-<版本>-win-amd64.zip`，按 Release 的校验和与构建溯源验证，命令名仍是 `hf`；锁定版本用 `mise use -g github:SantaChains/heartflow@1.6.1`。项目内固定版本可省略 `-g`（写入 `mise.toml`），CI 可用 `mise lock` + `mise install --locked` 复现校验和。当前只有 Windows 预编译包，其他平台请用 cargo 或源码构建。

**cargo（crates.io）**

```bash
cargo install heartflow
```

**cargo（直接从 Git，不经过 crates.io）**

```bash
cargo install --git https://github.com/SantaChains/heartflow --locked heartflow
```

**便携 zip 直下**：到 [Releases](https://github.com/SantaChains/heartflow/releases) 下载 `heartflow-<版本>-win-amd64.zip`（内含 `hf.exe`），解压后把目录加入 PATH。

> 命令名是 **`hf`**（不是 heartflow）。

## 从源码构建

需要 Rust 1.95+。

```bash
# 克隆后在仓库根目录（含 Cargo.toml）执行
git clone https://github.com/SantaChains/heartflow.git
cd heartflow
cargo build --release
target/release/hf.exe --help   # Linux/macOS 为 target/release/hf
```
