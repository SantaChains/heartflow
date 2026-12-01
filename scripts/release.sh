#!/usr/bin/env bash
# heartflow 发布脚本:本地与 CI 共用同一事实源,推上去之前先在本地验证,省 Actions 试错
#
# 用法:
#   bash scripts/release.sh plan               # dry 计算 released/bump/tag(只读,不改仓库)
#   bash scripts/release.sh publish            # 需 RELEASE_TAG/RELEASE_BUMP(来自 plan 输出)
#     RELEASE_DRY_RUN=1 bash scripts/release.sh publish   # 本地预演:改完版本号即还原,不 commit/不 push/不建 Release
#
# 版本语义(与 cliff.toml、AGENTS.md 对齐):
#   feat: → minor   fix: → patch   chore/docs/test/ci/style/build 等不触发发版
#   且区间内必须命中 crates/**、Cargo.toml、Cargo.lock、rust-toolchain.toml、.cargo/** 才发版:
#   纯文档/脚本/清单改动即使写成 feat/fix 也不产生 tag/Release。
#   `!` 或 BREAKING CHANGE: 同样只进 minor:中间位允许 0..99,只有它需要
#   从 99 进位到 100 时才升major(即 1.42.0 → 1.43.0 → … → 1.99.0 → 2.0.0)
#
# 本地依赖:git-cliff(cargo install git-cliff --locked)、gh、crates.io 凭据(publish 需要:
# CI 传 CARGO_REGISTRY_TOKEN secret,本地 cargo login 一次即可)
set -euo pipefail

cd "$(cd "$(dirname "$0")/.." && pwd)"

note() {
  # 日志一律 ASCII:Windows Git-Bash 本地预检时中文会被 GBK 写坏,CI 日志同理(函数名避开外部命令 log)
  LC_ALL=C printf '%s\n' "$*" >&2
}

need_cmd() {
  command -v "$1" >/dev/null 2>&1 || {
    note "missing dep: $1 (local install: cargo install git-cliff --locked; gh only needed by publish)"
    exit 2
  }
}

emit_output() { # key value —— CI 写 $GITHUB_OUTPUT,本地直接打印
  if [ -n "${GITHUB_OUTPUT:-}" ]; then
    printf '%s=%s\n' "$1" "$2" >>"$GITHUB_OUTPUT"
  else
    printf '%s=%s\n' "$1" "$2"
  fi
}

crate_publishable() { # crate —— 能否发 crates.io?带 git/path 依赖的包(典型:二进制 heartflow
  # 依赖 git 源的 tui-textarea)cargo publish 必在 manifest 校验阶段失败,且既不是
  # "already published" 也不是 429,会被下面重试循环误判为"全部失败"→ 整个 publish job
  # 挂掉、windows-zip 被 SKIP、GitHub Release 变空壳。本项目二进制走 scoop/zip 分发,
  # 不靠 cargo install,故这类包直接 skip、不计入失败。--dry-run --no-verify 只跑本地
  # manifest 校验(不构建、manifest 检查先于联网,断网也能命中),命中即判不可发。
  local crate=$1 out
  if out="$(cargo publish -p "$crate" --dry-run --no-verify 2>&1)"; then
    return 0
  fi
  if grep -qiE "all dependencies must have a version requirement|does not specify a version|git (or path )?dependencies? (are )?not (allowed|supported)" <<<"$out"; then
    return 1
  fi
  # 其他未知错误(dry-run 下少见):打印真实输出,交给上层按可发布路径正常重试
  note "publish ${crate}: dry-run unexpected output (treat as publishable):"
  note "${out}"
  return 0
}

publish_retry() { # crate —— 退避重试:sparse index 传播延迟(秒级)与 crates.io 新crate限流(429,分钟级窗口)
  local crate=$1 attempt out
  # 预检:二进制 heartflow 等带 git/path 依赖的包无法发 crates.io,直接 skip(见 crate_publishable)。
  # 项目二进制本就经 scoop/zip 分发,不需要 cargo install;该分支判 0 不拖挂 publish job,
  # 也不再触发 windows-zip 被 SKIP 的空壳 Release。tui-textarea 一旦发 0.7.1(crates.io 源),
  # 此预检会自动放行二进制发布,无需回改本脚本。
  if ! crate_publishable "$crate"; then
    note "publish ${crate}: NOT publishable to crates.io (git/path dependency in closure) — skip; distributed via GitHub Release zip"
    return 0
  fi
  for attempt in 1 2 3 4 5; do
    if out="$(cargo publish -p "$crate" 2>&1)"; then return 0; fi
    if grep -qiE "already (uploaded|published|exists)" <<<"$out"; then
      note "publish ${crate}: already on crates.io, skip"
      return 0
    fi
    if grep -qiE "all dependencies must have a version requirement|does not specify a version" <<<"$out"; then
      note "publish ${crate}: blocked by git/path dependency — skip (distributed via zip)"
      return 0
    fi
    if grep -q "429 Too Many Requests" <<<"$out"; then
      note "publish ${crate}: rate limited (attempt ${attempt}/5), backoff 120s"
      sleep 120
    else
      note "publish ${crate} failed (attempt ${attempt}/5), retry in 20s"
      sleep 20
    fi
  done
  note "publish ${crate}: all attempts failed"
  return 1
}

