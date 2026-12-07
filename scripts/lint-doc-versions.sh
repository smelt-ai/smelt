#!/usr/bin/env bash
# 文档里不写会变的版本号。只读 git 跟踪的 *.md，不编译，一秒内。
#   1. 库表结构版本不写数：`STORE_SCHEMA_VERSION = 43` 这种当前值下次升库就过时，
#      改写常量在哪（`crates/smelt-store/src/lib.rs` 的 `STORE_SCHEMA_VERSION`）。只认
#      `…SCHEMA_VERSION = N` 这种写法；「schema 41」拦不住，「v22 起没有 layout_node」这类
#      讲某一版改了什么的历史本来就该留。
#   2. 界面框架 gpui-fast、gpui-pre、NSH 不写版本号：它们钉在根 Cargo.toml 的 patch，升得勤。
# 起因：12-06 一次核对出 README 写 gpui-pre 0.3.12、workspace.md 写 gpui-fast 0.1.17 和
# 客户端库 16、运行时库 41，实际已是 gpui-fast 0.1.19、17、43。代码多是智能体照文档写的，
# 文档错一句，代码就跟着错。
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

pattern='SCHEMA_VERSION`? ?= ?`?[0-9]|(^|[^a-z])(gpui-fast|gpui-pre|nsh)`?[ （(=v]*[0-9]+\.[0-9]+'
hits="$(git ls-files -z '*.md' | xargs -0 grep -n -i -E "$pattern" || true)"

if [ -n "$hits" ]; then
  echo "✗ 文档里写死了会变的版本号（库版本写常量在哪个文件；gpui-fast、NSH 的版本以根 Cargo.toml 为准）："
  echo "$hits"
  exit 1
fi

echo "✓ 文档里没有写死库版本和界面框架版本"
