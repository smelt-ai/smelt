# 发版

推 `v*` tag 触发 `.github/workflows/release.yml`。各平台并行出包，全部成功后由 `publish` 一次建好 GitHub Release、
传齐产物（iOS 例外，传到 TestFlight）。任何一个平台失败就不发，一键安装、运行时升级、应用内更新都不会看到缺包的
版本；修好或在 Actions 里重跑失败的 job，`publish` 会接着跑。GitHub 的 macOS runner 紧张时 job 会因为排不到机器被放弃，
这种失败由 `rerun-unacquired.yml` 自动重跑（同一次运行最多两次），不用手动点。

macOS、Windows、Linux 发版不读缓存，每次从头编（Android 读 CI 在 main 上存的那份，见 `ci.yml` 的 android-build）。
macOS 两种架构各 120 分钟上限，公证另有 30 分钟上限。只在发版时读的缓存在仓库
10GB 的缓存池里总是最先被挤掉，为保住它要在 main 上预热、每家只留一代、存前瘦身，一路补下去。代价是 mac 每次多编
半小时左右（arm64 从头编 45 分钟、读到缓存 16 分钟），整个 job 一小时上下，和 Windows 冷编（40 到 65 分钟）相当，
发版最多慢 20 分钟左右。Intel 版在 Apple 芯片的机器上交叉编译，从头编 51 分钟；Intel 机器上要 80 分钟到三个多小时。

| 产物 | job | 说明 |
|---|---|---|
| `Smelt.dmg`、`Smelt.app.zip`（arm64）；`Smelt-x86_64.dmg`、`Smelt-x86_64.app.zip`（Intel） | `build`（都在 Apple 芯片的 macos-26 上，Intel 版由 `SMELT_MAC_ARCH=x86_64` 交叉编译） | `make dist-build`，Developer ID 签名并公证，见下面的「macOS 签名」。`.app.zip` 给桌面应用内更新用，应用按自己的架构找文件名；arm64 不带架构后缀是为了让已装好的旧版照样能更新，不要改名 |
| `smeltd-<版本>-linux-{x86_64,aarch64}.tar.gz`、`install.sh` | `linux` | 两种架构各自原生构建 |
| `Smelt-<版本>-android-arm64.apk` | `android` | 正式签名（`SMELT_ANDROID_*` secrets），没配签名直接失败 |
| `smelt-<版本>-windows-x86_64-setup.exe` | `windows` | Inno Setup 安装程序，`smelt.exe`、`smelt.com`、`smeltd.exe`、`smelt-notify.exe`、`smelt-agent.exe` 装在同一个目录。第一版不签名，见下面的「Windows」 |
| iOS 构建（TestFlight） | `ios`（xcode-27 镜像：App Store 要求当前大版本的 iOS SDK） | 传到 App Store Connect，处理完自动发给 TestFlight 内部测试组，不挂 Release。签名见下面的「iOS 签名」 |
| `SHA256SUMS` | `publish` | 覆盖上面全部产物和 `install.sh`，一键安装、运行时升级、应用内更新都按文件名找自己那一行核对 |

## 许可证文件

macOS、Linux、Windows 三种包都带 `LICENSE`、`NOTICE`、`THIRD_PARTY_LICENSES.txt`（macOS 在 `Smelt.app/Contents/Resources`，
另两种在包的根目录），由 `scripts/third-party-licenses.sh` 在打包时生成。第三方清单有三段：Rust 依赖（cargo-about）、
编进 smelt-agent 的 npm 依赖（`agent/scripts/third-party-licenses.ts`）、Bun 运行时。允许的许可证只认 `deny.toml`
的 `[licenses] allow`。CI 里的 Linux、Windows 和 macOS arm64 job 用 `taiki-e/install-action` 装 cargo-about，macOS Intel（`x86_64`）用 `cargo install cargo-about --locked --features cli`；本机要对外发包就先
`cargo install cargo-about --locked --features cli`，没装时 `make install` 只是跳过并提示。手机端（APK、iOS）还没带，另做。

## 发版步骤

