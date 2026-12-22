# MCP 插件

> 状态：施工中（2026-12-22）。清单格式、运行时安装、5 个插件包已做，内置预设已删；市场见文末「还没定」。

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
| `env` | `{ ...config.env, "BUN_BE_BUN": "1" }` |

`config` 里其余字段原样保留。

- `BUN_BE_BUN=1` 让 smelt-agent 当 Bun 用，和现在的预设一样，用户不用装 Node。插件改不掉它，改了 smelt-agent 就不当 Bun 用了。
- `--no-install` 不能少：Bun 找不到依赖时会自己去 npm 下载。实测 Agent360 没有这个参数时，运行时下载了 `ws` 的可选包 `bufferutil`。
- 不让插件写 `command`：写了就能调用户机器上的 `npx`、`uvx`，又回到运行时下载、依赖用户环境的老路。

`<插件目录>` 是插件包在智能体所在那台机器上解开的位置，见「安装」。

### 不能和 `mcp` 一起写的

`entry`、`module`、`types`、`requires`、`pages`、`layouts`，以及 `themes/` 目录。MCP 插件只装进运行时那台机器，不在桌面上跑界面；带界面的功能另做一个插件。

## 插件包

发布的包就是构建产物：

```
smelt-plugin.json
server/            服务器代码，run 指向这里面
```

- **原样打包。** 脚本插件发布时会过滤掉 `node_modules`、`tests` 和点开头的文件，MCP 插件不能过滤：服务器的依赖就在 `node_modules` 里。软链照旧不收（实测 REA 去掉 19 个软链照样能跑）。
- **一个包，所有平台通用。** 有原生模块的用 `bun install --production --os='*' --cpu='*'` 把各平台的预编译包都装上。REA 6.7.0 实测全平台包 33 MB、只带 macOS arm64 是 28 MB：多这几 MB，就不用按平台出包、市场也不用分平台。
- **怎么构建是作者的事。** 纯 JS 能打成单文件的用 `bun build --target=bun`；有可选的动态导入、打不成单文件的，带装好的 `node_modules`。
- **服务器版本跟着插件走。** 升级服务器就是发一个新版本的插件，运行时启动时不再自动改 `mcp.json` 里钉住的版本。

## 安装

MCP 插件装在智能体所在的那台机器上：运行时把包解开到 `~/.smelt/mcp/<插件 id>/`，再把生成的条目写进那台机器的 Pi `mcp.json`。之后它就是一台普通的服务器，在能力库里启停、登录、勾给智能体。

- **运行时方法 `pi.mcp.install { archive }`**：`archive` 是那台机器上的 tar.gz 插件包，包里是相对路径、没有外层目录（`tar -czf 包 -C 插件目录 .`）。只解普通文件和目录，软链、硬链不收，跑出插件目录的路径整个包拒收。成功后返回新的 Pi 配置快照，并推 `pi_config.changed`。装到远程机器时，调用方先用 `fs.write`（`encoding: "base64"`、`mode: "append"`）分段把包写过去，远程机器不用能访问市场。
- **认得出是哪个插件装的**：`pi.config.get` 里每台服务器带 `plugin: { id, version, extension_url }`，按插件目录里清单的 `server` 对上；`null` 是用户自己写的。能力库据此显示「插件 · id 版本」和「安装扩展」按钮。插件装没装、装的哪个版本，都看这一项，不另记。
- **远程桌面**：装的那一刻看这台机器有没有远程桌面，决定用不用 `on_remote_desktop`。之后才装远程桌面的，重装一次插件。
- **更新**：装新版本就是再装一次。插件目录整个换掉、条目重新生成，只留用户的停用（`enabled: false`）。新版本不能改 `server`：智能体勾选、登录都按服务器名记，改名就成了另一台服务器，要先删旧的。
- **同名服务器**：一个服务器名只能由一个插件提供，另一个插件已经提供了就拒装。`mcp.json` 里同名、不是插件装的条目（如旧版 App 的内置预设加的）直接换掉；智能体的勾选按名字记，换完照旧有效。
- **卸载**：就是在能力库删这台服务器（`pi.mcp.remove`）。顺序是先清智能体勾选，再删插件目录，最后删条目；中途失败时服务器还在列表里，再删一次即可。删目录时先整个挪进隐藏的临时目录再删，不会留下删到一半、还被当成装着的目录。
- **命令行**：`smelt mcp install <包>`，公开版没有市场，用它手动装。

## 原内置预设

App 不再带 MCP 预设：预设表、`pi.mcp.add_preset`、`smelt mcp presets` / `add`、`smeltd mcp add`、启动时升钉住的版本、SDK 的 `piMcpPresets`、smelt-agent 里编进去的 Agent360 和 Playwright（`smelt-agent mcp-server`）、`bun x` 的缓存目录都删了。旧版加过这些预设的条目还留在 `mcp.json` 里：用 `bun x` 的照旧能起（第一次会重新下载），指向 `smelt-agent mcp-server` 的起不来，装对应插件会把它换掉。`install.sh --with-desktop` 不再自动加 Playwright。

5 个预设各做成一个插件包，源码先不进这个仓库：清单照搬预设的配置，带代码的用钉住上游版本的 `package.json` 和 `bun.lock` 构建，输出插件目录（市场发布这个）和同名 `.tar.gz`（`smelt mcp install` 装这个）。

2026-12-22 在 macOS arm64 上实测：用 Bun 1.5.0 的 smelt-agent，HOME 换成干净的临时目录，起一个运行时、用 `smelt mcp install` 装上 5 个包，再跑 Pi 的 `mcp list`。全部按 `mcp.json` 连上，没有下载任何包（`~/.bun` 都没建）。

| 插件 | `server` | 包里是什么 | 压缩后 | 装好后 | 工具数 |
| --- | --- | --- | --- | --- | --- |
| Figma | `figma` | 没有代码，只有地址 | 1 KB | 4 KB | 要登录 |
| Agent360 Browser MCP | `browser-mcp` | `bun build` 单文件，旁边放它自己的 `package.json`（它启动时读版本号） | 152 KB | 704 KB | 41 |
| Playwright | `playwright` | `bun build` 单文件 | 1.2 MB | 6.7 MB | 25 |
| Chrome DevTools | `chrome-devtools` | 原包，它本来就没有依赖 | 3.4 MB | 17 MB | 46 |
| REA 7.2.0 | `rea` | 装好的全平台 `node_modules`，大头是 `rea-agents` 自己（229 MB） | 52 MB | 238 MB | 288 |

- REA 的可选依赖 `frida` 的安装脚本（安装时下载原生模块）被 Bun 默认拦下，原来的预设用 `bun x` 装也一样，行为不变。
- 只测了启动、握手和列工具，没有真连 Chrome 或扩展去调用工具，REA 用到原生模块的工具也没跑；Windows、Linux 没测。

## 还没定

- **市场：** MCP 插件原样打包；安装时选装到哪台机器，下载、传过去、调 `pi.mcp.install`，装完提示配套扩展和勾给智能体。
