#!/usr/bin/env bash
# 把钉死的 Bun 放进 target/bundled-bun/<id>/bun。已有且可执行文件哈希相符就复用。
# 从 npm 取 Bun 官方发的 @oven/bun-<平台> 包，版本号发出去就不会再变。
# 用法：scripts/fetch-bun.sh [darwin-arm64|darwin-x64|linux-x64|linux-arm64|windows-x64]
# `--managed-only` 只是不走 PATH，和默认行为一样。
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# 只用正式版，不用 canary。1.5 起可执行文件比 1.4 大约 50 MB（macOS arm64：1.4.5 89 MB、1.5.0 139 MB），
# 每个安装包都背着它；换来自报 Node 26.12.1，REA 6.8 起要这个版本才起得来。
# 换版本要先确认预设钉的包（`crates/smelt-model/src/pi_mcp.rs`，如 REA）的 engines 认这版自报的 Node。
BUN_VERSION=1.5.0
# 这个版本对应的提交，第三方许可证清单链到它的 LICENSE.md。
BUN_REVISION=9749a871ac9f4fec0bc51eea60116890314e5e37

host_id() {
  local os arch
  os="$(uname -s)"
  arch="$(uname -m)"
  # GitHub windows-latest 的 bash 是 MINGW/MSYS；有的环境只设了 OS=Windows_NT。
  case "$os" in
    MINGW*|MSYS*|CYGWIN*) echo windows-x64; return ;;
  esac
  if [[ "${OS:-}" == "Windows_NT" ]]; then
    echo windows-x64
    return
  fi
  case "$os-$arch" in
    Darwin-arm64) echo darwin-arm64 ;;
    Darwin-x86_64) echo darwin-x64 ;;
    Linux-x86_64) echo linux-x64 ;;
    Linux-aarch64) echo linux-arm64 ;;
    *) echo "不支持的 Bun 宿主：$os-$arch" >&2; exit 1 ;;
  esac
}

ID=""
for arg in "$@"; do
  case "$arg" in
    --managed-only) ;;
    darwin-arm64|darwin-x64|linux-x64|linux-arm64|windows-x64) ID="$arg" ;;
    *) echo "用法：$0 [--managed-only] [darwin-arm64|darwin-x64|linux-x64|linux-arm64|windows-x64]" >&2; exit 2 ;;
  esac
done
ID="${ID:-$(host_id)}"

case "$ID" in
  darwin-arm64)
    PKG=darwin-aarch64
    ARCHIVE_SHA=e3d35bfaf0357970b42e86afecd4d7fce02a9be7e3b3434de5de71fec75f2f9e
    EXE_SHA=1a41a4c12c8d5ea97ae760da50fdd914a8c912214ac12581026530f75f3a3a00
    ;;
  darwin-x64)
    PKG=darwin-x64
    ARCHIVE_SHA=0e6cc1a5b78e5b49bf6a05ff357fe5e68558db6c69880271d33959039bc7c30d
    EXE_SHA=c446966a6e02f8c630c70668432c847c5a2e1638d0495bcd29ba48db4debba5d
    ;;
  linux-x64)
    PKG=linux-x64-baseline
    ARCHIVE_SHA=a0b31e75f53d4793fbdf76a8a3f9a7aba03a00e1857b0829e0f1f566df34973e
    EXE_SHA=323303f7f3d43ff465f76d452a6a3a4a95c1493f76a4441b3f819f9a4e197f63
    ;;
  linux-arm64)
    PKG=linux-aarch64
    ARCHIVE_SHA=ede5afe3192cab3d7cfcb808735136e214ee831e062695aeabec5c056aed9a28
    EXE_SHA=7f88e16aa5cf5a683d25b6896d10f1c9bd3d3c060055f668c309904da4d04a29
    ;;
  windows-x64)
    PKG=windows-x64
    ARCHIVE_SHA=1c929d1a7adc30a92e5480a35b1f5efc73e2a123fa0d6c163e0c530a80032e21
    # 包里是 package/bin/bun.exe。
    EXE_SHA=19c7f6a954e07af88d7bd7dbdbef6fc8f77a361a2dbd0d11d96f45cb45d0734e
    BIN_NAME=bun.exe
    ;;
esac

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

DEST="$ROOT/target/bundled-bun/$ID"
BIN_NAME="${BIN_NAME:-bun}"
EXE="$DEST/$BIN_NAME"
if [[ -n "$EXE_SHA" && -x "$EXE" ]]; then
  current="$(sha256_file "$EXE")"
  if [[ "$current" == "$EXE_SHA" ]]; then
    printf '%s\n' "$EXE"
    exit 0
  fi
elif [[ -z "$EXE_SHA" && -f "$EXE" ]]; then
  printf '%s\n' "$EXE"
  exit 0
fi

mkdir -p "$DEST"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
TGZ="bun-${PKG}-${BUN_VERSION}.tgz"
url="https://registry.npmjs.org/@oven/bun-${PKG}/-/${TGZ}"
curl -fsSL --retry 3 -o "$tmp/$TGZ" "$url"
archive="$(sha256_file "$tmp/$TGZ")"
if [[ "$archive" != "$ARCHIVE_SHA" ]]; then
  echo "✗ Bun 压缩包哈希不符：$archive" >&2
  exit 1
fi
mkdir "$tmp/out"
tar -xzf "$tmp/$TGZ" -C "$tmp/out"
found="$(find "$tmp/out" -type f -name "$BIN_NAME" -print -quit)"
if [[ -z "$found" ]]; then
  echo "✗ 压缩包里没有 $BIN_NAME" >&2
  exit 1
fi
if [[ -n "$EXE_SHA" ]]; then
  exe="$(sha256_file "$found")"
  if [[ "$exe" != "$EXE_SHA" ]]; then
    echo "✗ bun 可执行文件哈希不符：$exe" >&2
    exit 1
  fi
fi
if command -v install >/dev/null 2>&1; then
  install -m 0755 "$found" "$EXE"
else
  cp "$found" "$EXE"
fi
printf '%s\n' "$EXE"