版本号只在 tag 上，代码里不写（`Cargo.toml` 固定 `0.0.0`）：打包时从 tag 算出版本号编进程序，见下面的「版本号」。
发版就是打 tag，统一用 `scripts/release.sh` 取号：

```sh
scripts/release.sh --rc        # 预发布：2026.1023.0-rc.1，已有进行中的 rc 就 rc.2、rc.3…
scripts/release.sh             # 正式版：有进行中的 rc 就去掉 -rc.N 发它，否则取今天的新号
scripts/release.sh --dry-run   # 只看会取到哪个号
```

脚本在本地 `main` 的当前提交上打 tag，不改文件、不提交，最后打印推送命令（`git push <远端> v<版本>`），确认后自己推。
本地 `main` 必须和 GitHub 上的一致：`main` 只经 PR 进提交，规则集要求 `ci-ok` 通过、管理员也不能绕过，本地领先的
提交推不上去，要先开 PR 合进去。发版流水线自己会完整构建一遍。

tag 带 `-` 后缀就发成预发布：不会成为 Latest，Linux 一键安装默认也不会装它（要装得设 `SMELT_VERSION`）。

## 发布说明

由 `publish` job 的「Release notes」步骤生成，不用 GitHub 默认的起点（它往回找上一个正式版，而 v0.6.6–v0.6.14
不在现在 main 的历史上，会一路退回 v0.6.5，把早就发过的 PR 再列一遍）。起点按版本号往前找第一个是本次祖先的 tag：
预发布从上一个 tag（含 rc）算起，正式版从上一个正式版算起，所以正式版的说明涵盖它之前所有 rc 的改动。

## 版本号

按日期取号，格式 `YYYY.MDD.N`：

- `YYYY` 四位年份；`MDD` 是月份接两位日期（10 月 23 日是 `1023`，1 月 3 日是 `103`）；`N` 是当天第几个版本，从 `0` 起。
  例：`2026.1023.0`、同一天再发 `2026.1023.1`。
- `MDD` 不补成四位：版本号要是合法的 semver，各段不能有前导零（`0103` 会被拒）。月份在前、日期固定两位，所以
  不同日子不会撞号，数值大小也和日期先后一致。
- 日期就是打 tag 那天。当天的 rc 接着发 `-rc.N+1`，当天发正式版就沿用 rc 的号、只去掉 `-rc.N`；前几天没发完的
  rc 不再接着用旧日期，不管再发 rc 还是正式版都取今天的新号（`2026.1026.0-rc.2` 隔天再发是 `2026.1027.0-rc.1`）。
- 版本号只表示先后，不表示兼容：桌面和运行时兼不兼容看控制协议版本，不看它。v0.9.1 之后改用这套，
  数值上 `2026.x` 比 `0.9.x` 大，运行时「只升不降」和自动更新都照常。

版本号不写在代码里，打包时由 `scripts/version.sh` 从 git tag 算出，经环境变量 `SMELT_BUILD_VERSION` 在编译时编进程序
（`crates/smelt-version`）。`Cargo.toml` 的 `version` 固定 `0.0.0`，发版不改它，也就没有「改版本号」的提交。

- 提交正好是发版 tag `v<版本>`：版本号就是 `<版本>`，如 `2026.1027.0-rc.1`。发版流水线直接把 tag 名传进
  `SMELT_BUILD_VERSION`。
- tag 之后的提交：最近的发版 tag 加 semver 构建信息 `+g<提交>`，如 `2026.1027.0-rc.1+g32c3172`。同一个 tag 之后打的包
  各不相同，能直接对回代码。比新旧时不看 `+` 后面。运行时本身是 `<版本>+g…` 时，不会被「升」回 `<版本>`。
- 桌面请远程运行时升级时，升到 GitHub 上最新的发版（桌面自己是预发布版时预发布也算），和桌面的版本号无关：
  自己分发桌面的下游（用 `SMELT_UPDATE_MANIFEST_URL` 的）版本号可以不是 GitHub 的发版号。