# 区间内是否存在版本相关提交(先看门控再要 git-cliff,本地无 cliff 也能验证 chore 短路)
range_has_release_commit() {
  local last="$1" log_src
  if [ -n "$last" ]; then
    log_src="$(git log "${last}..HEAD" --no-merges --pretty=%B)"
  else
    log_src="$(git log --no-merges --pretty=%B)"
  fi
  grep -qE '^(feat|fix)(\([^)]*\))?:|^[a-z]+(\([^)]*\))?!:|BREAKING CHANGE' <<<"$log_src"
}

# 区间内是否动到会改变二进制或构建输入的路径。纯文档/脚本/清单改动不发版,
# 避免 fix(docs): 或 feat(scripts): 这类提交产出空壳 Release。
range_has_code_change() {
  local last="$1" files
  if [ -n "$last" ]; then
    files="$(git diff --name-only "${last}..HEAD")"
  else
    files="$(git ls-files)"
  fi
  grep -qE '^(crates/|\.cargo/)|^Cargo\.toml$|^Cargo\.lock$|^rust-toolchain\.toml$' <<<"$files"
}

do_plan() {
  local last base raw next l lm lmi n nm nmi bump
  last="$(git describe --tags --abbrev=0 2>/dev/null || true)"
  if ! range_has_release_commit "${last:-}"; then
    emit_output released false
    note "no release-related commits since ${last:-initial}, skip release"
    return 0
  fi
  if ! range_has_code_change "${last:-}"; then
    emit_output released false
    note "release-related commits since ${last:-initial} touch no crates/Cargo files, skip release"
    return 0
  fi
  base="${last:-v0.0.0}"
  if [ -z "$last" ]; then
    # First-ever release: git-cliff infers the version prefix only from an
    # existing release tag, so with zero tags `--bumped-version` emits a bare
    # "0.1.0" and then rejects it against tag_pattern ("v[0-9]*") with a hard
    # error. Bootstrap here without invoking git-cliff; the project ships
    # directly at 1.0.0 by design, every later release has a `v` tag and goes
    # through git-cliff normally (prefix preserved, so it still matches).
    raw="1.0.0"
  else
    need_cmd git-cliff
    raw="$(git-cliff --unreleased --bumped-version)"
  fi
  next="v${raw#v}"
  if [ "$next" = "$base" ]; then
    emit_output released false
    note "git-cliff produced no version increment, skip release"
    return 0
  fi
  l="${base#v}"; lm="$((10#${l%%.*}))"; lmi="$((10#$(cut -d. -f2 <<<"$l")))"
  lp="$(cut -d. -f3 <<<"$l")"; lp="$((10#${lp:-0}))"
  n="${next#v}"; nm="${n%%.*}"; nmi="$(cut -d. -f2 <<<"$n")"
  if [ -n "$last" ]; then
    # Conventional-commit kind from git-cliff, then this project's carry rule:
    # the middle number runs 0..99 and only its overflow enters a new major.
    # A breaking change therefore lands as the next minor until 99 is used up.
    local kind
    if [ "$lm" != "$nm" ]; then kind=major
    elif [ "$lmi" != "$nmi" ]; then kind=minor
    else kind=patch; fi
    case "$kind" in
      patch) next="v${lm}.${lmi}.$((lp + 1))"; bump=patch ;;
      *)
        if [ "$lmi" -ge 99 ]; then
          next="v$((lm + 1)).0.0"; bump=major
        else
          next="v${lm}.$((lmi + 1)).0"; bump=minor
        fi ;;
    esac
  else
    # First-ever release: 1.0.0 by design, outside the carry rule.
    next="v${raw#v}"; bump=major
  fi
  # 防呆:本地分支落后/标签已存在时,plan 会按旧 tag 重算出已发布版本。
  # 直接拒绝,避免 publish 阶段撞 tag 或产出空壳 Release。
  if git rev-parse -q --verify "refs/tags/${next}" >/dev/null 2>&1; then
    note "computed tag ${next} already exists; branch behind or tags out of sync — refusing duplicate release"
    exit 1
  fi
  emit_output released true
  emit_output bump "$bump"
  emit_output tag "$next"
  note "next version: ${last:+${last} -> }${next} (${bump})"
}

