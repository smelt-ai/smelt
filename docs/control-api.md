# smeltd Control API v3

状态：已实现。方法名的真源是
`crates/smelt-runtime-client/src/protocol/control.rs` 的 `define_control_methods!`。
参数和结果类型在 `crates/smelt-model/src/control_api.rs`（`smelt-core` 再导出同一模块，
没有 `smelt-core/src/control_api.rs` 这个文件）。服务端分发在 `smeltd/src/control.rs`。

Control API 是 smeltd 的**版本化短请求协议**，不是 HTTP 服务，也不取代 ACP。
当前 `CONTROL_API_VERSION = 3`，`CONTROL_API_MIN_SUPPORTED_VERSION = 3`
（`crates/smelt-runtime-client/src/protocol/control.rs`）。
它复用 `~/.smelt/smeltd.sock` 的首帧分流，供桌面（含 NSH 插件经宿主桥接）、Mobile、MCP 和 CLI 共享同一份控制契约。

## 边界

smeltd 现有连接有三种不同生命周期，不能为了表面统一塞进同一种 RPC：

| 通道 | 连接生命周期 | 例子 |
|---|---|---|
| Control API | 一次请求、一次响应 | 能力发现、列表、命令 |
| 状态订阅 | 长连接 JSON 事件流 | `event_subscribe` |
| 会话数据流 | 长连接、可能双向、含二进制帧 | `open`、`watch`、ACP stream |

短请求统一使用 `op=control`；`open`、`watch` 和 ACP stream 等长连接继续使用各自的
流式协议，不通过 Control API 转发。

正式状态客户端使用 `op=event_subscribe`、版本化 `SubscribeRequest` 和
`EventClientAuth`。旧 `op=subscribe` 已移除，避免未认证的 legacy 长连接绕过正式
订阅鉴权。

## 请求与响应

请求：

```json
{
  "op": "control",
  "control_version": 3,
  "request_id": "request-abc",
  "method": "system.describe",
  "params": {}
}
```

成功响应：

`system.describe` 的成功响应（daemon 上的新字段都是可选的，`None` 表示运行时早于这个字段）：

```json
{
  "control_version": 3,
  "request_id": "request-abc",
  "status": "ok",
  "result": {
    "control": {
      "current_version": 3,
      "min_supported_version": 3,
      "max_supported_version": 3,
      "methods": ["system.describe", "session.list"]
    },
    "daemon": {
      "version": "2026.1023.0-rc.1",
      "exe_mtime": 0,
      "exe": "/home/me/.smelt/bin/smeltd",
      "pid": 4242,
      "started_at": 0,
      "session_count": 2,
      "agent_event_version": 2,
      "runtime_id": "01HRUNTIME",
      "os": "linux",
      "arch": "x86_64",
      "hostname": "gpu-box",
      "desktop": true,
      "smelt_home": "/home/me/.smelt"
    },
    "events": {
      "protocol_version": 7,
      "projection_version": 1,
      "session_projection_version": 3,
      "session_state_schema_version": 3
    }
  }
}
```

`daemon` 字段：`runtime_id` 是运行时永久身份；`os` / `arch` 来自 `std::env::consts`；`hostname` 是默认机器名；`desktop` 表示这台机器装了远程桌面（`install.sh --with-desktop`）；`smelt_home` 是这台运行时的 `SMELT_HOME`。客户端认智能体 space 不看它，看智能体配置（`agent.host.get`、话题 `agent_host.changed`）里的 `agent_spaces_root`：运行时读出配置时填上，不存库，改配置时忽略；旧运行时不带，那时认不出哪个目录是智能体的 space。`methods` 在真实响应里是完整清单，这里只示意两项。

失败响应：

```json
{
  "control_version": 3,
  "request_id": "request-abc",
  "status": "error",
  "error": {
    "code": "invalid_params",
    "message": "..."
  }
}
```

服务端必须原样回显合法 `request_id`；客户端必须同时校验版本和 ID，不能把并发请求的
响应串线。请求和响应对象会忽略未知字段，允许同一版本增加不影响旧语义的可选字段；
改变既有字段含义、必填性或副作用语义时必须提升协议版本或增加新 method。

`unsupported_version` 可以由服务端当前版本的信封返回，客户端应先识别这类错误再做
响应版本等值校验。它额外携带机器可读的版本范围：

