# MCP 插件

> 状态：配置型方案（2026-12-22）。MCP 插件只提供声明式配置（不打包服务器代码），由智能体所在机器的运行时写入 Pi `mcp.json`；本地包拉取走用户默认代理与镜像回退。

能力库里写死的 MCP 预设（Figma、REA、Agent360 Browser MCP、Playwright、Chrome DevTools）移出 App，改成插件市场里的 MCP 插件。一个 MCP 插件只提供一个 MCP 服务器，没有界面，只包含一份 `smelt-plugin.json` 配置清单。

能力库「已配置」那一栏（启停、登录、移除、勾给智能体）留在 App 里，管所有装上的服务器，不管是插件装的还是用户手写的。

## 清单

清单是 `smelt-plugin.json`，多一个 `mcp` 字段。本地命令型（推荐用 App 自带的 Bun 跑钉住版本的 npm 包，用户无需装 Node）：

```json
{
  "id": "ai.smelt.mcp.playwright",
  "name": "Playwright",
  "version": "1.0.0",
  "description": "用 Playwright 驱动你已登录的 Chrome：打开页面、点击、填表、截图",
  "mcp": {
    "server": "playwright",
    "config": {
      "command": "~/.smelt/bin/smelt-agent",
      "args": ["x", "--bun", "@playwright/mcp@0.0.87", "--extension"],
      "env": { "BUN_BE_BUN": "1" },
      "description": "Browser automation with Playwright in the user's own signed-in Chrome via the Playwright extension: navigate, click, type, fill forms, read accessibility snapshots, take screenshots and inspect console and network",
      "exposure": "deferred"
    },
    "on_remote_desktop": {
      "args": ["x", "--bun", "@playwright/mcp@0.0.87", "--cdp-endpoint", "http://127.0.0.1:9222"],
      "description": "Browser automation with Playwright in the always-on Chrome on this machine's remote desktop, keeping its signed-in sessions: navigate, click, type, fill forms, read accessibility snapshots and take screenshots. A person can watch and take over the same browser from the remote desktop"
    },
    "extension_url": "https://chromewebstore.google.com/detail/playwright-extension/mmlmfjhmonkocbjadbfplnigmagldckm"
  }
}
```

