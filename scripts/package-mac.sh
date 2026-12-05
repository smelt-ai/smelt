#!/usr/bin/env bash
# 把 workspace GUI 打包成可分发的 Smelt.app，一次一种架构（arm64 或 x86_64，不出 Universal），默认本机的。
# 内层二进制和 .app 都签名：本机用 Smelt Local Signing，发布用 Developer ID（再公证 dmg）。
#
# 用法：
#   ./scripts/package-mac.sh            # 用已有 release 产物组装，并打 dmg
#   ./scripts/package-mac.sh --build    # 先 cargo build --release 再组装
#   ./scripts/package-mac.sh --no-dmg   # 只组装 .app。make install 走这条，本机开发不打分发映像
#
# 产物：
#   dist/Smelt.app     —— 可双击运行的应用
#   dist/Smelt.dmg     —— 分发件（定制拖拽安装窗口；--no-dmg 时不产生）
#
# 自己分发安装包时可设的环境变量：
#   SMELT_BUILD_NUMBER          Info.plist 的 CFBundleVersion（纯数字、只增不减），不设取打包时的 UTC 时间
#   SMELT_CODESIGN_IDENTITY     签名身份（证书名或 SHA-1 指纹），不设用本机「Smelt Local Signing」；
#                               发布给 "Developer ID Application"
#   SMELT_ASC_KEY_PATH / SMELT_ASC_KEY_ID / SMELT_ASC_ISSUER_ID
#                               App Store Connect API 密钥（和 make ios 同一把），Developer ID 打 dmg 时
#                               用它提交公证；都不设就不公证，只设一部分直接失败
#   SMELT_MAC_ARCH              x86_64：在 Apple 芯片上打 Intel 包。Rust 按 x86_64-apple-darwin 编，
#                               smelt-agent 用 x86_64 的 Bun 编；打包时要跑的 x86_64 程序（取版本号、
#                               预编译插件）系统自动交给 Rosetta。不设就是本机架构
#   以下几项在编译时生效，要配合 --build（或自己带着它们 cargo build --release）：
#   SMELT_BUILD_VERSION         版本号；--build 时不设就由 scripts/version.sh 按 git tag 算
#   SMELT_UPDATE_MANIFEST_URL   更新清单地址，`{channel}` 换成 dev / prod；不设则查 GitHub Releases。
#                               清单是 {"version": "<版本号>", "url": "<zip 地址>"}，版本号比装着的新才装
#   SMELT_FEEDBACK_URL          「反馈问题」的链接；不设则是 GitHub issues
#   SMELT_DOCS_URL              「帮助文档」的链接；不设则是 smelt.onoo.io
set -euo pipefail

APP_NAME="Smelt"
BIN_NAME="smelt"              # cargo 产物名
EXEC_NAME="smelt"             # .app 内可执行文件名
BUNDLE_ID="com.zzfn.smelt"

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DIST="$ROOT/dist"
APP="$DIST/$APP_NAME.app"
MACOS="$APP/Contents/MacOS"
RES="$APP/Contents/Resources"

ARCH="${SMELT_MAC_ARCH:-$(uname -m)}"
if [[ "$ARCH" == "$(uname -m)" ]]; then
  RUST_TARGET=""
  RELEASE_DIR="$ROOT/target/release"
  PI_OUT="$ROOT/target/smelt-agent"
elif [[ "$ARCH" == x86_64 ]]; then
  RUST_TARGET="x86_64-apple-darwin"
  RELEASE_DIR="$ROOT/target/$RUST_TARGET/release"
  PI_OUT="$ROOT/target/$RUST_TARGET/smelt-agent"
else
  echo "✗ 在 $(uname -m) 上打不了 $ARCH 的包：只能打本机架构，或在 Apple 芯片上打 x86_64。" >&2
  exit 2
fi
BIN="$RELEASE_DIR/$BIN_NAME"
DAEMON_BIN="$RELEASE_DIR/smeltd"   # 终端持久化守护（GUI 按同目录寻址拉起）
NOTIFY_BIN="$RELEASE_DIR/smelt-notify" # Agent hooks → smeltd 状态通道
INSTALLER_BIN="$RELEASE_DIR/smelt-installer" # GUI 退出后提交原子 App 交换

