# MCP 插件

> 状态：设计中（2026-12-22）。本文先定插件清单格式；安装、市场、删内置预设见文末「还没定」。

能力库里写死的 MCP 预设（Figma、REA、Agent360 Browser MCP、Playwright、Chrome DevTools）移出 App，改成插件市场里的 MCP 插件。一个 MCP 插件只提供一个 MCP 服务器，没有界面：要么自带服务器代码，要么是一个远程 HTTP 地址。装上就能用，第一次用时不下载任何东西。

能力库「已配置」那一栏（启停、登录、移除、勾给智能体）留在 App 里，管所有装上的服务器，不管是插件装的还是用户手写的。

## 清单

清单还是 `smelt-plugin.json`，多一个 `mcp` 字段。自带代码的：

```json
{
  "id": "ai.smelt.mcp.playwright",
  "name": "Playwright",
  "version": "1.0.0",
  "description": "用 Playwright 驱动你已登录的 Chrome：打开页面、点击、填表、截图",
  "mcp": {
    "server": "playwright",
    "run": "server/cli.js",
    "config": {
      "args": ["--extension"],
      "description": "Browser automation with Playwright in the user's own signed-in Chrome via the Playwright extension: navigate, click, type, fill forms, read accessibility snapshots, take screenshots and inspect console and network",
      "exposure": "deferred"
    },
    "on_remote_desktop": {
      "args": ["--cdp-endpoint", "http://127.0.0.1:9222"],
      "description": "Browser automation with Playwright in the always-on Chrome on this machine's remote desktop, keeping its signed-in sessions: navigate, click, type, fill forms, read accessibility snapshots and take screenshots. A person can watch and take over the same browser from the remote desktop"
    },
    "extension_url": "https://chromewebstore.google.com/detail/playwright-extension/mmlmfjhmonkocbjadbfplnigmagldckm"
  }
}
```

远程 HTTP 服务器没有 `run`，地址写在 `config` 里：

```json
{
  "id": "ai.smelt.mcp.figma",
  "name": "Figma",
  "version": "1.0.0",
  "description": "读 Figma 链接里的画板、组件和变量，按设计稿生成代码",
  "mcp": {
    "server": "figma",
    "config": {
      "url": "https://mcp.figma.com/mcp",
      "oauth": { "clientName": "Claude Code" },
      "description": "Figma designs: read frames, components, variables and screenshots from Figma links, and generate code that matches the design",
      "exposure": "deferred"
    }
  }
}
```

`id`、`name`、`version`、`description` 和别的插件一样，`description` 给人看，市场和能力库里显示。`id` 不用 `smelt.` 开头：市场把 `smelt.` 开头的 id 当成「替换自带的功能」。

`mcp` 的字段：

