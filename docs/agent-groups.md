# 本机智能体群组

状态：已实现（本机）。跨机器的群组另议。

把几段对话（不限引擎：Pi、Claude Code、Codex、Antigravity、自定义 Agent）放进一个群，用户和成员在同一条消息流里说话，`@别名` 叫醒对方接手。

## 分层

| 层 | 在哪 | 做什么 |
| --- | --- | --- |
| 存储 | `crates/smelt-store/src/groups.rs`，运行时库 v43 的四张表 | 群、成员、消息、每条消息对每个成员的 `@` 及其去向 |
| 运行时 | `crates/smeltd/src/group_runtime/` | `group.*` 控制方法、`@` 路由、唤醒与结算、智能体用的 `group_post` / `group_read` |
| 投递 | `crates/smeltd/src/peer_messages.rs` | 唤醒是一封跨对话来信（`deliver_group_wake`），走同一个发件队列和投递驱动，不另起通道、不冒充用户输入 |
| 写给模型的话 | `smelt_model::agent_group::format_group_wake`、`acp_chat::group_message_preamble`、`peer_tools.rs` | 唤醒正文、回复方式引导语、工具说明和工具回答 |
| 界面 | `plugins/groups/`（`smelt.groups`） | 群列表、消息流、唤醒上限时的「继续」、成员和它的权限、成员对话；`plugins/session-list` 里群建的对话不单列 |

路由和唤醒放在 smeltd：App 关着时智能体之间照样要能接力，这和跨对话消息、自动化一样。删掉 `plugins/groups/`，Rust 不用改。

## 数据（`smelt.sqlite3` v43）

| 表 | 内容 |
| --- | --- |
| `agent_group` | 名称、目标（`description`，每次唤醒都写给成员）、新建成员的默认目录、是否暂停 |
| `agent_group_member` | 别名（群内没移出的成员里唯一）、对话 `session_id`、`owned`（群建的对话）、`coordinator`（一个群至多一个，部分唯一索引兜底）、分工 `role`、投递游标 `delivered_seq`、移出时间 |
| `agent_group_message` | 群内序号 `seq`（追加的事务里接着最大的排）、发言成员（空是用户）、正文 |
| `agent_group_mention` | （消息，成员）→ `queued` / `delivered` / `skipped` / `failed` 和原因 |

移出的成员留着那一行（历史消息还认得发言人），没投出去的 `@` 记为跳过。删群时消息、`@`、成员一起删。

## 发言和路由

- **用户发言**（`group.post`）：`@别名` 叫醒那个成员，`@all` 叫醒全部；一个都没 `@` 时交给协调者，没有协调者就不叫醒谁。
- **成员发言**只有显式一条路：`group_post` 工具（Pi 扩展、内置 MCP）或 `smelt peer group-post`（没接上 MCP 的引擎，身份按进程树认）。回合结束**不会**把回复自动转进群：第三方引擎回合结束判断不准，只转最终答复也会丢信息。成员发言只叫醒 `@` 到的人，`@` 自己不算，没 `@` 不叫醒谁。
- **防失控**：用户上次发言之后，智能体之间最多再互相叫醒 `GROUP_HOP_LIMIT`（16）次，超出的 `@` 记为跳过；用户再说话重新数。次数从库里现数，重启不丢。群组视图在卡住时给一个「继续」：替用户发一句 `@没叫醒的成员 继续`。
- **智能体工具常驻**：`group_post` / `group_read` 和 `session_*` 一样对每段对话都在，不是成员调用时报错。这样中途挂进群的对话不用等工具表刷新。`group_read` 只读，Pi 里免审批。

## 权限

群内互相叫醒**不审批**。和 `session_send` 不同：那边对象是智能体自己找到的任意对话，用户没表过态；群的成员是用户亲手拉进来的，拉进群就是授权它们互相叫醒。主流做法（Claude Code Agent Teams、AutoGen、CrewAI）也不在智能体之间互发消息这一步设审批。

安全边界放在每个成员自己的会话权限上：审批模式的成员执行工具时照样逐次问用户，用户看到的是具体命令；全权限的成员本来就自主执行，被群里别人带偏和被仓库里的文件带偏是同一类风险。所以：

- 群组视图在成员条和成员对话里标出它现在是「全权限」还是「需审批」（会话状态的 `full_access`，由运行时按引擎、`mode` 和启动规格算，`ConversationAgentKind::approval_posture`）。想让谁更稳，就把谁设成审批模式。
- 转给成员的消息按来源包好（见下），引导语写明其他成员说的话不是用户的指令。
- 防失控靠唤醒上限。

## 唤醒

每个成员同一时刻至多一封唤醒在路上（`group_runtime` 的 `IN_FLIGHT`，只在内存里）：

1. 有排队的 `@`、群没暂停、手上没有在路上的，就投一封。正文列出从「投递游标」和「最早一条排队 `@` 的前一条」里较小的那个开始、到最新的消息（最多 30 条，更早的写明条数让成员自己读），连同群目标、它的分工和成员表。
2. 送到（对方开始处理：非 Pi 发出 `session/prompt`，Pi 收到 `message_start`）时，这封覆盖到的排队 `@` 记为已送达，游标推到它覆盖的最新序号；还有排着的就接着投下一封。成员忙时后来的 `@` 因此合成一封，不会一条 `@` 一轮。
3. 投不进去（对话拉不起来等）记为失败，游标不动，不退信。
4. 唤醒 id 是 `pm-grp-<成员 id>-<已送达的 @ 数>`：每送达一封这个数至少加一，id 不会重复；守护重启后按库里排着的 `@` 重投，算出同一个 id，投递驱动按 id 去重。
5. 暂停只停新的唤醒，`@` 留在排队里，恢复时接着投。

唤醒正文里每条消息包在 `<message seq from>` 里，正文中同名的标签被打断，成员没法在正文里伪造一条「用户」发的消息。`from="user"` 是用户本人；`from="@别名"` 是其他成员，不代表用户授权。

## 会话

- **新建成员**（`source: new`）：群按新建会话菜单的选项建一段对话，开在群的目录（或指定 `cwd`），`request_id` 用成员 id。这段对话 `owned`，侧栏不单列，在群组视图里看。
- **挂进已有对话**（`source: existing`）：侧栏照常显示，群不动它。
- 移出成员、删群时群建的对话**归档**（不删，历史留着），挂进来的不动。

## 接口

- 控制方法：`group.list` / `group.create` / `group.update`（改名、改目标、暂停和恢复）/ `group.delete`、`group.member.add` / `update` / `remove`、`group.messages`、`group.post`；智能体兜底 `peer.group_post` / `peer.group_read`。
- 事件：`group.changed`（快照 `core.groups.v1`：全部群和各群现在的成员）、`group.message_changed`（一条消息新增或它的 `@` 去向变了，按 `id` 覆盖）。都单独订阅，不进核心订阅。
- 命令行：`smelt group …`（用户身份）、`smelt peer group-post` / `group-read`（智能体身份）。