BUILD=0
SKIP_DMG=0
for arg in "$@"; do
  case "$arg" in
    --build) BUILD=1 ;;
    --no-dmg) SKIP_DMG=1 ;;
    *)
      echo "✗ 未知参数：$arg" >&2
      echo "  用法：$(basename "$0") [--build] [--no-dmg]" >&2
      exit 2
      ;;
  esac
done

# 只有打 dmg 用 Python：dmgbuild 1.6.7 要求 Python >= 3.10。组装 .app 不需要。
if [[ "$SKIP_DMG" -eq 0 ]]; then
  PYTHON_COMMAND="${SMELT_PYTHON:-python3}"
  if ! PYTHON="$(command -v "$PYTHON_COMMAND")"; then
    echo "✗ 找不到 Python 解释器：$PYTHON_COMMAND" >&2
    echo "  请先运行 brew install python，或设置 SMELT_PYTHON=/path/to/python3.10+" >&2
    exit 1
  fi
  if ! PYTHON_VERSION="$("$PYTHON" -c \
    'import sys; print(".".join(map(str, sys.version_info[:3]))); sys.exit(sys.version_info < (3, 10))')"; then
    echo "✗ 打包 dmg 需要 Python >= 3.10，当前为 ${PYTHON_VERSION}（${PYTHON}）" >&2
    echo "  macOS Command Line Tools 的 /usr/bin/python3 可能仍是 3.9。" >&2
    echo "  请先运行 brew install python，或设置 SMELT_PYTHON=/path/to/python3.10+" >&2
    echo "  本机开发安装用：./scripts/package-mac.sh --no-dmg" >&2
    exit 1
  fi
fi

if [[ "$BUILD" -eq 1 ]]; then
  SMELT_BUILD_VERSION="$("$ROOT/scripts/version.sh")"
  export SMELT_BUILD_VERSION
  echo "▶ 编译 release（v${SMELT_BUILD_VERSION}，${ARCH}）…"
  if [[ -z "$RUST_TARGET" ]]; then
    cargo build --release --bin "$BIN_NAME" --bin smeltd --bin smelt-notify --bin smelt-installer
    echo "▶ 编译 smelt-agent …"
    make -C "$ROOT" smelt-agent
  else
    # target 要装到 rust-toolchain.toml 钉的那一份上：在仓库里不带参数的 toolchain install 装的就是它。
    (cd "$ROOT" && rustup toolchain install && rustup target add "$RUST_TARGET")
    cargo build --release --target "$RUST_TARGET" \
      --bin "$BIN_NAME" --bin smeltd --bin smelt-notify --bin smelt-installer
    echo "▶ 编译 smelt-agent（${ARCH}）…"
    "$ROOT/agent/scripts/build-smelt-agent.sh" --target darwin-x64 --out "$PI_OUT"
  fi
fi

if [[ ! -f "$BIN" ]]; then
  echo "✗ 找不到 ${BIN}，先跑一次：cargo build --release --bin ${BIN_NAME}（或加 --build）" >&2
  exit 1
fi
if [[ ! -f "$DAEMON_BIN" ]]; then
  echo "✗ 找不到 ${DAEMON_BIN}（终端持久化守护），先：cargo build --release --bin smeltd" >&2
  exit 1
fi
if [[ ! -f "$NOTIFY_BIN" ]]; then
  echo "✗ 找不到 ${NOTIFY_BIN}（Agent hook helper），先：cargo build --release --bin smelt-notify" >&2
  exit 1
fi
if [[ ! -f "$INSTALLER_BIN" ]]; then
  echo "✗ 找不到 ${INSTALLER_BIN}（App installer helper），先：cargo build --release --bin smelt-installer" >&2
  exit 1
fi
# 产物架构和要打的不一致（比如 target/ 里留着另一种架构的旧产物）就拒绝，免得 Intel 包里装着 arm64 程序。
if ! file "$BIN" | grep -q "$ARCH"; then
  echo "✗ $BIN 不是 ${ARCH}，加 --build 重新编。" >&2
  exit 1
fi
PI_BIN="$PI_OUT/smelt-agent"
PI_WASM="$PI_OUT/photon_rs_bg.wasm"
if [[ ! -x "$PI_BIN" || ! -f "$PI_WASM" ]]; then
  echo "✗ 缺少 smelt-agent 或 photon_rs_bg.wasm。先 make smelt-agent，或给本脚本加 --build。" >&2
  exit 1
