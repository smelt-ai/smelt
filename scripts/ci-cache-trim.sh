#!/usr/bin/env bash
# CI 在 main 上存 rust-cache 之前调用：只在要存新一代缓存（没有精确命中）时用。
#
#   scripts/ci-cache-trim.sh <缓存键前缀> <cargo 子命令和参数…>
#   例：scripts/ci-cache-trim.sh v0-rust-mac-dev-Darwin- test --no-run --workspace
#
# 做两件事，都是为了让仓库 10GB 缓存配额装得下每家各一代：
#
# 1. 删掉 target 里这次编译没用到的产物。rust-cache 从上一代（Cargo.lock 不同）恢复时只清一周前
#    的产物，nsh、gpui-fast 这类 git 依赖几乎天天换版本，一周里每个旧版本都跟着存进新一代
#    （2026-12-04 的 Windows 缓存里 nsh_base 有 6 份）。cargo 用 JSON 报出这次编译的每个单元，
#    已是最新的也报；产物、build/、.fingerprint/ 的名字都带单元的 16 位哈希，不在这次里的就是旧的。
#    参数要和这个 job 真正编译用的一致，否则会把要用的删掉，下次多编。
# 2. 删掉仓库里同前缀的旧代缓存。新一代存上之前旧代还在，两代并存一定超限，GitHub 按最久没读
#    淘汰，挤掉的总是只在发版时才读的 release 缓存，接着 release-cache 只能从头编。前缀要带到
#    操作系统那一段（rust-cache 的键是 v0-rust-<shared-key>-<系统>-<架构>-<哈希>），
#    免得 v0-rust-windows- 连 v0-rust-windows-release- 一起删。
set -euo pipefail

prefix=$1
shift

plan=$(mktemp)
used=$(mktemp)
stale=$(mktemp)
trap 'rm -f "$plan" "$used" "$stale"' EXIT

cargo "$@" --message-format=json >"$plan"
# 产物文件名（deps/ 下的库、测试程序，build/<包>-<哈希>/ 下的构建脚本）和构建脚本的 out 目录。
jq -r '(select(.reason == "compiler-artifact") | .filenames[]), (select(.reason == "build-script-executed") | .out_dir)' "$plan" |
  tr '\\' '/' | awk -F/ '{print $(NF-1); print $NF}' | grep -oE -- '-[0-9a-f]{16}' | sort -u >"$used"
units=$(jq -r 'select(.reason == "compiler-artifact") | .package_id' "$plan" | wc -l)
if [ "$units" -eq 0 ] || [ ! -s "$used" ]; then
  echo "cargo 没报出任何产物，不清理" >&2
  exit 1
fi

before=$(du -sk target | cut -f1)
removed=0
for dir in target/*/deps target/*/build target/*/.fingerprint; do
  [ -d "$dir" ] || continue
  # 一次过滤完再删：Windows 上逐个起进程，几千个文件要好几分钟。
  ls -A "$dir" | perl -ne 'BEGIN { open my $u, "<", shift; chomp(my @u = <$u>); %used = map { $_ => 1 } @u }
    chomp; print "$_\n" if /(-[0-9a-f]{16})/ && !$used{$1}' "$used" >"$stale"
  removed=$((removed + $(wc -l <"$stale")))
  (cd "$dir" && tr '\n' '\0' <"$stale" | xargs -0 rm -rf --)
done
after=$(du -sk target | cut -f1)
echo "target: 用到 $units 个单元，删掉 $removed 项旧产物，$((before / 1024)) MB → $((after / 1024)) MB"

# 2. 旧代缓存。只删 main 上的：PR 不存缓存，tag 上的别处读不到也不占这里的事。
gh cache list --ref refs/heads/main --key "$prefix" --limit 100 --json key --jq '.[].key' |
  while IFS= read -r key; do
    echo "删旧缓存 $key"
    gh cache delete "$key"
  done