- 只合并本仓库、自己不打 tag 的下游仓库，按最近合进来的本仓库提交算（`scripts/version.sh <提交>`）：合进来的正好是
  发版提交时，打出的包版本号就等于 tag。
- 算不出来（不在 git 仓库里、浅克隆、没有 tag）打包直接失败，不打出版本号是占位值的包。没注入版本号的开发构建
  （`cargo run`、`make build`）显示 `0.0.0-dev`，不参与自动更新。
- `SMELT_BUILD_VERSION` 只管编译时注入；一键安装脚本里指定装哪个版本的是另一个变量 `SMELT_VERSION`。

- 桌面与运行时：上面算出的版本号。macOS 的 `CFBundleShortVersionString` 也是它；`CFBundleVersion` 取打包时的 UTC 时间
  （同 iOS 构建号），纯数字、只增不减。
- Android：versionName 是 tag 去掉 `v`（含 `-rc.N`）；versionCode 是 release 流水线的 `run_number`，逐次递增，
  新包总能覆盖安装旧包。
- iOS：版本号是发版版本号去掉 `-rc.N`（Apple 只认纯数字的 `x.y.z`）：同一次发版的 rc 和正式版共用一个版本号，在
  TestFlight 里靠构建号区分。构建号取出包时的 UTC 时间（`%y%j%H%M`：两位年、一年中的第几天、时、分），只增不减，
  又在 32 位整数以内。见下面的「移动端」。
- `mobile/pubspec.yaml` 里的版本只给本地开发构建用，发布包一律在命令行上传入版本号，不改它。

## 移动端

手机的版本号跟发版统一：手机发布时，版本号就是它出自的那次发版的号。但**不是每次发版都要发手机**。手机能不能连上
运行时取决于控制协议和事件协议的兼容性，跟产品版本号无关。以下情况要发手机：

1. 新运行时不再接受旧手机：例如控制协议的最低支持版本抬高，或事件协议版本升高（旧手机不认识新版本）。
   这种发版桌面、运行时、手机要一起发，而且先等手机过审，或者至少先上 TestFlight，再推 tag，免得用户先升了
   运行时、手机却连不上。
2. 手机自己有新功能或修复。

别的发版只发桌面和运行时，App Store 上的手机留在旧版本，照常能连。手机的版本号会因此跳着走（`2026.1023.0` 之后
直接是 `2026.1105.0`），App Store 只要求递增。

- Android：发版流水线自动出包，跟着每次发版走，见上面的「版本号」。
- iOS：发版流水线的 `ios` job 每次发版都传一个构建到 TestFlight，内部测试组自动收到（组设置里要开着「自动分发」；
  出口合规已在 `Info.plist` 声明，构建不会卡在「缺少合规证明」）。外部测试和上架都要过 Apple 审核，暂时不做；
  要不要提交 App Store 审核，按上面两种情况在 App Store Connect 里手动选构建提交。

  新运行时不再接受旧手机的那种发版要先上 TestFlight 再推 tag，流水线做不到这个顺序，要在本地出包上传。
  `scripts/release.sh` 在本地打好 tag 之后就能出包，不必等推送，按「本地打 tag → 出 iOS 包传 TestFlight → 推送」走。
  推送后流水线会再传一个同版本号的构建，构建号更大，不冲突。在 tag 上执行：

  ```sh
  git checkout v<版本>
  scripts/build-ios.sh --upload   # 出包直接上传；不带 --upload（= make ios）只出 ipa，在 mobile/build/ios/ipa/
  ```

  脚本只在当前提交正好是发版 tag、`mobile/` 和 `crates/` 没有未提交改动时出包，保证包和发版的代码对得上。
  签名用 `mobile/ios/Flutter/SigningDefaults.xcconfig` 里的正式团队和 Bundle ID，导出设置在
  `mobile/ios/ExportOptions.plist`。本地用 Xcode 里登录的账号签名。推送中继地址要先设好环境变量
  `SMELT_PUSH_RELAY_HOST`，见下面的「iOS 签名」，没设脚本不出包。

## Windows