fi
if [[ -d "$ROOT/agent/src" ]]; then
  newer="$(find "$ROOT/agent/src" "$ROOT/agent/skills" "$ROOT/agent/package.json" "$ROOT/agent/bun.lock" \
    "$ROOT/agent/scripts/compile-smelt-agent.ts" "$ROOT/agent/scripts/build-smelt-agent.sh" "$ROOT/scripts/fetch-bun.sh" \
    -type f -newer "$PI_BIN" -print -quit 2>/dev/null || true)"
  if [[ -n "$newer" ]]; then
    echo "✗ smelt-agent 比源码旧（${newer}）。先 make smelt-agent。" >&2
    exit 1
  fi
fi
if ! file "$PI_BIN" | grep -q "$ARCH"; then
  echo "✗ $PI_BIN 不是 ${ARCH}。" >&2
  exit 1
fi

# 版本号以编进程序的为准，Info.plist 才和「当前版本」对得上；不带 --build 时
# （make install）用的是已有的产物，那时编的是什么就是什么，开发构建是 0.0.0-dev。
VERSION="$("$DAEMON_BIN" --version)"
VERSION="${VERSION#smeltd }"
BUILD_NUMBER="${SMELT_BUILD_NUMBER:-$(date -u +%y%j%H%M)}"
[[ "$BUILD_NUMBER" =~ ^[0-9]+$ ]] || { echo "✗ SMELT_BUILD_NUMBER 要是整数：$BUILD_NUMBER" >&2; exit 1; }

# 在临时目录组装。签名校验通过前不碰 dist 里的正式包，失败的半成品不能被
# make install 当成已经打好的 Smelt.app。
mkdir -p "$DIST"
PUBLISHED_APP="$APP"
STAGE_PARENT="$(mktemp -d "$DIST/.package-stage.XXXXXX")"
APP="$STAGE_PARENT/$APP_NAME.app"
MACOS="$APP/Contents/MacOS"
RES="$APP/Contents/Resources"
published=false
cleanup_unpublished_stage() {
  status=$?
  trap - EXIT INT TERM
  if [[ "$published" != true && -n "${STAGE_PARENT:-}" && -d "$STAGE_PARENT" ]]; then
    rm -rf -- "$STAGE_PARENT"
  fi
  exit "$status"
}
trap cleanup_unpublished_stage EXIT INT TERM

publish_signed_app() {
  local next="$DIST/.$APP_NAME.app.next"
  local prev="$DIST/.$APP_NAME.app.prev"
  rm -rf -- "$next"
  mv -- "$APP" "$next"
  if [[ -d "$PUBLISHED_APP" ]]; then
    rm -rf -- "$prev"
    mv -- "$PUBLISHED_APP" "$prev"
  fi
  mv -- "$next" "$PUBLISHED_APP"
  published=true
  rm -rf -- "$prev" "$STAGE_PARENT"
  APP="$PUBLISHED_APP"
  MACOS="$APP/Contents/MacOS"
  RES="$APP/Contents/Resources"
}

echo "▶ 组装 $APP_NAME.app (v$VERSION) …"
rm -rf "$APP"
mkdir -p "$MACOS" "$RES"
cp "$BIN" "$MACOS/$EXEC_NAME"
chmod +x "$MACOS/$EXEC_NAME"
# 守护与 GUI 同目录（GUI 用 current_exe().with_file_name("smeltd") 寻址拉起）。
cp "$DAEMON_BIN" "$MACOS/smeltd"
chmod +x "$MACOS/smeltd"
# hooks 在 GUI 关闭时也要工作，因此启动后会把这份分发物原子同步到
# ~/.smelt/bin/smelt-notify；不能让 hook 直接引用可能被 DMG 覆盖的 App 内路径。
cp "$NOTIFY_BIN" "$MACOS/smelt-notify"
chmod +x "$MACOS/smelt-notify"
# installer 运行前会复制到 ~/.smelt/installer/<attempt-id>/，随后等 GUI 完全退出；
# 绝不能从即将被交换的 Bundle 内直接运行。
cp "$INSTALLER_BIN" "$MACOS/smelt-installer"
chmod +x "$MACOS/smelt-installer"
# smelt-agent 连同 wasm、native/ 整套放 Resources：Contents/MacOS 里每个文件都必须是签过的
# 代码，wasm 签不了。App 只是载体，安装和 GUI 启动时把这一套发布到 ~/.smelt/bin，
# 守护从那里起 Pi。
PI_DIR="$RES/smelt-agent"
mkdir -p "$PI_DIR"
cp "$PI_BIN" "$PI_DIR/smelt-agent"
cp "$PI_WASM" "$PI_DIR/photon_rs_bg.wasm"
chmod +x "$PI_DIR/smelt-agent"
if [[ -d "$PI_OUT/native" ]]; then
  mkdir -p "$PI_DIR/native"
  cp -R "$PI_OUT/native/." "$PI_DIR/native/"