do_publish() {
  local tag ver bump_label dry crate
  need_cmd git-cliff
  tag="${RELEASE_TAG:?缺少 RELEASE_TAG(来自 plan 输出)}"
  bump="${RELEASE_BUMP:?缺少 RELEASE_BUMP(来自 plan 输出)}"
  dry="${RELEASE_DRY_RUN:-0}"
  ver="${tag#v}"

  # 单一版本点:根 [workspace.package];各 crate 经 version.workspace = true 继承,禁止逐 crate 写死
  # 地址用 1,/re/ 而非 0,/re/:Git-Bash 自带 sed 非 GNU 实现,0, 地址会静默失效;
  # 根 Cargo.toml 首行恒为 [workspace],1, 与 0, 语义等价(GNU sed 下两者皆可)
  sed -i "1,/^version = \"/s/^version = \"[^\"]*\"/version = \"${ver}\"/" Cargo.toml
  # [workspace.dependencies] 内部依赖(heartflow-* 前缀)的 version req 同步为发布版本
  # (cargo publish 要求 path 依赖带 req;caret 语义下与自身版本精确一致最稳)
  sed -i "s/version = \"[^\"]*\", path = \"crates\//version = \"${ver}\", path = \"crates\//g" Cargo.toml
  # 只同步 workspace 内部 crate 在 Cargo.lock 中的版本(-w 不升级外部依赖;不加 --offline,CI 全新 runner 无 registry 索引缓存)
  cargo update --workspace
  # Explicit --tag (not --bump): plan already decided the version, so pin the
  # notes/CHANGELOG to that exact tag. Avoids git-cliff's auto-bump path (which
  # re-derives the prefix and, pre-first-release, aborts on the tag_pattern
  # check) and guarantees CHANGELOG version == tag == Cargo.toml version.
  # Release Notes 用短配置(只 feat/fix/perf + 破坏性变更);CHANGELOG 仍用 cliff.toml 全量归档。
  # --unreleased --tag 固定本次版本,两条路径互不干扰。
  git-cliff --unreleased --tag "$tag" --config cliff.release.toml -o release-notes.md

  if [ "$dry" = "1" ]; then
    git restore Cargo.toml Cargo.lock
    note "dry-run done: version calc + notes OK; Cargo.toml/Cargo.lock restored, no commit/push"
    note "----- release-notes.md preview -----"
    sed -n '1,20p' release-notes.md >&2
    # 预演同样覆盖 CHANGELOG 生成路径(历史缺陷:-o 与 --prepend 同文件被拒;
    # --prepend 只改不建,目标必须已存在——精确模拟首发的空文件条件)
    changelog_dry="$(mktemp -d)/CHANGELOG.md"
    touch "$changelog_dry"
    git-cliff --unreleased --tag "$tag" --prepend "$changelog_dry"
    rm -rf "$(dirname "$changelog_dry")"
    return 0
  fi

  need_cmd gh
  touch CHANGELOG.md # 首发时文件不存在,git-cliff --prepend 只写不改不建
  git-cliff --unreleased --tag "$tag" --prepend CHANGELOG.md
  git config user.name "${GIT_AUTHOR_NAME:-github-actions[bot]}"
  git config user.email "${GIT_AUTHOR_EMAIL:-418982825+github-actions[bot]@users.noreply.github.com}"
  git add Cargo.toml Cargo.lock CHANGELOG.md
  git commit -m "chore(release): ${tag} [skip ci]"
  git tag "$tag"
  git push origin "HEAD:main" "refs/tags/${tag}"
  case "$bump" in
    major) bump_label=主版本 ;;
    minor) bump_label=次版本 ;;
    *) bump_label=修订 ;;
  esac
  gh release create "$tag" \
    --target main \
    --title "heartflow ${tag} (${bump_label})" \
    --notes-file release-notes.md
  # crates.io registry 发布:内部 crate 挂 heartflow- 前缀,按依赖拓扑逐个发(先依赖后使用者)
  # proxy/runtime 无内部依赖排最前;api/mcp 依赖 proxy、provider 依赖 proxy/api/runtime,必须排在其后:
  # 先发依赖,否则 cargo publish 解析不到对应版本
  # (registry 里没有的路径依赖会被判 no matching package,连发第一个包就挂)
  # 拓扑序按真实内部依赖:store 依赖 runtime、tools 依赖 store(§33 P1 记忆审计接入后新增)、
  # provider 依赖 api——store 必须先于 tools 落 registry,否则 tools 的 publish 在
  # "failed to select a version for heartflow-store ^x.y.0" 上重试耗尽(实测 v1.8.0 挂法)。
  # 末位 heartflow 为二进制:若其依赖闭包含 git/path 依赖(如 tui-textarea),
  # publish_retry 经 crate_publishable 预检自动 skip,不计入失败、不拖挂 job。
  for crate in heartflow-proxy heartflow-runtime heartflow-api heartflow-commands heartflow-mcp heartflow-provider heartflow-store heartflow-tools heartflow; do
    note "publishing ${crate} to crates.io"
    publish_retry "$crate"
  done
  note "released ${tag}"
}

case "${1:-}" in
  plan) do_plan ;;
  publish) do_publish ;;
  *)
    note "usage: bash scripts/release.sh plan|publish"
    exit 1
    ;;
esac
