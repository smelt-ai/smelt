#!/usr/bin/env bash
# 内置插件（plugins/）的 TypeScript 类型检查。
#   1. 生成类型声明：plugins/.nsh/ 和 plugins/tsconfig.json（都不入库），跟 `smelt plugin types`
#      同一套，整个 plugins/ 当一个 TS 项目。生成器是 crates/smelt-nsh/examples/plugin_types.rs：
#      CI 用 nextest 顺带编好的（PLUGIN_TYPES_BIN 给路径），本地没给就现编。
#   2. tsc：版本跟 agent/package.json 钉的那份。查 .ts/.tsx；JS 文件不查，但 TS 引用 JS 模块时
#      按 JS 推断出的类型来查。
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

gen="${PLUGIN_TYPES_BIN:-}"
if [ -z "$gen" ]; then
  cargo build -q -j 2 --manifest-path "$root/Cargo.toml" -p smelt-nsh --example plugin_types
  gen="${CARGO_TARGET_DIR:-$root/target}/debug/examples/plugin_types"
fi
"$gen" "$root/plugins"

ts_version="$(jq -r '.devDependencies.typescript' "$root/agent/package.json")"
bun x --package "typescript@${ts_version}" tsc -p "$root/plugins/tsconfig.json"

echo "✓ 内置插件类型检查通过"
