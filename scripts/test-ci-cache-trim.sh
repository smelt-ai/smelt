#!/usr/bin/env bash
# 验证 ci-cache-trim.sh：在临时工作区里编测试、跑 clippy，放一个这两条命令都不用的旧单元，
# 瘦身后旧单元没了，两条命令都不用重编。用仓库钉的工具链；删远端缓存那步换成替身。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORK="$(cd "$(mktemp -d)" && pwd -P)"
trap 'rm -rf "$WORK"' EXIT

mkdir -p "$WORK/scripts" "$WORK/proj/a/src" "$WORK/proj/b/src"
cp "$ROOT/scripts/ci-cache-trim.sh" "$WORK/scripts/"
cat >"$WORK/scripts/ci-cache-drop-old.sh" <<'SCRIPT'
#!/usr/bin/env bash
echo "$1" >"$(dirname "$0")/dropped"
SCRIPT
chmod +x "$WORK/scripts/ci-cache-drop-old.sh"

cd "$WORK/proj"
cp "$ROOT/rust-toolchain.toml" .
cat >Cargo.toml <<'TOML'
[workspace]
members = ["a", "b"]
resolver = "2"
TOML
printf '[package]\nname = "a"\nversion = "0.1.0"\nedition = "2021"\n[dependencies]\nb = { path = "../b" }\n' >a/Cargo.toml
printf 'pub fn f() -> u32 {\n    b::g() + 1\n}\n\n#[test]\nfn adds() {\n    assert_eq!(f(), 2);\n}\n' >a/src/lib.rs
printf '[package]\nname = "b"\nversion = "0.1.0"\nedition = "2021"\n' >b/Cargo.toml
printf 'pub fn g() -> u32 {\n    1\n}\n' >b/src/lib.rs

export CARGO_HOME="$WORK/cargo-home" CARGO_NET_OFFLINE=true CARGO_TARGET_DIR="$WORK/proj/target"
cargo test -q --no-run --workspace 2>/dev/null
cargo clippy -q --workspace --all-targets 2>/dev/null

stale=target/debug/build/b/0123456789abcdef
mkdir -p "$stale/out"
touch "$stale/out/libb-0123456789abcdef.rlib"

../scripts/ci-cache-trim.sh test-prefix 'test --no-run --workspace' 'clippy --workspace --all-targets' >/dev/null 2>&1

fail() {
  echo "✗ $*" >&2
  exit 1
}
[ ! -e "$stale" ] || fail "没用到的单元 $stale 没删"
[ "$(cat ../scripts/dropped)" = test-prefix ] || fail "没按前缀删旧代缓存"
rebuilt=$(cargo test --no-run --workspace 2>&1 | grep -c Compiling || true)
[ "$rebuilt" -eq 0 ] || fail "瘦身删掉了测试要用的产物，重编了 $rebuilt 个"
rechecked=$(cargo clippy --workspace --all-targets 2>&1 | grep -c Checking || true)
[ "$rechecked" -eq 0 ] || fail "瘦身删掉了 clippy 要用的产物，重查了 $rechecked 个"

echo "✓ ci-cache-trim.sh"