```json
{
  "code": "unsupported_version",
  "message": "...",
  "supported_versions": {
    "min_supported_version": 3,
    "max_supported_version": 3
  }
}
```

## 方法

| method | 性质 | 说明 |
|---|---|---|
| `system.describe` | 只读 | 返回版本范围、方法列表和 daemon 运行信息 |
| `session.list` | 只读 | 返回 smeltd 已发布的终端与 ACP 会话 ID |
| `agent.definition.list` | 只读 | 返回产品智能体定义清单，不是运行中会话 |
| `agent.definition.get` | 只读 | 按 id 读取一条定义 |
| `agent.definition.create` | 有副作用 | 新建定义。可带稳定 `id`；缺省生成 UUID。重复 id 返回 `conflict` |
| `agent.definition.update` | 有副作用 | 按 id 补丁更新；禁止整表覆盖 |
| `agent.definition.delete` | 有副作用 | 按 id 删除。仍被自动化引用时返回 `failed_precondition` |
| `settings.get` | 只读 | 返回运行时的记忆设置，密钥不回显 |
| `settings.update` | 有副作用 | 按 key patch；未知 key 返回 `invalid_params`。外观与记忆设置须分两次提交，混合补丁会被拒绝。外观只交给唯一在线的本机桌面，等它校验、保存和安装后回执；超时或断线时结果未知，可能已生效或稍后生效 |
| `automation.list` | 只读 | 定义清单；webhook 令牌脱敏 |
| `automation.get` | 只读 | 按 id 读取 |
| `automation.upsert` | 有副作用 | 新建或覆盖一条自动化，daemon 分配工作区 |
| `automation.delete` | 有副作用 | 按 id 删除 |
| `automation.set_enabled` | 有副作用 | 幂等设值，不是 toggle |
| `automation.run_once` | 有副作用 | 立即跑一次，不推进定时游标 |

上表是最早一批仍在用的方法，不是全集。同一份 `define_control_methods!` 里还有这些组（只加方法不升 `control_version`；运行时缺某个方法，客户端用到时收到 `MethodNotFound` 再报错）：