fi
if [[ -d "$PI_OUT/skills" ]]; then
  cp -R "$PI_OUT/skills" "$PI_DIR/skills"
fi
# 自带 JS 插件：预编译为 QuickJS 字节码随 App 签名，启动时零打包加载（crates/smelt/src/plugins/builtin.rs）。
SMELT_BIN="$BIN" "$ROOT/scripts/stage-plugins.sh" "$RES/plugins"
# LICENSE、NOTICE、THIRD_PARTY_LICENSES.txt 放 Resources 根。对外分发（CI 发版）必须带，
# 缺 cargo-about 直接失败；本机 make install 只是自用，没装就跳过。
if [[ -n "${CI:-}" ]] || command -v cargo-about >/dev/null; then
  "$ROOT/scripts/third-party-licenses.sh" "$RES"
else
  echo "⚠ 没装 cargo-about，App 里不带第三方许可证清单；自用可以，对外分发不行（cargo install cargo-about --locked --features cli）" >&2
fi
# 图标（可选）：存在 assets/AppIcon.icns 就带上
ICON_LINE=""
if [[ -f "$ROOT/assets/AppIcon.icns" ]]; then
  cp "$ROOT/assets/AppIcon.icns" "$RES/AppIcon.icns"
  ICON_LINE=$'\t<key>CFBundleIconFile</key>\n\t<string>AppIcon</string>'
fi

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleName</key>
	<string>${APP_NAME}</string>
	<key>CFBundleDisplayName</key>
	<string>${APP_NAME}</string>
	<key>CFBundleIdentifier</key>
	<string>${BUNDLE_ID}</string>
	<key>CFBundleExecutable</key>
	<string>${EXEC_NAME}</string>
	<key>CFBundleVersion</key>
	<string>${BUILD_NUMBER}</string>
	<key>CFBundleShortVersionString</key>
	<string>${VERSION}</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<!-- DTSDKName / DTPlatformName：Xcode 打包会自动注入这两个键，我们手写 .app 没有。
	     部分分发平台用 app_info 解析 mac 包，靠 DTSDKName/DTManufacturerName 判定
	     「这是 macOS 应用」——两者都缺会抛 NotImplementedError: Unkonwn device。
	     补上即可正常识别（值本身只需非空）。 -->
	<key>DTSDKName</key>
	<string>macosx</string>
	<key>DTPlatformName</key>
	<string>macosx</string>
	<key>LSMinimumSystemVersion</key>
	<string>11.0</string>
	<key>NSLocalNetworkUsageDescription</key>
	<string>Smelt uses the local network to connect to development devices and remote sessions.</string>
	<key>NSHighResolutionCapable</key>
	<true/>
	<!-- 声明可打开文件夹：Dock 图标才接受拖入目录（触发 application:openURLs:）。
	     LSHandlerRank=Alternate 避免抢占系统默认的文件夹打开方式。 -->
	<key>CFBundleDocumentTypes</key>
	<array>
		<dict>
			<key>CFBundleTypeName</key>
			<string>Folder</string>
			<key>CFBundleTypeRole</key>
			<string>Viewer</string>
			<key>LSHandlerRank</key>
			<string>Alternate</string>
			<key>LSItemContentTypes</key>
			<array>
				<string>public.folder</string>
			</array>
		</dict>
	</array>
${ICON_LINE}
</dict>
</plist>
PLIST

# 去掉本机 quarantine，方便自测双击打开
xattr -cr "$APP" || true

