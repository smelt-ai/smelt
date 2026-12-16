#!/usr/bin/env bash
# 把钉死的 Bun 放进 target/bundled-bun/<id>/bun。已有且可执行文件哈希相符就复用。
# 从 npm 取 Bun 官方发的 @oven/bun-<平台> 包，版本号发出去就不会再变。
# 用法：scripts/fetch-bun.sh [darwin-arm64|darwin-x64|linux-x64|linux-arm64|windows-x64]
# `--managed-only` 只是不走 PATH，和默认行为一样。
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# 只用正式版：canary 比正式版大一半多（macOS arm64：同期 canary 132 MB、1.4.5 85 MB），每个安装包都背着它。
# 换版本要先确认预设钉的包（`crates/smelt-model/src/pi_mcp.rs`，如 REA）的 engines 认这版自报的 Node。
BUN_VERSION=1.4.5
# 这个版本对应的提交，第三方许可证清单链到它的 LICENSE.md。
BUN_REVISION=a7733435cf40429e3b35c36072769df2052b80f1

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
    ARCHIVE_SHA=88c398ee13212e8b189119a2bddc7d240ae4f1252c1d0ae2ac1fd44c921fdcb1
    EXE_SHA=e2984124f1514e1e6bbda20adedbf07a02c443c6a5828853a15c7c7abf78e19f
    ;;
  darwin-x64)
    PKG=darwin-x64
    ARCHIVE_SHA=406b8f14f1fd0d528167714df9fe821107ee684e0a2ce2aaac780f7f76e9a551
    EXE_SHA=88f97645b270aef20f9f9442f1658461cab3e7128e658af4615144e3396f084a
    ;;
  linux-x64)
    PKG=linux-x64-baseline
    ARCHIVE_SHA=c18ff4130882eaa8209f0b3e66a202abd1e07a137f38a254d0b7431bc6a03827
    EXE_SHA=f05d28a3862f4b84395c7fa32480b835dd47482e80b7e7a49a115227f0c06083
    ;;
  linux-arm64)
    PKG=linux-aarch64
    ARCHIVE_SHA=c3cd56594c9d5d025df87f77c68ad4699a49b52551f0f3232be6f727533fe08c
    EXE_SHA=04778f1f42399a69d086853e9c7af4acf574b2f21a43d0dc673853d8b84a2923
    ;;
  windows-x64)
    PKG=windows-x64
    ARCHIVE_SHA=24bd048cece1cebc183c422aaf81aef78cc904ed76f7810d7c1bed2ef85446f0
    # 包里是 package/bin/bun.exe。
    EXE_SHA=e06ad0864463c68892ae71a2a64af7eae1585cac5dd9b80bc042f45605587cb1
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