`windows` job 在 `windows-latest` 上 `cargo build --release -p smelt -p smelt-cli -p smeltd --locked`，再用
`agent/scripts/build-smelt-agent.sh` 编 `smelt-agent.exe`（Bun 版本见 `scripts/fetch-bun.sh`，`bun-windows-x64`）。下面这些文件放进暂存目录，
再用 Inno Setup 7（钉 7.1.0、对哈希）按 `scripts/windows-installer.iss` 编成
`smelt-<版本>-windows-x86_64-setup.exe`：

- `smelt.exe`
- `smelt.com`：`smelt-cli.exe` 改名。`smelt.exe` 是 GUI 子系统，命令行子命令在 cmd / PowerShell
  里没有输出；敲 `smelt` 时先找到 `.com`，子命令在它里面跑，不带子命令就拉起 `smelt.exe`
- `smeltd.exe`
- `smelt-notify.exe`
- `smelt-agent.exe`
- Pi 运行要的 `photon_rs_bg.wasm`（以及打出来的 `skills/`、`native/`）
- 内置 JS 插件目录 `plugins/`（由 `scripts/stage-plugins.sh` 暂存；macOS 打包在 `Smelt.app/Contents/Resources/plugins`）

安装程序按用户安装，不要管理员权限，默认装到 `%LOCALAPPDATA%\Programs\Smelt`，建开始菜单项，可选把安装目录
加进用户 PATH（敲 `smelt` 找到 `smelt.com`）。桌面运行时持有命名互斥量 `SmeltDesktop`，安装和卸载开头查到它就
提示先关掉 Smelt。卸载会停掉本机守护（它跑的是 `%USERPROFILE%\.smelt\bin` 里的副本，不在安装目录），数据目录
不删。

桌面在自己旁边找 `smeltd.exe`、`smelt-notify.exe`、`smelt-agent.exe`。安装程序和其它产物一起由 `publish` 传到
Release，校验和写在同一份 `SHA256SUMS` 里。`windows` 不读缓存、每次冷编，40 到 65 分钟。

这一版 exe 和安装程序都不签名。下载后 Windows SmartScreen 可能提示未知发布者，选择仍要运行即可。
桌面的应用内更新认的就是这个安装程序：发布里同时有它和 `SHA256SUMS`、清单里已经有它的校验和，才算这个发布能装。
下载、校验后带 `/VERYSILENT /WAITPID=<桌面 pid> [/RELAUNCH=<桌面 exe>]` 拉起，桌面退出后安装程序覆盖安装，见
`crates/smelt-client/src/updater/windows.rs`。
本机守护可以冷启动。升级是关掉旧进程再拉起新的，终端会话不保留。Release 说明里有同样的一段。

## macOS 签名

发布包用 Developer ID Application 证书签名（Hardened Runtime + 时间戳），再把 dmg 提交 Apple 公证，票据钉到
dmg 和 `Smelt.app` 上，下载后双击就能打开，不被 Gatekeeper 拦。团队和 iOS 同一个（`H3H5ULV8KR`）。
CI 上用这些 repo secrets，缺任何一个 `build` job 都直接失败：

- 一张 Developer ID Application 证书：只有账号持有人（Account Holder）能建。Xcode → Settings → Accounts →
  Manage Certificates → + → Developer ID Application，或在开发者网站 Certificates 里建（选 G2 Sub-CA）。
  建好后在钥匙串里把证书连同私钥导出成 .p12：
  - `SMELT_MAC_DEVID_P12_BASE64`：`base64 -i devid.p12 | pbcopy`
  - `SMELT_MAC_DEVID_P12_PASSWORD`：导出时设的密码

  有效期约一年（现在这张 2027-11-29 到期），到期前建新的、更新这两个 secret。换证书不影响已装的用户：
  Developer ID 包的签发身份认的是团队，不认具体哪张证书。Developer ID 证书团队里数量有限，私钥要离线备份。
- 公证用的 App Store Connect API 密钥：和「iOS 签名」同一把（`SMELT_ASC_API_KEY_*`），不用另建。

本地出一个公证过的 dmg：钥匙串里有上面那张证书，再设好和 `make ios` 一样的密钥变量：