# 签名。两条路：
#
# 1) Developer ID Application 身份（名字以 "Developer ID Application" 开头）：走可对外
#    分发的完整签名——Hardened Runtime（--options runtime）+ secure timestamp + 授权
#    清单（scripts/entitlements.plist，smelt-agent 用 scripts/jit-entitlements.plist）。
#    这是公证的前置：Apple 要求包里每个 Mach-O 都带 Hardened Runtime。
#
# 2) 自签名（scripts/setup-codesign-identity.sh 生成的 "Smelt Local Signing"）：
#    只解决本机身份稳定，过不了公证。事件总线要正在运行的进程共用同一张证书。
#
# CI 通过 SMELT_CODESIGN_IDENTITY 指定身份（发布时给 "Developer ID Application: … (TEAMID)"）。
# 不设时用本机「Smelt Local Signing」。身份缺失或写成 "-" 时直接失败，不会调用 codesign -。
IDENTITY="${SMELT_CODESIGN_IDENTITY:-Smelt Local Signing}"
if [[ -z "$IDENTITY" || "$IDENTITY" == "-" ]]; then
  echo "✗ 签名身份无效。打包只接受钥匙串里的证书，不接受 ad-hoc（-）。" >&2
  echo "  本机：./scripts/setup-codesign-identity.sh" >&2
  echo "  发布：设置 SMELT_CODESIGN_IDENTITY 为 Developer ID Application: … (TEAMID)" >&2
  exit 1
fi
IDENTITY_NAME="$IDENTITY"
IDENTITY_FOUND=false
if identity_line="$(security find-identity -v -p codesigning | grep -F "$IDENTITY")"; then
  IDENTITY_FOUND=true
  # 钥匙串里有几张同名证书（比如新旧两张 Developer ID）时按名字签会报 ambiguous，
  # 这时用 SHA-1 指纹指定。下面按证书名判断走哪条签名路，所以把指纹换回证书名。
  if [[ "$IDENTITY" =~ ^[0-9A-Fa-f]{40}$ ]]; then
    IDENTITY_NAME="$(sed -n 's/.*"\(.*\)".*/\1/p' <<<"$identity_line" | head -n 1)"
  fi
elif [[ "$IDENTITY" == "Smelt Local Signing" ]] \
  && security find-certificate -c "$IDENTITY" >/dev/null 2>&1; then
  # 自签名没有系统信任链，find-identity 可能不列出，但 codesign 仍能用导入的私钥。
  IDENTITY_FOUND=true
elif [[ "$IDENTITY" =~ ^[0-9A-Fa-f]{40}$ ]] \
  && security find-certificate -a -c "Smelt Local Signing" -Z 2>/dev/null \
    | grep -Fqi "SHA-1 hash: $IDENTITY"; then
  # 自签名证书可能因没有信任链而不出现在 find-identity；按指纹可绕过同名证书歧义。
  IDENTITY_FOUND=true
  IDENTITY_NAME="Smelt Local Signing"
fi
if [[ "$IDENTITY_FOUND" != true ]]; then
  if [[ "$IDENTITY" == "Developer ID Application"* ]]; then
    echo "✗ 未找到 Developer ID 签名身份「${IDENTITY}」。" >&2
    echo "  当前 codesigning 身份清单：" >&2
    security find-identity -v -p codesigning || true
    echo "  自查：1) keychain 已解锁？(security unlock-keychain)" >&2
    echo "        2) Developer ID Application 证书+私钥已导入该 keychain？" >&2
    echo "        3) SMELT_CODESIGN_IDENTITY 与 find-identity 里的 common-name 完全一致？" >&2
    exit 1
  fi
  echo "✗ 未找到签名身份「${IDENTITY}」。" >&2
  echo "  一次性修复：./scripts/setup-codesign-identity.sh" >&2
  exit 1
