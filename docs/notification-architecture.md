# 状态与通知架构

> 定位：当前实现（领域模型、出口规则、扩展约束）。

## 目标

状态描述 agent 当前事实，关注事件描述一次需要告知用户的变化，投递渠道只决定在哪里
展示。三者不得互相代替：

```text
各 provider hook / ACP → AgentEvent v1 生命周期 / v2 会话名
OSC 7501 程序状态根记录（smeltd 扫）──┐
                                      ↓
                               smeltd reducer → DaemonPhase + 会话名 → AgentStatus + AttentionItem
OSC 9/99/777 / BEL（smeltd 扫）──────→ Informational AttentionItem
                                                       ↓
                         smeltd 提醒台账（attention.changed）→ 手机推送 / 桌面 / 手机
```

## 领域模型

- `DaemonPhase`：守护状态通道的细粒度事实。
- `AgentStatus`：UI 三态（要你 / 运行中 / 空闲），由 `AgentStatus::from_daemon_phase` 压缩。未读不占一态。
- `AttentionItem`：一次性关注事件，包含会话、标题、正文和 `AttentionKind`。
- `AttentionKind`：审批、输入、成功、失败、响铃、普通提示。
- `AttentionStore`：手机端投影（`crates/smelt-mobile/src/catalog/projection.rs`）按 session id 保存当前事件、已读状态、行动项解决状态、投递队列和 60 秒去重指纹；桌面端（`crates/plugins/notifications`）直接镜像运行时 `AttentionLedger` 的 `attention.changed` 推送。

`AgentStatus` 不携带未读；`AttentionItem` 不充当持续状态。用户读过一条完成消息后，
会话仍可处于 `Succeeded`，但不应继续显示未读。

## 当前实现

Claude/Grok、Codex、Copilot、Antigravity、Cursor、OpenCode、Kiro v3 的 hook / plugin
事件，以及 Pi 的进程级 extension 事件，先由各自适配规则归一化为版本化 `AgentEvent`；
事件包含生命周期语义以及可用的 tool/agent 身份。Cursor 使用 `~/.cursor/hooks.json`，
OpenCode 使用 `~/.config/opencode/plugins/smelt-notifications.js`（设置 `XDG_CONFIG_HOME`
时跟随该目录），Kiro v3 engine 使用 `~/.kiro/hooks/smelt-notifications.json`；同一 CLI
的默认 v2 engine 不读取该全局 hooks 目录。安装只写本机装了的 agent：它的配置根目录
（`~/.claude`、`~/.grok`、`~/.gemini/config` 等）在才算装了，不替没装的 agent 建目录；
状态也只列这些 agent。Pi 快捷终端由 smeltd 进程级注入随应用打包的
`--extension`，不修改用户 `~/.pi` 配置；扩展用 `agent_start` / `tool_execution_*` /
`agent_settled` 上报运行、工具和最终完成状态，其中 `agent_settled` 保证自动重试、压缩重试
和排队 follow-up 尚未结束时不会提前报完成。Pi 的原生 RPC 对话驱动和其它以 ACP 方式启动的
Agent 直接提供结构化状态，不重复注入终端桥。smeltd reducer 统一维护 phase，审批和输入
等待保持粘性，只有对应工具完成、新 prompt 或明确回合终态才能解除，避免并行子任务消息覆盖。
helper 每个事件只发送一次向后兼容的 `state + event` 信封：新 daemon 读取完整 event，
旧 daemon 忽略 event、读取 phase。helper 等 reducer 提交确认后才退出，不按超时重放同一
事件。provider 的同步 hook 因此把生命周期顺序延伸到 daemon。占用意图是
`Occupancy` 枚举：元数据不改相位，`OpenTurn`/`ResumeWork` 打开或重开回合，
`Progress`/`Wait`/`Finish` 不能把已关闭的回合重开。旧纯 phase 载荷仍可读取，
但终态后保守保持终态。