```sh
SMELT_CODESIGN_IDENTITY="Developer ID Application" \
SMELT_ASC_KEY_PATH=~/.private_keys/AuthKey_XXXX.p8 SMELT_ASC_KEY_ID=XXXX SMELT_ASC_ISSUER_ID=… \
  make dist-build
```

三个 `SMELT_ASC_*` 都不设时 `package-mac.sh` 只签名、不公证，给有自己公证流程的分发方用；这样出的 dmg 未经公证不能直接分发。

本机开发（`make install`）照旧用 `scripts/setup-codesign-identity.sh` 生成的自签名身份，不公证。

从自签名换到 Developer ID 的那一版：应用内更新会核对新包和已装的包是同一个签发身份，自签名的老版本认不出
Developer ID 的新包，会报「更新包签发身份与当前 Smelt 不匹配」。老用户要手动下载 dmg 装一次，此后自动更新
恢复正常；系统隐私权限（完全磁盘访问等）也要重新授权一次。这一版的发布说明里写上这件事。

## Android 签名

APK 必须一直用同一把 keystore 签名，否则已装的用户只能卸载重装、数据丢失；应用内更新也装不上去
（系统按签名认是不是同一个应用）。应用内更新认的是 Release 里的 `Smelt-<版本>-android-arm64.apk` 和
`SHA256SUMS` 里它的条目，版本号取自 `--build-name`，见 `mobile/README.md` 的「In-app updates」。keystore 生成于 2026-10-19，
证书 SHA256 指纹 `F3:68:94:C3:7F:AC:49:70:9A:FE:3D:93:41:09:96:36:52:F0:84:DC:32:7E:13:55:8D:DC:3B:6A:79:B3:5D:32`，
存在 repo secrets：`SMELT_ANDROID_KEYSTORE_BASE64`、`SMELT_ANDROID_KEYSTORE_PASSWORD`、`SMELT_ANDROID_KEY_PASSWORD`、
`SMELT_ANDROID_KEY_ALIAS`。原件与密码由维护者离线保管，不进仓库。

本地出正式签名包：照 `mobile/README.md` 的 Release signing 写好 `mobile/android/key.properties`，再

```sh
cd mobile && flutter build apk --release --target-platform android-arm64 \
  --build-name 2026.1023.0 --build-number <比线上大的数>
```

## iOS 签名

自动签名，团队和 Bundle ID 见上面的「移动端」。CI 上没有 Xcode 账号，用 repo secrets 代替：

- App Store Connect API 密钥：导出时用云端托管的分发证书签名，再直接上传。私钥在 Apple，CI 上不放分发证书。
  在 App Store Connect → 用户和访问 → 集成 → 团队密钥里建，权限选 Admin（云端托管证书要这个权限）。
  - `SMELT_ASC_API_KEY_P8`：下载的 `AuthKey_<Key ID>.p8` 的全部内容（只能下载一次）
  - `SMELT_ASC_API_KEY_ID`：Key ID
  - `SMELT_ASC_API_ISSUER_ID`：同一页上方的 Issuer ID
- 一张固定的 Apple Development 证书：归档时要一张本机有私钥的开发证书，不给的话 Xcode 每次用密钥新建一张，
  团队里越攒越多。从钥匙串导出证书和私钥成 .p12：
  - `SMELT_IOS_DEV_CERT_P12_BASE64`：`base64 -i dev.p12 | pbcopy`
  - `SMELT_IOS_DEV_CERT_P12_PASSWORD`：导出时设的密码

  证书一年过期，到期换一张、更新这两个 secret。
- `SMELT_PUSH_RELAY_HOST`：官方推送中继的主机名（只写主机名，不带 `https://`）。它不进仓库，
  `scripts/build-ios.sh` 从这个环境变量取，传给 xcodebuild。放 secret 而不是 variable，是因为公开仓库的
  流水线日志谁都能看，secret 会在日志里被遮掉。本地出包也要先 `export SMELT_PUSH_RELAY_HOST=<主机名>`。

缺任何一个 `ios` job 都直接失败。