fi
# Developer ID 的 dmg 没公证的话，下载后 Gatekeeper 照样拦。三个密钥变量都设了就在这里公证；
# 都没设就不公证，交给调用方（自己分发的人可能有别的公证流程），GitHub 发版的 secret 由
# release.yml 把关。只设一部分多半是配错了，直接失败。
# 凭据在签名前就查，别等编完、签完才发现缺。--no-dmg（make install）不出分发件，不公证。
NOTARIZE=0
if [[ "$IDENTITY_NAME" == "Developer ID Application"* && "$SKIP_DMG" -eq 0 ]]; then
  if [[ -z "${SMELT_ASC_KEY_PATH:-}${SMELT_ASC_KEY_ID:-}${SMELT_ASC_ISSUER_ID:-}" ]]; then
    echo "⚠ 没设 SMELT_ASC_KEY_*，这次不公证，dmg 需要另行公证后才能分发。" >&2
  else
    for var in SMELT_ASC_KEY_PATH SMELT_ASC_KEY_ID SMELT_ASC_ISSUER_ID; do
      if [[ -z "${!var:-}" ]]; then
        echo "✗ 公证的 App Store Connect API 密钥不全，缺 ${var}（见 docs/release.md 的「macOS 签名」）。" >&2
        exit 1
      fi
    done
    [[ -f "$SMELT_ASC_KEY_PATH" ]] || { echo "✗ 找不到 SMELT_ASC_KEY_PATH：$SMELT_ASC_KEY_PATH" >&2; exit 1; }
    NOTARIZE=1
  fi
fi

ENTITLEMENTS="$ROOT/scripts/entitlements.plist"
JIT_ENTITLEMENTS="$ROOT/scripts/jit-entitlements.plist"
# 普通 entitlements 只放 library validation 例外。GPUI 的图形/字体栈会在运行时
# dlopen 系统库；Hardened Runtime 默认只允许同 Team 的库。
# smelt-agent 跑 JavaScriptCore，还要 JIT 那一组授权。
# plist 不能带 XML 注释，codesign 的解析器比 plutil 严。
if [[ ! -f "$ENTITLEMENTS" || ! -f "$JIT_ENTITLEMENTS" ]]; then
  echo "✗ 缺少 $ENTITLEMENTS 或 $JIT_ENTITLEMENTS" >&2
  exit 1
fi
sign_one() {
  local entitlements="$1"
  local path="$2"
  if [[ "$IDENTITY_NAME" == "Developer ID Application"* ]]; then
    codesign --force --options runtime --timestamp --entitlements "$entitlements" --sign "$IDENTITY" "$path"
  else
    codesign --force --entitlements "$entitlements" --sign "$IDENTITY" "$path"
  fi
}
if [[ "$IDENTITY_NAME" == "Developer ID Application"* ]]; then
  echo "▶ Developer ID 签名（Hardened Runtime + 时间戳）：${IDENTITY} …"
else
  echo "▶ 自签名（身份：${IDENTITY}，仅稳定权限，过不了公证）…"
fi
echo "  … 签内层：smeltd"
sign_one "$ENTITLEMENTS" "$MACOS/smeltd"
for inner in smelt-notify smelt-installer; do
  echo "  … 签内层：$inner"
  sign_one "$ENTITLEMENTS" "$MACOS/$inner"
done
echo "  … 签内层：smelt-agent"
sign_one "$JIT_ENTITLEMENTS" "$PI_DIR/smelt-agent"
if [[ -d "$PI_DIR/native" ]]; then
  while IFS= read -r -d '' node; do
    echo "  … 签内层：${node#"$RES/"}"
    sign_one "$ENTITLEMENTS" "$node"
  done < <(find "$PI_DIR/native" -type f -name '*.node' -print0)
fi
echo "  … 封 .app（含主程序 ${EXEC_NAME}）"
sign_one "$ENTITLEMENTS" "$APP"
codesign --verify --strict --verbose=2 "$APP"
echo "  ✓ 签名校验通过"
publish_signed_app

if [[ "$SKIP_DMG" -eq 1 ]]; then
  echo ""
  echo "✅ 完成"
  echo "   应用：   $APP"
  exit 0
fi