| 组 | 方法 |
|---|---|
| 远程与设备 | `remote.config.get` / `remote.config.set` / `remote.status` / `remote.status.wait`（状态和 `known` 不同就回，最多挂 20 秒）；`device.pair_begin` / `device.pair` / `device.list` / `device.revoke` |
| 对端节点 | `peer.list` / `peer.pair` / `peer.update` / `peer.remove` / `peer.link` / `peer.reset`（只收本机，写方法拒绝智能体会话进程树）；本机活跃 ACP 会话跨对话协作兜底 `peer.session_list` / `peer.session_read` / `peer.session_send` / `peer.session_spawn` 和群组发言 `peer.group_post` / `peer.group_read`（只收本机，来源按调用进程树认定，见 `docs/cross-agent-messaging.md`、`docs/agent-groups.md`）；节点之间的 `node.pair`（未配对的连接可调）/ `node.unpair`，跨机器会话消息 `node.peer_deliver` / `node.peer_list` / `node.peer_read`（只收对端节点）。另有长连接 op `forward`：经本机运行时转发到一个对端，见 `docs/cross-machine.md` |
| 提醒与通知 | `attention.mark_read`（`{session_id}`：清这个会话的未读，等批准、等输入、失败这类要处理的不清；变化经 `attention.changed` 推给各端）；`notify.send`（`smelt notify`）；`push.register` / `push.unregister` |
| 会话生命周期 | `new_session.catalog`、`session.create`（对话可带 `cwd`、`title`、`disallowed_tools`，见下面「插件驱动对话」）、`session.delete`（删完进程顺带把它从工作区目录摘掉：终端摘这一格，最后一格或 ACP 会话删整段对话）、`session.complete_files`、`session.agent_bindings`、`session.launch.prepare`、`conversation.create_for_agent`、`conversation.image`、`conversation.prompt_index`（每一问一行摘要，给提问导航；挂起的对话先唤醒）、`conversation.fork_cut`（从某一条分叉的切点，同文本提问的序号按整段对话数）、`conversation.prompt` / `conversation.turn_result`、`subagent.transcript` |
| 工作区与文件 | `workspace.conversation.create` / `update` / `delete` / `archive`、`workspace.project.open` / `close`、`workspace.project.repository.action`、`workspace.workset.create_with_branch` / `rename_preserving_branch` / `inspect` / `finish`、`workspace.rename`（改名的唯一入口，名字写在哪由运行时定，在跑的对话同步给 agent）、`workspace.directory`（只读整份目录；目录只经前面几条单条改动写，改了就推 `workspace.changed` 整份目录；关对话时运行时顺带收掉它的终端和 ACP 会话）；`workspace.browse_dirs`；`project.search` / `project.watch`；`file.open` / `file.save` |
| 文件系统 | `fs.stat`、`fs.read_dir`（一层原样列出，不过滤不排序；读不了报错，不当空目录）、`fs.delete`（`trash: true` 移到废纸篓；带 `expect` 时路径上已不是那个文件就报 `conflict`）、`fs.volume`（所在卷的容量和可用空间）、`fs.known_dirs`（主目录、缓存、临时目录、废纸篓这些位置）、`fs.read` / `fs.write`（字节或 UTF-8，可分段读；写可只新建、追加）、`fs.create_dir`、`fs.rename` / `fs.copy`（目标已存在报 `conflict`，除非 `overwrite`）；`fs.usage.scan` / `fs.usage.children` / `fs.usage.release`（后台统计一个目录下的占用，进度推 `fs.usage.progress`）。路径都要绝对路径，不限在项目里；占用按实际占的块算，硬链接只算一次，不跟符号链接、不跨卷 |
| 跑程序 | `process.run`：`{ program, args?, cwd?, env?, timeout_ms? }` → `{ code, stdout, stderr, timed_out, truncated }`。在那台机器上按登录 shell 环境跑一个程序直到退出，`env` 叠在上面；默认等 30 秒、最多 30 分钟，超时整棵进程树被杀掉，`code` 为空、`timed_out` 为真。stdout、stderr 各最多交回 8 MB。程序或 `cwd` 不存在报 `not_found`。不开 stdin、不推流式输出，要交互用终端 |
| Git | `git.discover`、`git.repo_info`、`git.status`、`git.diff.*`、`git.commit` 等。没有 `git.worktree.*`、`git.is_dirty`。会话目录的当前分支不用查：运行时监听 HEAD，写在会话状态的 `branch` 里推送 |
| 智能体群组 | `group.list` / `group.create` / `group.update`（改名、改目标、暂停和恢复）/ `group.delete`、`group.member.add` / `update` / `remove`、`group.messages`、`group.post`（用户发言）、`group.mention.approve` / `reject`（只收签过名的桌面和已配对的设备）。变化推 `group.changed` / `group.message_changed`，见 `docs/agent-groups.md` |
| 智能体记忆 | 见下面的 `agent.memory.*` 表。另有 `memory.test_embedding` |
| Pi / 额度 | `pi.config.*`、`pi.models.*`、`pi.providers.*`、`pi.mcp.*`、`pi.plugins.*`、`pi.auth.*`（`pi.plugins.remove`、`pi.mcp.remove` 同时清掉这台机器上各智能体对它的勾选；改了配置的调用成功后运行时推 `pi_config.changed`，这个话题只在单独的一条订阅里，见 `smelt-event-protocol` 模块文档）；`quota.get` / `quota.refresh` / `quota.settings.get` / `quota.set_enabled` |
| 其它 | `app.command.list` / `app.command.run`、`agent.space.ensure`、`resource.usage`（守护进程和各会话进程树的 CPU、内存）、`agent.hooks.*`、`agent.cli.inspect` / `agent.cli.install`、`agent.host.get` / `agent.host.apply_edit`、`launch.get` / `launch.replace`、`new_session.pins.*`、`terminal_theme.publish`、`terminal.stage_image`（将客户端图片暂存到运行时临时目录供终端会话引用，返回绝对路径）、`history.*`（`history.delete` 和守护命令 `history_rename` 成功后运行时推 `history.changed`，同 `pi_config.changed` 单独一条订阅；agent 自己写进存档的新会话不推）、`desktop.type_text`、`automation.run_detail` |

### 插件驱动对话

插件起一段对话、以投递的身份往里发话、按投递 id 取那一轮的结果。对话是普通对话：进工作区
目录、在侧栏里，人照样能看、能插话。设计见 `docs/plugin-driven-conversations.md`。

