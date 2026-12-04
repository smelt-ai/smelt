#!/usr/bin/env bash
# crate 分层检查。只读 cargo metadata 和源码，不编译，几秒钟。
#   1. 运行时（smeltd）和手机（smelt_mobile）不带界面库：依赖链上没有哪个 crate 直接依赖
#      gpui-fast*、nsh-*、wry。
#   2. 桌面（smelt）和手机只经协议（smelt-runtime-client）跟运行时打交道，不链运行时内部的
#      smelt-core、smelt-store、smelt-event-bus、smelt-git：桌面挂的运行时可能在别的机器上。
#   3. Rust 不认识插件（AGENTS.md「删掉任意插件 Rust 不改一行」）：正式代码里没有以
#      `"<插件 id>/` 开头的字符串，视图、命令、布局的 id 归插件自己。插件 id 取自
#      plugins/*/smelt-plugin.json。
# 依赖链只算 dependencies 和 build-dependencies：dev-dependencies 只进测试。规则 3 不查测试
# （tests/、tests.rs、*_tests.rs、#[cfg(test)] 的内联 mod）和 examples/，它们加载的就是真插件；
# 也不查转义在别的字符串里的（\"…），那是客户端库迁移在改旧版存下的数据。
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

layer_violations="$(
  cargo metadata --format-version 1 --no-deps --manifest-path "$root/Cargo.toml" | jq -r '
    (.packages | map({key: .name, value: .}) | from_entries) as $pkgs
    | def local_deps($n):
        [$pkgs[$n].dependencies[] | select(.path != null and .kind != "dev") | .name];
      def closure($n):
        {seen: [], todo: [$n]}
        | until(.todo == [];
            .todo[0] as $c
            | .todo |= .[1:]
            | if any(.seen[]; . == $c) then . else .seen += [$c] | .todo += local_deps($c) end)
        | .seen;
      def gui_deps($n):
        [$pkgs[$n].dependencies[]
          | select(.path == null and .kind != "dev")
          | .name
          | select(test("^(gpui-fast|nsh-)") or . == "wry")]
        | unique;
      (("smeltd", "smelt_mobile") as $app
        | closure($app)[] as $c
        | gui_deps($c)[] as $g
        | "\($app) \(if $c == $app then "" else "经 \($c) " end)依赖了界面库 \($g)：运行时和手机不带界面"),
      (("smelt", "smelt_mobile") as $app
        | closure($app)[]
        | select(IN("smelt-core", "smelt-store", "smelt-event-bus", "smelt-git"))
        | "\($app) 依赖了运行时内部的 \(.)：只经 smelt-runtime-client 的协议跟运行时打交道")
  ' | sort -u
)"

plugin_ids="$(jq -r '.id' "$root"/plugins/*/smelt-plugin.json | sed 's/[.]/\\./g' | paste -sd '|' -)"
sources="$(
  git -C "$root" ls-files -- 'crates/*.rs' \
    | grep -vE '/(examples|benches)/|/([a-z0-9_]+_)?tests/|(^|/)tests\.rs$|_tests\.rs$'
)"
# 内联测试 mod 不一定在文件末尾，后面可能还有正式代码：从 `mod x {` 跳到与它同缩进的 `}`
# 为止（按 rustfmt 的排版认收尾，不数花括号，免得被字符串里的括号带偏），再接着查。
id_violations="$(
  cd "$root"
  printf '%s\n' "$sources" | xargs awk '
    FNR == 1 { pending = 0; skipping = 0 }
    skipping { if ($0 == indent "}") skipping = 0; next }
    pending && /^[[:space:]]*(pub(\([a-z]+\))? )?mod [A-Za-z0-9_]+[[:space:]]*\{[[:space:]]*$/ {
      match($0, /^[[:space:]]*/)
      indent = substr($0, 1, RLENGTH)
      skipping = 1
      pending = 0
      next
    }
    pending && /^[[:space:]]*#\[/ { next }
    { pending = ($0 ~ /^[[:space:]]*#\[cfg\((all\()?test/) }
    { print FILENAME ":" FNR ": " $0 }
  ' | { grep -E "[^\\\\]\"(${plugin_ids})/" || [ $? -eq 1 ]; }
)"

if [ -n "$layer_violations" ]; then
  echo "✗ crate 依赖越过了分层："
  echo "$layer_violations"
fi
if [ -n "$id_violations" ]; then
  echo "✗ Rust 正式代码写死了插件的视图、命令或布局 id（id 归插件自己）："
  echo "$id_violations"
fi
if [ -n "$layer_violations" ] || [ -n "$id_violations" ]; then
  exit 1
fi

echo "✓ crate 依赖符合分层，Rust 正式代码不认识具体插件"