echo "▶ 打 dmg（定制安装窗口）…"
# 挂载后是一个固定尺寸、带背景箭头的窗口，把 app 拖到「应用程序」即完成安装。
#
# 这些定制（窗口尺寸 / 背景 / 图标坐标）最终只落在卷根目录的 .DS_Store 一个文件里。
# dmgbuild 靠 ds_store + mac_alias 直接把它写出来，全程不碰 Finder，因此本地与 CI
# （headless、没有 Finder 自动化授权）走的是同一条路径——本地打出来什么样，Release
# 就是什么样。旧版靠 AppleScript 指挥 Finder 定制，CI 上做不了只能整段跳过，发出去的
# 一直是没有背景和图标摆位的朴素 dmg。
#
# 换掉 AppleScript 顺带消掉两个旧坑：
#   - 旧脚本认死卷名做定制，撞上同名残留卷（上次没 detach 干净）会把新盘挤成
#     "Smelt 1"、定制悄悄写到旧盘上；dmgbuild 读 hdiutil 返回的真实挂载点，天然没
#     这个问题，那段「清理残留卷」也就不必要了（它还会误弹同名外置盘）。
#   - .DS_Store 由 Finder 异步写盘，旧脚本得轮询等它大小稳定才敢 detach；现在是同步
#     写文件，等待逻辑一并删掉。

# 打包工具链装进独立 venv：不污染系统 python，也绕开 PEP 668 externally-managed
# 限制（CI runner 的 python 多半是 Homebrew 装的，直接 pip install 会被拒）。
#
# venv 位置默认在工作区 dist/ 下（本地开发够用）；CI 上 env-setup.sh 会把
# SMELT_DMG_VENV 指到 $TOOLCHAIN_ROOT 里，跨次构建复用——否则每次 fresh checkout
# 都要从 PyPI 重下 dmgbuild+Pillow，和 Rust/nextest 的缓存策略就不一致了。
#
# PyPI 在国内/部分网络会 ReadTimeout（卡在 mac-alias 等依赖）。支持：
#   PIP_INDEX_URL=https://pypi.tuna.tsinghua.edu.cn/simple ./scripts/package-mac.sh --build
# 未设置时：先官方，失败再自动换清华镜像。
VENV="${SMELT_DMG_VENV:-$DIST/.dmgvenv}"
# 复用判据不只看文件在不在，还要能真的 import：缓存的 venv 在底层 Python 升级/搬走
# 后，它的 python 符号链接会悬空，dmgbuild 一跑就炸。import 通过才算可用。
venv_ok() { [[ -x "$VENV/bin/dmgbuild" ]] && "$VENV/bin/python" -c 'import dmgbuild, PIL' >/dev/null 2>&1; }
if ! venv_ok; then
  echo "  … 准备打包工具链（dmgbuild + Pillow）"
  rm -rf "$VENV"
  mkdir -p "$(dirname "$VENV")"
  "$PYTHON" -m venv "$VENV"
  # 拉长超时，避免默认 15s 被掐断
  export PIP_DEFAULT_TIMEOUT="${PIP_DEFAULT_TIMEOUT:-120}"
  pip_base=( "$VENV/bin/pip" install --upgrade )
  # 用户指定镜像则只走一条；否则官方 → 清华
  if [[ -n "${PIP_INDEX_URL:-}" ]]; then
    echo "  … pip 使用 PIP_INDEX_URL=$PIP_INDEX_URL"
    "${pip_base[@]}" pip
    "${pip_base[@]}" "dmgbuild==1.6.7" "Pillow>=10"
  else
    if ! "${pip_base[@]}" --quiet pip \
      || ! "${pip_base[@]}" "dmgbuild==1.6.7" "Pillow>=10"; then
      echo "  ⚠ 官方 PyPI 失败，改用清华镜像重试 …"
      MIRROR="https://pypi.tuna.tsinghua.edu.cn/simple"
      "${pip_base[@]}" -i "$MIRROR" --trusted-host pypi.tuna.tsinghua.edu.cn pip
      "${pip_base[@]}" -i "$MIRROR" --trusted-host pypi.tuna.tsinghua.edu.cn \
        "dmgbuild==1.6.7" "Pillow>=10"
    fi
  fi
  [[ -x "$VENV/bin/dmgbuild" ]] || {
    echo "✗ 安装 dmgbuild 失败。可手动：" >&2
    echo "  PIP_INDEX_URL=https://pypi.tuna.tsinghua.edu.cn/simple ./scripts/package-mac.sh --build" >&2
    exit 1
  }
  echo "  ✓ dmgbuild 已就绪"
fi