| method | 说明 |
|---|---|
| `session.create` | 对话多三个可选参数。`cwd`：开在这个目录（绝对路径、已存在），和 `project_root` / `workset_id` 二选一。`title`：记成用户起的名字。`disallowed_tools`：agent 不许用的工具，Claude 权限规则写法（`Edit`、`Bash(git push:*)`），由 Claude 自己的权限引擎执行、任何权限模式下都生效；别的 agent 给了回 `invalid_params`；哪些选项能带看 `new_session.catalog` 的 `restrictable_agent_ids`。限制只属于这次拉起的运行时，不落盘 |
| `conversation.prompt` | `{session_id, delivery_id, text, disallowed_tools}`。正在跑就排在这一轮后面，不插进去；挂起的先唤醒、等就绪。同一个 `delivery_id` 再发不会再执行。`disallowed_tools` 必须和运行时现在的完全一样，否则 `failed_precondition`（运行时重启后续上的对话不带限制）。会话不在运行时里是 `not_found` |
| `conversation.turn_result` | `{session_id, delivery_id}` → `{"status": "pending"}`、`{"status": "finished", "outcome", "text"}` 或 `{"status": "unknown"}`（没投过、运行时重启过）。`outcome` 同 ACP 回合结果（`succeeded` / `cancelled` / `interrupted` / `max_tokens` / `max_turn_requests` / `refused` / `failed`），`text` 是这一轮最后一段助手正文。只在内存里，每段对话留最近 32 条 |

一轮结束时会话状态的 `completed_delivery_id` 变成它的投递 id（用户自己说的那轮是空），
结果在推这条状态之前就记好了，订阅方看到自己的 id 去取即可。

### `agent.memory.*`

记忆正文在文件系统，元数据由主守护代写。会话侧的三个方法用会话 id 和 daemon 发给该会话的 capability token 证明身份。设置页的方法按智能体 id 操作两层：`agent`（这个智能体自己的）和 `user`（跨智能体的用户全局记忆）。语义见 `docs/agent-memory.md`。

| method | 说明 |
|---|---|
| `agent.memory.meta` | 读这个会话两层记忆的使用统计和来源 |
| `agent.memory.record_read` | 记下读过哪一条。参数带 `layer` 和 `file` |
| `agent.memory.record_write` | 记下写入。`trust` 是 `trusted` 或 `pending` |
| `agent.memory.list` | 设置页列出某个智能体的两层记忆 |
| `agent.memory.delete` | 删除一条。用户全局层还会从所有智能体里消失 |
| `agent.memory.approve` | 采纳一条待确认记忆 |
| `agent.memory.ensure_dir` | 确保某层目录存在，返回它在那台机器上的路径 |
| `agent.memory.watch` | 关注某个智能体的两层记忆：之后目录里有文件变化，运行时推 `agent_memory.changed`（`agent_id` 为空是用户全局层），客户端据此重取列表。幂等，监听保持到运行时退出 |
| `memory.test_embedding` | 试一次向量检索服务。`api_key` 省略时用已存密钥，响应不回密钥本身 |

CLI：`smelt-cli` 提供 `agent` / `app` / `conversation` / `project` / `worktree` / `history` / `automation` / `mcp` / `pi` / `model` / `quota` / `engine` / `hooks` / `settings` / `notify`（无子命令时桌面 `smelt` 启动 GUI），全部经 Control API 或 smeltd 的 op，不碰库；`smelt plugin`（`check` / `status`）只在桌面 `smelt` 二进制里本地执行，用于检查 NSH 插件。教模型用这组 CLI 的技能（`agent/skills/smelt`）随 smelt-agent 发布，产品智能体勾选了才传给 Pi，不写进 `~/.agents/skills`。无头机器上的安装、配对、中继和 MCP 预设是 `smeltd install` / `smeltd pair` / `smeltd devices` / `smeltd relay` / `smeltd mcp`，不是这组 CLI。

## 版本与重试

