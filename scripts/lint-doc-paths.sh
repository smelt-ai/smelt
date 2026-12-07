#!/usr/bin/env bash
# 文档里写的仓库路径要真的存在。只读 git 跟踪的 *.md，不编译，一秒内。
#   1. 反引号里以仓库顶层目录开头的路径（`crates/…`、`plugins/…`、`docs/…`）按仓库根找。
#      相对某个目录的路径也写全：写 `crates/smelt-nsh/src/plugins/sdk.tsx`，不写 `plugins/sdk.tsx`，
#      否则这里查不到。
#   2. 相对链接 `](…)` 按文档所在目录找。链接标签里的反引号只是给人看的名字，不查。
# 带 * < { 的是通配或占位；被 .gitignore 忽略的是本机文件（如签名配置）；都不查。
# 起因：12-07 核对出四处指向已删、已挪的 crate 和目录，另有 smelt-ui 快照测试删掉 11 天后
# smelt-rust 技能和设计文档还在叫人跑（那处写的是相对路径 `tests/snapshots.rs`，所以才要写全）。
# 智能体照文档找文件，找不到就白绕一圈，或者照旧位置新建。
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

# 仓库顶层目录拼成的正则：\.agents|\.github|crates|docs|…
tops="$(git ls-files | sed -n 's|/.*||p' | sort -u | sed 's/[.]/\\./g' | paste -sd '|' -)"

# 每行一条：文档:行号:相对仓库根的路径
# 经环境变量传正则：awk -v 会把 \. 当转义吃掉。
refs="$(git ls-files -z '*.md' | TOPS="^(${tops})/" xargs -0 awk '
  BEGIN { tops = ENVIRON["TOPS"] }
  function emit(p) { if (p !~ /[*<{]/) print FILENAME ":" FNR ":" p }
  {
    rest = $0
    while (match(rest, /\]\([^) ]+\)/)) {
      target = substr(rest, RSTART + 2, RLENGTH - 3)
      rest = substr(rest, RSTART + RLENGTH)
      sub(/#.*/, "", target)
      if (target == "" || target ~ /^[a-z]+:/ || target ~ /^\//) continue
      dir = FILENAME
      if (dir ~ /\//) sub(/\/[^\/]*$/, "", dir); else dir = "."
      emit(dir "/" target)
    }
    line = $0
    gsub(/\[[^]]*\]\(/, "(", line)
    while (match(line, /`[^`]+`/)) {
      path = substr(line, RSTART + 1, RLENGTH - 2)
      line = substr(line, RSTART + RLENGTH)
      if (path ~ tops && path ~ /^[A-Za-z0-9_.@\/-]+$/) emit(path)
    }
  }')"

missing=""
while IFS=: read -r file line path; do
  [ -n "$path" ] || continue
  [ -e "$path" ] && continue
  git check-ignore -q "$path" 2>/dev/null && continue
  missing+="${file}:${line}: ${path}"$'\n'
done <<< "$refs"

if [ -n "$missing" ]; then
  echo "✗ 文档里的路径不存在（挪了就改成新位置，删了就删掉这句）："
  printf '%s' "$missing"
  exit 1
fi

echo "✓ 文档里写的仓库路径和相对链接都存在"