# 背景图：@1x + @2x 合成 retina 多分辨率 tiff，retina 屏上才不糊。
# Pillow 就在上面那个 venv 里，所以这里不再容错——过去是「缺 Pillow 就静默退化成
# 无背景」，而 CI runner 恰恰没有 Pillow，等于永远没背景还不报错。现在直接报错。
BG1="$DIST/.dmgbg.png"; BG2="$DIST/.dmgbg@2x.png"; BG_TIFF="$DIST/.dmgbg.tiff"
rm -f "$BG_TIFF"
"$VENV/bin/python" "$ROOT/scripts/make-dmg-bg.py" "$BG1" "$BG2" >/dev/null
tiffutil -cathidpicheck "$BG1" "$BG2" -out "$BG_TIFF" >/dev/null
rm -f "$BG1" "$BG2"
[[ -f "$BG_TIFF" ]] || { echo "✗ 背景图生成失败，没产出 $BG_TIFF" >&2; exit 1; }

VOL="$APP_NAME"
rm -f "$DIST/$APP_NAME.dmg"

# dmgbuild 内部仍要 attach 一个可写映像来放文件，hdiutil 的挂载/卸载在 runner 上会
# 偶发撞车——v0.4.5 两次发布分别挂在 `create failed - Resource busy` 和 `convert
# failed - Resource temporarily unavailable`，失败在不同步骤，是典型的资源竞争而非
# 固定 bug。竞争面消不掉，用重试兜住。
export SMELT_APP="$APP"
export SMELT_DMG_BG="$BG_TIFF"
export SMELT_VOL_ICON="$ROOT/assets/AppIcon.icns"
built=0
for attempt in 1 2 3; do
  if "$VENV/bin/dmgbuild" -s "$ROOT/scripts/dmg-settings.py" "$VOL" "$DIST/$APP_NAME.dmg"; then
    built=1
    break
  fi
  echo "  ⚠ 第 ${attempt}/3 次打 dmg 失败（多半是 hdiutil 挂载竞争），3s 后重试 …"
  hdiutil detach "/Volumes/$VOL" -force >/dev/null 2>&1 || true
  sleep 3
done
rm -f "$BG_TIFF"
[[ "$built" == 1 ]] || { echo "✗ dmg 打包连续 3 次失败" >&2; exit 1; }

# 公证只提交 dmg 一次：Apple 会连里面的 .app 和每个内层二进制一起登记，所以 dmg
# 和 dist/Smelt.app 都能钉上票据。钉了票据，离线首次打开也能过 Gatekeeper；
# 应用内更新的 Smelt.app.zip 是从钉好票据的 dist/Smelt.app 压的。
if [[ "$NOTARIZE" -eq 1 ]]; then
  DMG="$DIST/$APP_NAME.dmg"
  echo "▶ 签 dmg …"
  codesign --force --timestamp --sign "$IDENTITY" "$DMG"
  echo "▶ 提交公证（通常几分钟）…"
  notary_auth=(--key "$SMELT_ASC_KEY_PATH" --key-id "$SMELT_ASC_KEY_ID" --issuer "$SMELT_ASC_ISSUER_ID")
  # 不看退出码：被拒（Invalid）时 notarytool 也可能返回 0，以 JSON 里的 status 为准。
  # --timeout：Apple 排队时 --wait 会一直等，不设上限 CI 要挂到 job 超时；等超时 status 是
  # In Progress，下面当没通过处理。
  notary_result="$(xcrun notarytool submit "$DMG" "${notary_auth[@]}" --wait --timeout 30m --output-format json)" || {
    echo "✗ 提交公证失败：$notary_result" >&2
    exit 1
  }
  notary_status="$(plutil -extract status raw -o - - <<<"$notary_result")"
  if [[ "$notary_status" != "Accepted" ]]; then
    notary_id="$(plutil -extract id raw -o - - <<<"$notary_result" || true)"
    echo "✗ 公证没通过（${notary_status}）。Apple 给的日志：" >&2
    [[ -n "$notary_id" ]] && xcrun notarytool log "$notary_id" "${notary_auth[@]}" >&2 || true
    exit 1
  fi
  xcrun stapler staple "$DMG"
  xcrun stapler staple "$APP"
  spctl --assess --type open --context context:primary-signature --verbose=2 "$DMG"
  spctl --assess --type execute --verbose=2 "$APP"
  echo "  ✓ 公证通过，票据已钉到 dmg 和 .app"
fi

echo ""
echo "✅ 完成"
echo "   应用：   $APP"
echo "   分发件： $DIST/$APP_NAME.dmg"