`AgentEvent v1` 覆盖会话开始/结束、用户提交、工具开始/成功/失败、审批、用户输入、
子任务开始/结束、回合成功/失败；这些既有生命周期事件继续按 v1 发送。v2 只新增纯元数据
事件 `SessionTitleChanged`：它更新 provider 发布的权威标题，但不改变 phase、`phase_since`、
等待状态或回合权限。新 reducer 同时接受 v1/v2；标题事件的旧 daemon 兼容 phase 为 null，
不会把一次改名误判成 Idle。

`PromptSubmitted` 可附带由首条用户请求压缩出的 `conversation_title`：它只在 provider
尚未给出语义标题时充当本地兜底，不混入 `pending_question`。显式改名走 ACP `session_title`
或 `SessionTitleChanged`，不走 OSC。

Claude 不发改名事件，helper 在 SessionStart / UserPromptSubmit / Stop 的生命周期事件之后
补发一条 `SessionTitleChanged`：`/rename`、`--name` 起的名优先（hook 的 `session_title`，
Stop 不带就读转录里最新的 `custom-title`），其次是 Claude 生成的标题（转录里最新的
`ai-title`，hook 里没有）。转录只读末尾一段；这两种记录不在公开文档里，认不出就不发，
会话名留在首条 prompt。生命周期事件先发，标题之后才查，hook 超时只会丢标题。

Codex 和 Antigravity 的 hook 也不带标题，名字在它们自己的 SQLite 里：Codex 在
`$CODEX_HOME/state_<N>.sqlite` 的 `threads`（先 `name`，再 `title`，同 cmux 的
`CodexNativeTitleStore`），SessionStart / UserPromptSubmit / Stop 时查；agy 在
`conversation_summaries`，PreInvocation / Stop 时查。都是只读打开、碰到锁最多等 250ms，
没读到就等下一次 hook。窗口标题（OSC 0/2）里混着状态（Codex 等批准时是
`[ ! ] Action Required | …`），不拿来当会话名。

Claude 的子智能体默认在后台跑，派出去后主回合马上 Stop。Stop 带的 `background_tasks` 是
此刻在跑的任务快照：里面还有 `subagent` / `workflow` 时，这次 Stop 翻成带「后台还有 N 个
子任务在跑」的工具完成，不算回合完成；子智能体跑完会把主回合叫醒，快照为空的那次 Stop 才
是完成。只看快照，不配对 SubagentStart/Stop（TaskStop 停掉的不发 SubagentStop）。后台
shell、monitor、teammate 会一直挂着，不计入。用户在任务面板手动停掉子智能体时 Claude 什么
事件都不发，要等下一次 Stop 才对上。会报 OSC 7501 的 Claude 版本以 7501 为准（见下），
这一条只给不报的版本兜底。
provider 工具名只在适配层用于把原始 hook 判定为这些稳定语义之一，不进入 UI 的状态判断
逻辑。

结构化 hook/OSC 7501/ACP 由 smeltd 写入运行时提醒台账（手机端经 `apply_daemon_transition` 投影到 `AttentionStore`）。终端 OSC 标题不进入
会话名；会话尚未收到有效结构化事件时，OSC 9/99/777 和 BEL 可以翻译成信息性
`AttentionItem`，但绝不能改变 phase 或伪造完成。结构化事件一旦接通，低可信终端通知永久
退出该会话的 agent 通知链路，避免重复投递。

OSC 9/99/777 由 smeltd 在 PTY 输出泵里扫（alacritty 不解析），会话没有结构化事件时发
`terminal.notification`，桌面收到后进同一个 store。只扫实时输出：reattach / resume 的
keyframe 不经过这里，历史通知不会被当成新的再弹。这样通知不依赖终端 pane 是否打开、
终端连接是否 attach、慢客户端是否被流控合并跳过了这段输出。BEL 在同一处由终端模拟器的
响铃事件记下，每批输出喂完取一次，一批里响几次都只算一次；reattach 前的 keyframe 里的
响铃先丢掉。两者都进运行时提醒台账（见下），`terminal.notification` 只是给还没改订阅
`attention.changed` 的桌面留的。