远程 HTTP 服务器直接写 `url`：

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
| `server` | `string` | 是 | 服务器名：`mcp.json` 里的键，也是工具名前缀 `mcp__<server>__`，智能体勾选时记的也是它。小写字母、数字和 `-`，`-` 不在头尾、不连写。一台机器上不能有两个同名服务器 |
| `config` | `object` | 是 | Pi `mcp.json` 里的一条，格式见 Pi 的 [mcp.schema.json](https://pi.dev/schemas/mcp.schema.json)。原样写进 `mcp.json` |
| `on_remote_desktop` | `object` | 否 | 装了远程桌面的机器上，用它里面的字段整个替换 `config` 的同名字段（`args` 是整组换，不是追加） |
| `extension_url` | `string` | 否 | 要配套装的浏览器扩展的商店页。装完插件后提示用户去装 |

合成后的 `config` 里，`command` 和 `url` 必须二选一，两样都写或都不写都算错。

- 使用 `command: "~/.smelt/bin/smelt-agent"` + `env: { "BUN_BE_BUN": "1" }` + `args: ["x", "--bun", "<包@版本>", ...]` 时，`smelt-agent` 会自动把启动路径换成当前运行的 `smelt-agent` 可执行文件，并把 `bun x` 缓存隔离到 `~/.smelt/cache/bun-x/<包@版本>`、自动清理一天未用的旧版本，不污染用户 `~/.bun`。
- 也兼容 `npx`、`uvx` 或其他本地命令；包拉取走用户默认代理与 Smelt 镜像回退，不往市场里打包 `node_modules`。

### 不能和 `mcp` 一起写的

`entry`、`module`、`types`、`requires`、`pages`、`layouts`，以及 `themes/` 目录。MCP 插件只装进运行时那台机器，不在桌面上跑界面；带界面的功能另做一个插件。

## 安装

MCP 插件装在智能体所在的那台机器上：运行时把 `smelt-plugin.json` 存到 `~/.smelt/mcp/<插件 id>/smelt-plugin.json`，再把合成后的条目写进那台机器的 Pi `mcp.json`。之后它就是一台普通的服务器，在能力库里启停、登录、勾给智能体。

- **运行时方法 `pi.mcp.install { manifest }`**：`manifest` 是 `smelt-plugin.json` 原文。成功后返回新的 Pi 配置快照，并推 `pi_config.changed`。无论装在本机还是远程机器，都只需一次轻量 RPC，无需传压缩包。
- **认得出是哪个插件装的**：`pi.config.get` 里每台服务器带 `plugin: { id, version, extension_url }`，按 `~/.smelt/mcp/` 里清单的 `server` 对上；`null` 是用户自己写的。能力库据此显示「插件 · id 版本」和「安装扩展」按钮。插件装没装、装的哪个版本，都看这一项，不另记。
- **远程桌面**：装的那一刻看这台机器有没有远程桌面，决定用不用 `on_remote_desktop`。之后才装远程桌面的，重装一次插件。
- **更新**：装新版本就是再装一次。清单换掉、条目重新生成，只留用户的停用（`enabled: false`）。新版本不能改 `server`：智能体勾选、登录都按服务器名记，改名就成了另一台服务器，要先删旧的。写 `mcp.json` 失败时清单退回上一版（首次安装则什么都不留），不会留下和配置对不上的插件目录。
- **同名服务器**：一个服务器名只能由一个插件提供，另一个插件已经提供了就拒装。`mcp.json` 里同名、不是插件装的条目（如旧版 App 的内置预设加的）直接换掉；智能体的勾选按名字记，换完照旧有效。大小写不敏感的卷上（macOS、Windows 默认），`demo.alpha` 和 `DEMO.ALPHA` 是同一个目录，后装的按已装插件拒装。
- **卸载**：就是在能力库或市场删这台服务器（`pi.mcp.remove`）。顺序是先清智能体勾选，再删插件目录，最后删条目；中途失败时服务器还在列表里，再删一次即可。安装和卸载一次只进行一个，删服务器中间不会插进同名的安装。智能体的创建和勾选更新也在这条串行边界里，写勾选时只认 `mcp.json` 里还在的服务器，删掉之后才到的保存不会把旧勾选写回去。
- **命令行**：`smelt mcp install <smelt-plugin.json 或目录>`，公开版没有市场，用它手动装。

## 第一次用

本地命令型的服务器，包在第一次连接时才下载：`smelt-agent x --bun 包@版本` 由 Bun 从 npm 拉（REA 有两百多 MB），之后用 `~/.smelt/cache/bun-x/` 里的缓存。

- 没网、npm 连不上时服务器起不来；远程机器要自己能访问 npm 或镜像。
- 清单只钉最外层包的版本，它的依赖按下载那一刻 npm 的解析来，不同机器、不同时间装到的依赖版本可能不一样。
- 写 `npx`、`uvx` 的插件还要求那台机器装了 Node 或 uv。

## 原内置预设

App 不再带 MCP 预设：预设表、`pi.mcp.add_preset`、`smelt mcp presets` / `add`、`smeltd mcp add`、启动时升钉住的版本、SDK 的 `piMcpPresets`、smelt-agent 里编进去的 Agent360 和 Playwright（`smelt-agent mcp-server`）都删了。

- 旧版加过的条目还留在 `mcp.json` 里：用 `bun x` 的（REA、Chrome DevTools）照旧能起；指向 `smelt-agent mcp-server` 的（Playwright、Agent360）起不来，装对应插件会把它换掉。
- `install.sh --with-desktop` 不再自动加 Playwright。

## 还没定

- **市场：** 安装时选装到哪台机器，把清单原文交给那台机器的 `pi.mcp.install`，装完提示配套扩展和勾给智能体。