| 字段 | 类型 | 必需 | 说明 |
| --- | --- | --- | --- |
| `server` | `string` | 是 | 服务器名：`mcp.json` 里的键，也是工具名前缀 `mcp__<server>__`，智能体勾选时记的也是它。小写字母、数字和 `-`，`-` 不在头尾、不连写。Pi 认 `[A-Za-z0-9_-]`，但只差在 `-` 和 `_` 上的两个名字会撞，所以只留 `-`。一台机器上不能有两个同名服务器 |
| `run` | `string` | 见下 | 用 App 自带的 Bun 跑的入口，插件目录里的相对路径，不能出插件目录 |
| `config` | `object` | 是 | Pi `mcp.json` 里的一条，格式见 Pi 的 [mcp.schema.json](https://pi.dev/schemas/mcp.schema.json)。原样写进去，只按下面的规则补命令 |
| `on_remote_desktop` | `object` | 否 | 装了远程桌面的机器上，用它里面的字段整个替换 `config` 的同名字段（`args` 是整组换，不是追加） |
| `extension_url` | `string` | 否 | 要配套装的浏览器扩展的商店页。装完插件后提示用户去装 |

`run` 和 `config.url` 二选一，两样都写或都不写都算错。

### 有 `run` 时写进 `mcp.json` 的条目

Smelt 按 `config` 生成，作者不写 `command`：

| 字段 | 值 |
| --- | --- |
| `command` | `~/.smelt/bin/smelt-agent` |
| `args` | `["--no-install", "<插件目录>/<run>", ...config.args]` |
| `env` | `{ "BUN_BE_BUN": "1", ...config.env }` |

`config` 里其余字段原样保留。

- `BUN_BE_BUN=1` 让 smelt-agent 当 Bun 用，和现在的预设一样，用户不用装 Node。
- `--no-install` 不能少：Bun 找不到依赖时会自己去 npm 下载。实测 Agent360 没有这个参数时，运行时下载了 `ws` 的可选包 `bufferutil`。
- 不让插件写 `command`：写了就能调用户机器上的 `npx`、`uvx`，又回到运行时下载、依赖用户环境的老路。

`<插件目录>` 是插件包在智能体所在那台机器上解开的位置，见「还没定」。

### 不能和 `mcp` 一起写的

`entry`、`module`、`types`、`requires`、`pages`、`layouts`，以及 `themes/` 目录。MCP 插件只装进运行时那台机器，不在桌面上跑界面；带界面的功能另做一个插件。

## 插件包

发布的包就是构建产物：

```
smelt-plugin.json
server/            服务器代码，run 指向这里面
```

- **原样打包。** 脚本插件发布时会过滤掉 `node_modules`、`tests` 和点开头的文件，MCP 插件不能过滤：服务器的依赖就在 `node_modules` 里。软链照旧不收（实测 REA 去掉 19 个软链照样能跑）。
- **一个包，所有平台通用。** 有原生模块的用 `bun install --production --os='*' --cpu='*'` 把各平台的预编译包都装上。REA 全平台包 33 MB，只带 macOS arm64 是 28 MB。多这几 MB，就不用按平台出包、市场也不用分平台。
- **怎么构建是作者的事。** 纯 JS 能打成单文件的用 `bun build --target=bun`；有可选的动态导入、打不成单文件的，带装好的 `node_modules`。
- **服务器版本跟着插件走。** 升级服务器就是发一个新版本的插件，运行时启动时不再自动改 `mcp.json` 里钉住的版本。

## 内置预设迁过去

2026-12-22 在 macOS arm64 上实测，用 App 自带的 smelt-agent（Bun 1.4.5）。包放在附近没有 `node_modules` 的目录里，HOME 换成干净的临时目录，加 `--no-install` 跑。四个都完成 MCP 握手并列出工具，跑完 Bun 的安装缓存是空的。

| 插件 | `server` | 包里是什么 | 压缩后 | 工具数（插件 / 现在） |
| --- | --- | --- | --- | --- |
| Figma | `figma` | 没有代码，只有地址 | — | — |
| Agent360 Browser MCP | `browser-mcp` | `bun build` 单文件，旁边放它自己的 `package.json`（它启动时读版本号） | 144 KB | 41 / 41 |
| Playwright | `playwright` | `bun build` 单文件 | 1.2 MB | 25 / 25 |
| Chrome DevTools | `chrome-devtools` | 原包，它本来就没有依赖 | 3.4 MB | 46 / 46 |
| REA | `rea` | 装好的全平台 `node_modules` | 33 MB | 207 / 207 |

只测了启动、握手和列工具，和 `agent/scripts/compiled-smoke.ts` 的范围一样。没有真连 Chrome 或扩展去调用工具，REA 用到原生模块的工具也没跑；Windows、Linux 没测。

## 还没定

- **安装：** 装到哪台机器，远程机器怎么拿到包；包在那台机器上放在哪；怎么认出 `mcp.json` 里哪条是哪个插件装的；卸载和更新时保不保留用户改过的启停。
- **市场：** MCP 插件原样打包，按 `mcp` 字段走装到运行时的流程。
- **删内置：** 预设表和预设文案、`pi.mcp.add_preset`、启动时升版本、SDK 的 `piMcpPresets`、`smelt mcp presets`；smelt-agent 去掉 Agent360 和 Playwright。
- **Bun 版本：** 插件里的服务器跑在 App 自带的 Bun 上。自带 Bun 升到 1.5 后，REA 才能升 6.8（它要 Node ≥ 26.12.1，Bun 1.4.5 自报 26.3.0，1.5.0 自报 26.12.1）。到那时市场得知道目标机器的 Bun 版本，不然旧 App 会装上起不来的 REA。等真要发需要新 Bun 的插件时，再在清单里加最低版本。