OSC 7501（[Program Status Protocol](https://www.superlogical.com/rex/docs/build/program-status)）
在 `feed_output` 里随普通字节片段单遍扫出（跳过 Kitty 图形 APC 载荷），`RIS`（`ESC c`）和
`OSC 133 ; A`（shell 提示符起点）在同一条有序流里发出。smeltd 回应 `OSC 7501 ; ?` 探测（在
把这批输出交给客户端之前写回 PTY，保证先于网格随后写入的 DA），Claude Code、Pi、Grok 据此开始
上报；Codex 不探测、直接发。只认根记录，它直接改 phase：`working` → 思考中，`blocked` → 等批准
（`kind=permission`）或等输入，`done` → 已完成，`error` → 失败，`idle` → 空闲；`working` /
`blocked` 附带的 `progress` 交给 `ProgressTracker` 走 `terminal.progress`，并抑制同期的
OSC 9;4 进度。程序把后台子智能体、自动重试都算进了自己的状态：实测 Claude Code 派出后台子智能
体后主回合马上 Stop，根记录却一直 `working`，等子智能体结束、主回合汇总完才 `done`。

会话持有活跃的 7501 根记录时，相位以它为准（`SessionState::program_status`），同一会话不让
hook 和 7501 两边各改一份：hook 的回合开始、等待、完成都不再改相位，只在 7501 报 `working`
时把它细分成思考 / 执行工具（7501 不带工具名），以及在进程退出（`SessionEnded`）时置
`Dead`。会话名、对话 id 照旧来自 hook，7501 不带对话 id。根记录被 `clear`、终端 `RIS` 或进程
退出清掉时，立即交还控制权并按 hook 基线还原 `structured_events` / `turn_events`（纯 7501
CLI 退出后不永久屏蔽后续普通程序的终端通知，提醒台账同步清理已有待办并撤推送）。若用户的 shell
发出 `OSC 133 ; A` 新提示符，`working` / `blocked` / `idle` 立即清理交还控制权；`done` /
`error` 按规范跨提示符保留展示，同时解除对新起 hook 会话的拦截，等下一轮新提示符或 `RIS` 再清除。

7501 是 PTY 里任何程序都能写的低可信来源，规范要求不能据此授权。它只决定显示的状态；
`blocked` 会打开远程审批快捷操作（`action` 只在等待相位下写入），这个门闩只防在 agent
没在等的时候误发按键，不是权限边界：已配对设备本来就能经原始输入写任何内容，能伪造 7501
的程序本来就控制着这块屏幕。它的状态边沿由客户端按相位变化生成关注事件，不再另发
`terminal.notification`。

hook 检测到且已在 `TerminalAgentKind` 注册的 provider 独立保存在会话状态中，不改写不可变
的启动命令 `launch`；它与标题通过 `session.state_changed` 下发。会话状态宽容读取，旧 daemon
没带的字段读成缺省。

### 运行时提醒台账

提醒（要处理的事、没看过的事）由 smeltd 判定，各端只显示：`crates/smeltd/src/attention.rs`
的 `AttentionLedger` 挂在事件中枢上，每次发 `session.state_changed` 时用同一份状态比较
相位边沿，会话删除时清掉。每个会话最多两项：

- `action`：等批准、等输入、失败。会话离开这个相位才清，用户看过不清。
- `unread`：最近一条没看过的提醒（审批、输入、成功、失败、终端通知、响铃）。用户在这个
  会话里有动作就清：终端里打字、手机上批准 / 回复、对话里发消息、批准、回答、停下、重试，
  或任何一端调 Control API `attention.mark_read`。任务、自动化投递进来的消息不算。

第一次见到一个会话（smeltd 启动、恢复会话）只建基线：已经在等的记成 `action`，不记未读、
不响。只认结构化、权威的相位；猜出来的不算。自动化运行的会话完成、失败不提醒（结果走
`automations.changed`），后台对话的终端通知只响不记未读。每条要「响」的提醒（`alert`）
同一会话同样的内容 60 秒内只响一次。

台账以快照 `core.attention.v1` + 事件 `attention.changed`（带 revision、该会话的新状态、
要响的那条）发布，单独一条订阅：v7 运行时不认这个话题。没有订阅者时不编码事件。

桌面上宿主只镜像台账、给发通知的能力，何时发、写什么全在 JS 插件 `plugins/notifications`
（`smelt.notifications`）：

- 宿主订阅各台机器的 `attention.changed`，按机器镜像台账（`crates/smelt/src/daemon_states.rs`，
  和会话状态在一起）。快照整份换；比手里旧的变化丢掉；没收到快照的机器报 `null`，不拿「镜像里
  没有」当「看过了」。插件经 `sessionAttention(machine)` / `machines()[].attention` 读，变了发
  `sessions_changed`；会话列表的未读也读这一份。宿主不再自己比较相位边沿、不再在本地扫 BEL。
- 变化带 `alert` 时宿主另发 `attention_alert`（带这段会话此刻的提醒、按当前语言写好的标题和
  内容），发之前镜像已经推给插件。插件收到后：设置里关了这类，或人正看着这段会话（主窗口在前台、舞台上露着、翻在
  最新处，取自 `active_context` + `window_active`），不发，并撤掉这段会话之前那条；否则发
  系统通知。看着的会话有未读，插件调 `attention.mark_read` 告诉运行时，运行时清掉后推来
  变化，通知随之撤掉。
- 有 `unread` 的会话发带 id 的通知（`smelt.notifications/<local|remote:运行时 id>/<会话 id>`），
  点了执行 `sessions::ACTIVATE` 跳过去；运行时说它没有未读了（哪一端看过、开了新一轮），
  按 id 撤回。发过哪些记在插件自己的库里，重启后也撤得掉；机器移除时撤掉它的。没记未读的
  （后台对话的终端通知等）发一次性的。
- 哪类提醒发系统通知是这台设备自己的偏好，存在插件库里，设置里的「通知」页由插件登记
  （`register_views`，带 `settings`）。终端通知、智能体的消息没有开关。页面标题旁显示系统授权
  （`Host::notification_permission`，变了发 `NotificationPermissionChanged`），一直显示：还没
  问过的给「请求授权」（`REQUEST_NOTIFICATION_PERMISSION`）；其余都给按钮执行
  `OPEN_NOTIFICATION_SETTINGS`，直接落到系统设置里本应用那一页。被禁止，或允许了但横幅（提醒
  样式是「无」）、Dock 角标被关掉的，写明是哪项；声音关了不算问题。
- Dock 角标和菜单栏也由这个插件画：读镜像、工作区目录和宿主算好的会话事实（名字、状态、智能体
  图标），用 `SET_DOCK_BADGE`、`setStatusMenu` 交给宿主。宿主只提供菜单栏图标（每个插件一个）和 Dock
  的机制，不知道菜单里是什么；菜单项点了执行插件给的命令。
- 铃铛展示未读；Dock 数字统计未读或仍需行动的会话（每个会话计 1）。菜单栏图标右侧
  使用紧凑的 `N@·M`：N 是待关注会话数，M 是运行中会话数；为 0 的项省略。菜单里列出运行中、
  要你处理和有未读的对话。
- 宿主的系统通知桥（`status_item/system_notifications.rs`）只是机制：`smelt.app/notify`、
  `smelt.app/withdraw-notification` 按插件给的 id 换掉、撤回；用 `UNUserNotificationCenter`，
  首次确有待投递项时才请求授权（横幅、声音、角标；没有角标授权，Dock 角标设了也不显示）。
  早先只要了横幅和声音的，读设置时发现已授权但角标是 NotSupported，就补要一次：系统不再弹框，
  只在通知设置里加出角标开关，每次运行最多补一次。请求返回后一律重读设置，给了哪几项以设置
  为准。读到的授权和横幅、声音、角标各项原样带给插件（`NotificationPermission::Granted`）；
  回到前台重查期间报上一次读到的，提示不闪。授权、请求错误和 `addNotificationRequest` completion 都写回
  桥状态，不把「调用了 API」当作系统已接收。权限未定、被拒或提交失败时按 id 合并保留最新
  一条；提交错误暂停自动重试，应用重新激活后重读系统设置再试一次，不形成失败自旋。
- 跳转按稳定的会话 id。主窗口还在恢复时先挂起，目标会话一恢复就消费；不使用已经失效的
  侧栏下标。
- ACP `TurnEnded` 在 smeltd 中直接投影为 `Succeeded`；状态栏、角标和通知读取同一份
  daemon 镜像，不能再以 ACP 视图快照作为第二个跨窗口事实源。取消、限额、拒绝等结果
  保存在独立 `turn_outcome`，不会把所有 Idle 都猜成成功。
- daemon 的每次状态提交带进程内全局单调 revision；唯一广播出口和每条订阅连接都拒绝
  旧/重复 revision。状态锁负责互斥，revision 负责锁外广播的可观察顺序。
- 结构化 hook 或 OSC 7501 一旦接通，OSC 9/99/777 和 BEL 不再参与该会话的关注通知；终端
  原始内容照常解析和显示。OSC 7501 根记录是唯一能改 phase 的终端序列，接通后由它而不是
  hook 决定该会话的 phase（见上）。
- 通知设置只控制系统通知渠道，不会抹掉状态事实或未读记录。

### 自动化 Run 结果

智能体自动化当前只允许 Pi。它虽然复用历史命名为 `AcpSession` / `acp_host` 的结构化
会话宿主，但实际 provider 进程走 Pi 官方 `--mode rpc` JSONL 协议，且完全由 smeltd
驱动，不创建 `AcpView`。这里的 session 是可取消、可恢复、可收集流式结果的无头执行容器；
产品生命周期仍以 `AgentRun` 为唯一事实源。Shell 自动化不创建该容器。

自动化结果通知直接读取 `automations.changed` 中的 Run 终态边沿：`Completed` 走成功通知，
`Failed` / `Skipped` 走失败通知，用户主动 `Cancelled` 不提醒。首次连接的全量快照只建立
基线，不补发历史结果；同一 `store_id` 断线重连时继续和内存中的旧投影比较，不能漏掉断线
期间完成的 Run。Agent 自动化的隐藏 runtime 进入 `Succeeded` / `Failed` / `Dead` 时不再
生产普通 session 完成通知，避免同一结果双投递。发不发只看这条自动化自己的 `AutomationNotify`（`Always` / `FailuresOnly` / `Never`，由 `Automation::sinks` 派生），不受「通知」页的开关管。

桌面经 `smelt.app/notify` 投递，插件 id 为 `smelt.automations/<local|remote:<id>>/<run_id>`，对应 macOS identifier `smelt.notify.smelt.automations/<machine>/<run_id>` 与 `thread_identifier = smelt.automations/<machine>/<run_id>`。点击事件同时携带 `automation_id + run_id`，直接打开自动化 Run 详情；runtime session 随后被回收不会破坏通知目标。session 已读/删除与自动化历史裁剪分别只清理自己的 identifier namespace。

关闭主窗口不会退出菜单栏中的 Smelt，系统通知仍可正常投递。用户用 Cmd-Q 显式结束整个
Smelt 进程后，smeltd 虽会继续执行自动化，但应用的 UserNotifications bridge 已不存在；
当前不会在下次冷启动时补发这段历史。若产品要求显式退出 App 后也立即通知，需要独立的
签名通知 helper 或 daemon outbox，不能让无 app bundle 身份的 managed smeltd 直接冒充 GUI。

### 智能体主动通知

会话状态产生的提醒由运行时判定；智能体自己判断「这件事值得告诉用户」时，用 Pi 的
`notify_user` 工具（经会话宿主的 `notify` op 交给 smeltd，来源按绑定的会话认）或
`smelt notify` 命令（Control API `notify.send`，不属于任何会话）发一条，内容由它写
（`crates/smeltd/src/agent_notify.rs`）。

- **桌面**：经运行时提醒台账推送 `attention.changed` 给当前桌面（`terminal.notification` 仅保留给旧桌面）；自动化运行的会话不在侧栏、命令行发的没有会话，没处标已读，GUI 直接弹应用通知，不记未读。
- **手机**：`PushKind::Message`，正文放 `aps.alert.body` 原样显示，不走 loc-key，所以旧版
  App 也显示得了，不升载荷版本。不看人在不在 Mac 前、立刻发；每条在 outbox 里各占一个位置，
  不被同一会话的提醒替换，会话结束、被删也不撤。登记里的 `message` 开关（库里
  `notify_message`）缺省为开。自动化运行、命令行发的不带会话（`session_id` 为空），点开只打开 App。
- **和自动化通知的关系**：自动化的通知开关只管每次跑完的例行提醒，管不到这里。想「有事才
  提醒」就关掉例行提醒，在提示词里写什么情况下调用 `notify_user`。
- 子智能体不能直接通知用户，结果交回父会话由它决定。

### 手机推送

iOS 把 App 挂起后 iroh 连接就断了，等批准、等输入、运行失败、跑完一轮经 APNs 推到手机。推送由各台
smeltd 自己产生，不依赖手机连着，也不依赖桌面 GUI 在线；APNs 的 `.p8` 私钥在推送中继
（`smelt-push-relay`）上，部署见 [`push-relay-deployment.md`](push-relay-deployment.md)。

- **同源判定**：推送直接由运行时提醒台账驱动（见上），和桌面、手机看到的是同一次判定。
  要响的审批、输入、失败、成功推出去，响铃和终端通知不推；`action` 清掉（处理了、会话没了）
  就撤掉还没送出的那条。另有智能体主动发的消息，见上一节。
- **登记**：手机先找中继用 APNs 令牌换**句柄**（中继用自己的密钥加密过的令牌，中继不存
  设备表），再经 iroh 调 `push.register` 把句柄、中继地址和要推的类型登记到每台机器。
  smeltd 按连接的设备身份写 `push_registration` 表（外键挂在 `paired_device` 上，撤销设备
  时跟着删），不看参数里自称是谁。手机每次启动、每次连上一台机器、改了设置时重新登记，
  关掉推送时调 `push.unregister`；手机不记登记到了哪一版，只记「那边可能不是最新的」，每台
  机器同时一个请求，做完时又变了就接着发。忘记一台连着的机器时撤销的是这台手机在那边的配对
  （`device.revoke`），登记跟着删，之后迟到的登记运行时也不收。旧运行时没有 `push.*`，手机
  在机器详情里提示升级。
- **人在不在 Mac 前**（`crates/smeltd/src/presence.rs`，照 Slack / Discord 的做法）：本机
  桌面 App 订阅着状态通道、没锁屏、显示器没睡、当前会话在前台，且 5 分钟内碰过键鼠（整台
  Mac 的 HID 闲置时间，不要权限），才算在。读数是要发时现读；读不到的项按不在算。人在时
  Mac 上已经弹了系统通知，手机不响：等批准、等输入先扣着，人一离开（notify(3) 的
  `com.apple.sessionagent.screenIsLocked`、本机桌面 App 全部断开，或闲置满 5 分钟）还没
  处理就补推；完成、失败不推。闲置满几分钟没有系统事件，只在有扣着的提醒时按剩余时间定一次
  闹钟。只认本机桌面：远程桌面连着的运行时、非 macOS 的运行时一律按不在处理。
- **outbox**：人不在时提醒一产生就发，不等。按当时的登记展开到各台手机；
  `410` 删掉那台手机的登记，`429` / `5xx` / 网络错误按 5 秒起翻倍、封顶 2 分钟退避重试，从
  提醒产生起超过 10 分钟丢弃；重试期间事情处理掉（行动项解决、会话删除）就停，同一会话的
  新提醒替换还在重试的旧提醒。重试用同一个 `apns-id`。outbox 不落盘，smeltd 重启后不补发。
  发送线程只在有提醒要发、或重试到点时醒来。每次送到、中继回非 2xx、放弃都在 `daemon.log`
  记一行「推送：」，不记内容。
- **载荷**：标题是会话名（用户起的优先），副标题是项目名（工作目录末段），正文是 APNs
  `loc-key` + `loc-args`：手机按自己的语言拼成「等你批准：<摘要>」，文案在 App 的
  `Localizable.strings`。摘要就是会话状态的 `pending_question`，和桌面通知、手机会话列表
  同一份：审批 / 输入是问句，失败是原因，成功是这一轮智能体最后一段正文的开头（对话会话由
  smeltd 从正文里取；终端会话是 hook 完成事件带的 message，多数没有，只显示类型）。三段文字
  按 `smelt-push` 的上限截断，明文经过中继和 APNs。手机登记时带上它认得的载荷版本
  （`PUSH_PAYLOAD_VERSION`）：旧版 App 只收类型和会话名、不收完成，免得它把认不得的
  loc-key 原样显示。`thread-id` 是会话 id：通知中心里一段
  会话一组，保留历史；`apns-collapse-id` 是句柄和 `apns-id` 的哈希，只让同一条提醒的重试
  顶掉自己。等批准、等输入是 `time-sensitive`（专注模式下也提醒，需要 App 有 Time Sensitive
  Notifications 能力），失败、成功是 `active`；`relevance-score` 让行动项排在通知摘要前面。
  格式唯一定义在 `crates/smelt-push`。
- **手机**：前台时不弹系统横幅，沿用应用内提示。点通知时记下目标，会话目录里出现那段
  会话再打开（冷启动时目录还在路上）。打开一段会话（对话页、终端页）时撤掉它在通知中心的
  整组；行动项解决时、回到前台时，只撤已经不在等的等批准 / 等输入，失败、完成留到打开那段
  会话（APNs 没法远程撤回）。
- 通知栏里直接批准 / 回复、端到端加密带内容（Notification Service Extension）是后续工作，
  见 issue #18 的第二阶段。

### 应用内浮层

远程桌面（`crates/plugins/desktop`）的 `WebView` 为隔离快捷键、IME 和 first responder 使用独立原生子窗口，主 GPUI 内容树里的元素无法盖住它；出现确认框、命令面板、菜单或拖拽预览时，宿主暂时隐藏该 WebView 并把 first responder 交回 GPUI，不为浮层再开透明 NSWindow。

会话关注、自动化提醒和操作结果一律走系统通知。

`AgentStatus` 的 session/pane 映射统一由 `AgentStatus::from_daemon_phase` 处理，且只接受
带回合级结构化来源的 daemon phase。`Succeeded` 仍是 `DaemonPhase`，不映射成 UI 态；
未读走 `AttentionItem`，列表里归空闲。

## 扩展约束

手机推送（见上文「手机推送」）、深链和远程审批必须订阅同一 store 或同源的
`AttentionItem` 流，不得重新解释 daemon phase。新增事件类型时必须补齐状态转换、去重、已读/解决和投递渠道测试。

provider 安装器由同一注册表驱动状态探测、安装和卸载；新增官方事件接口时应增加注册项
及独立适配器，不在设置页或批量操作路径继续追加 provider 分支。每个适配器只能移除自己
写入的 handler 或带 Smelt 所有权标记的文件，不能覆盖其它用户 hooks / plugins。
