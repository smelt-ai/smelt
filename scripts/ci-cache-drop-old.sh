#!/usr/bin/env bash
# CI 在 main 上存新一代缓存之前调用：删掉仓库里同一家的旧代缓存。
#
#   scripts/ci-cache-drop-old.sh <缓存键前缀>
#   例：scripts/ci-cache-drop-old.sh gradle-Linux-
#
# 新一代存上之前旧代还在，两代并存就超出仓库 10GB 的缓存配额，GitHub 按最久没读淘汰，挤掉的总是
# 只在发版时才读的 release 缓存。前缀要带到能和别家分开的那一段：rust-cache 的键是
# v0-rust-<shared-key>-<系统>-<架构>-<哈希>，要带到系统，否则一家的前缀正好是另一家的开头
# （v0-rust-mac- 就会连 v0-rust-mac-release- 一起删）。
#
# 两条前提，调用方要守住：
# - 只有 main 存缓存（PR、tag、别的分支上手动跑都只读），所以这里只删 main 上的。
# - 同一家的两次运行不同时跑，否则后一次删旧代时前一次还没存，等它存上又是两代。ci.yml、
#   release-cache.yml 在 main 上都是一次跑完再跑下一次。
set -euo pipefail

gh cache list --ref refs/heads/main --key "$1" --limit 100 --json key --jq '.[].key' |
  while IFS= read -r key; do
    echo "删旧缓存 $key"
    gh cache delete "$key"
  done