1. 服务端接受 `min_supported_version..=max_supported_version` 内的请求，并使用请求版本
   回包；客户端可根据 `unsupported_version.supported_versions` 选择双方共有版本。留在
   同一支持范围内的版本必须保持 method payload 可加性兼容；破坏性变更应新增 method，
   或在提升版本的同时提升 `min_supported_version`，不能假装继续兼容旧 DTO。2026-10-18
   移除 worktree 功能时删掉了 `git.worktree.*`、`git.is_dirty`，`git.repo_info` 只回当前
   分支，版本仍是 1：旧桌面连新运行时，Git 面板调到已删的方法时报错，需要升级桌面。v2 改了 `workspace.load` / `workspace.save`
   的文档形状，同时删掉跨 Agent 消息的 `agent.list` / `agent.send`，两边最低版本都抬到 2。
   v2 → v3：删掉 DeepSeek Harness 之后，`agent.host.get` / `agent.host.apply_edit` 的智能体配置去掉 `native_dsh_profiles`。旧运行时缺这个字段会拒收修改，所以最低版本抬到 3。同一版 `system.describe` 的 daemon 信息增加 `smelt_home`。
   删方法不升版本：只有还在调它的旧客户端受影响，调到时报错，不调它的客户端（手机、Pi）照常连。2026-10 删掉整份读写的 `workspace.load` / `workspace.save` 时版本仍是 3；工作区目录改由 `workspace.conversation.*` / `workspace.project.*` 单条改动、`workspace.changed` 推送整份目录，桌面离了它们读不到目录，靠事件协议的下限（v6 起的运行时都有）保证。同月删掉桌面发布的侧栏菜单（`workspace_menu` 这条守护命令和 `workspace_menu.changed` 话题），手机和守护都改读工作区目录。订阅里带着运行时不认识的话题会被整条拒掉，所以事件总线协议升到 v3（`EVENT_BUS_PROTOCOL_VERSION`），新旧两边在订阅握手时就拿到版本不兼容。之后又删掉远程会话目录：守护命令 `remote_sessions`、`remote_rename_resume`、`acp_create`（后两条早已没人发）和 `remote_sessions.changed` 话题都下线，手机等新建的对话由运行时直接写进工作区目录，事件总线协议升到 v4。命令行这类不订推送的客户端用新增的 `workspace.directory` 读整份目录。再之后会话状态加了 `custom_title`（终端当前那段对话的名字，守护按身份查好推来，取代桌面轮询的 `history.titles`，后者删掉），会话状态严格解码，事件总线协议升到 v5。会话状态又加了 `pending_request`（对话会话正在等的那个审批或选择题的身份，手机指挥台按它判断单据详情还是不是同一个请求），事件总线协议升到 v6。v7 起推送载荷改成宽容读取（规则见 `smelt-event-protocol` 的模块文档），推送加字段不再升版本；相位这类枚举加值和核心订阅加话题会破坏兼容，新增功能的话题应单独订阅；客户端只看 `system.describe` 里 `events.protocol_version` 是否落在自己支持的区间，`projection_version`、`session_projection_version`、`session_state_schema_version` 冻结、不再检查，只为 v6 及更早的客户端照旧报出。按 agent 改启动命令的设置删掉时没有升版：`agent.host.*` 的配置在线上仍带一个恒为空的 `commands`，v3 运行时照常解析，合并时什么都不改。没升级的运行时读得了就照常连：客户端接受事件协议 v6 起的运行时，客户端不看 `system.describe` 的方法清单：运行时缺哪个方法都不拦，用到时照常报错，不为旧运行时另写降级（11-14 起；之前缺任何未登记为可选的方法都判不兼容，2026.1031.0 因缺 `pi.mcp.login_start` 整台被拦）。客户端离了就没法用的新方法，抬控制协议最低版本，不另列必需方法。
2. 调用方必须根据稳定错误码分支，不能解析自然语言文案：参数、授权、目标缺失、前置
   条件、冲突、忙碌和临时不可用分别返回 `invalid_params`、`permission_denied`、
   `not_found`、`failed_precondition`、`conflict`、`busy`、
   `temporarily_unavailable`。无法进一步分类的失败才使用 `operation_failed`。

## 扩展规则

- 新增核心短命令：在共享契约的静态 method 声明中增加一组 Params/Result；该声明同时
  生成能力清单和服务端穷举分发用的 enum，不能另建平行字符串清单。领域逻辑
  必须是可独立测试的函数，由 Control API 直接调用，禁止复制实现。
- 流式能力：继续走独立 op/连接，不伪装成短 RPC。
- 插件调用：桌面 JS/TSX 插件经宿主桥接调用已有核心 method，不为某个插件硬编码专用核心 method。
- 在没有第二个真实调用方前，不引入动态 handler registry、IDL 编译器或新的网络服务。
