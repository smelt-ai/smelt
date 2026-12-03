# 像素办公室插件

状态：2026-11-29 随上游 NSH 架构迁移。实现位于 `plugins/office/`，清单 id 为
`smelt.office`，视图仍为 `smelt.office/main`。保留原有布局和入口身份，插件由发现机制加载；
宿主不添加专用注册、依赖或分支，不修改数据库。

## 使用与范围

打开「像素办公室」，当前 smelt 管理的未归档会话按机器和项目分房间，一个对话对应一个角色。
每个工位有矮隔断、朝向公共通道的门口、桌椅、电脑、盆栽和隔间外的休息椅。
角色沿门口和走道进出，点击整个工位打开相应机器上的已有会话；键盘 Tab 和回车同样可操作。
标题、provider、活动状态保持可见，悬停显示目录和运行时问题。窄窗口为一列，宽窗口最多四列。

名册来自 SDK `machines()` 的只读目录及 `facts`，不扫描其它应用的私有目录。
归档、自动化后台任务不展示；终端分屏聚合为一个角色，保留各 provider 标签，以最需处理的相位显示。
Provider 标签与图标优先使用宿主派生事实及完整 `agentCatalog()`，自定义或未知 provider 保留原身份，
普通 shell 在没有权威回合事件时显示空闲。

## 数据与跳转

初始化订阅 `machines_meta`、`sessions_data`、`views`、`window_active`、`locale`，
响应 `sessions_changed`、`machines_changed`、`locale_changed` 重建显示投影。
不持久化运行时镜像。运行状态可信度复用 SDK `daemonStateStatus()`（底层共享 Rust 模型）；
只有有运行时且有权威回合事件的最新成功状态能触发完成动作。

| 权威事实 | 办公室显示 |
| --- | --- |
| Thinking | 工位前思考，思考气泡 |
| ExecutingTool | 打字，屏幕代码变化 |
| AwaitingApproval / WaitingForUser | 走到提醒位，感叹号 / 问号 |
| Failed | 短暂摇动，叉号 |
| Idle / 无权威回合状态 / 运行时结束 | 回休息椅，静态 Z |
| 机器不可用或 `online: false` | 当前位置冻结，人物变灰 |

改名、无变化状态重推不会重放入场；状态途中改变时从当前坐标规划新路线。
明确成功后庆祝约 0.65 秒，再穿过门口回休息位。普通空闲、断连不能冒充成功。

点击调用 `smelt.app/open-view`，沿用提供方 `plugins/sessions/contract.js` 约定：

```json
{"view":"smelt.sessions/session","args":{"machine":null,"conversation_id":"<id>"}}
```

远程机器的 `machine` 是其 runtime id。不创建或重启会话。失败在本视图显示。

## 动画、虚拟化与缓存

`actors.js` 是纯数据状态机，按时间取样入场、通道行走、打字、思考、提醒、完成和休息。
原生 `requestAnimationFrame` 以 12fps 更新有限的可见角色；休息、提醒和错误动作收尾后停帧。
帧循环只在原生 List 报告的可见工位还有动作时存在。视图隐藏、窗口失焦、应用后台或减弱动态效果时
取消帧回调，不用 timer 查询状态，不积压屏幕外帧。

`layout.js` 在目录、列数或字号变化时生成标题行与工位行。原生 NSH `List` 虚拟化并回收行，
每帧不构建全部对话。调整宽度或字号时保留原工位锚点；同列数的状态更新保留原生滚动位置。
角色状态在 List 外按机器和对话 id 保留，回收行不会重放角色入场。

`scene.js` 一次生成 24 张共享静态 SVG：12 张工位后景、2 张前隔断、2 张地板条带、8 张后墙。
NSH 一等矢量节点复用几何和绘制缓存。人物轮廓先合并同色矩形，动画 SVG 使用最多 256 项 LRU；
坐标走原生布局，不进入图形缓存键。缓存上限不随对话数增加，不再使用旧 Rust 版的位图 atlas。

## 验证

```sh
bun test plugins/office/tests
cargo test -j 2 -p smelt-nsh --test office -- --nocapture
cargo check -j 2 -p smelt
cargo clippy -j 2 -p smelt-nsh --test office --no-deps
bash scripts/lint-crate-deps.sh
```

纯逻辑单测覆盖 provider 目录、自定义与终端、归档与自动化过滤、状态可信度、断连、远程跳转身份、
100 / 1000 对话的可见行上限、字号和宽度后的锚点、动画中断、权威完成、离线冻结和动作收尾。
24 层静态场景与迁移前 Rust painter 的像素哈希逐一比对；人物合并矩形与原始 sprite 像素对比。

`crates/smelt-nsh/tests/office.rs` 将真实插件加载进 QuickJS / NSH：以 100 个模拟远程对话检查
首屏不挂载全部工位、滚到底部能点击第 100 个对话、缩窄后仍打开正确远程会话，同时验证真实 SDK
状态更新、归档时的过渡帧和打开失败提示。测试不启动 provider。
当前上游 `smelt-nsh` 库有 8 条现存 Clippy 告警，本插件新增的 Rust 集成测试没有告警。

### 历史性能基线

2026-11-21 的 **旧 Rust 实现**在 M5 Max / 64GB、开发构建、1080×800pt 上，工作中
100 对话重绘 CPU P95 从 76.9ms 降到 5.5ms，持续滚动和状态变化 P95 7.4ms；这些数字不代表
迁移后的 NSH 整窗性能，也不包含 GPU 和同时运行 100 个真实 agent 的资源竞争。
本次适配通过原生虚拟列表和固定缓存上限保留容量设计，不复用旧实现的性能数字作为当前测量。

## Pixel Agents 实现研究

参考上游固定提交：
[`4dd14d612fd37d89ffbbc977959f572395c4eec8`](https://github.com/pixel-agents-hq/pixel-agents/tree/4dd14d612fd37d89ffbbc977959f572395c4eec8)。

- [事件采集](https://github.com/pixel-agents-hq/pixel-agents/blob/4dd14d612fd37d89ffbbc977959f572395c4eec8/server/src/providers/hook/claude/claude.ts)：上游通过 Claude hooks 归一化事件；这里复用 smelt 多 provider 状态推送。
- [角色状态机](https://github.com/pixel-agents-hq/pixel-agents/blob/4dd14d612fd37d89ffbbc977959f572395c4eec8/webview-ui/src/office/engine/characters.ts)：借鉴 TYPE / IDLE / WALK 的活动映射，保留通道行走与有限收尾。
- [办公室布局](https://github.com/pixel-agents-hq/pixel-agents/blob/4dd14d612fd37d89ffbbc977959f572395c4eec8/webview-ui/src/office/engine/officeState.ts)：这里按机器/项目自动分房间，原生行虚拟化，无需布局数据库和通用寻路引擎。
- [点击跳转](https://github.com/pixel-agents-hq/pixel-agents/blob/4dd14d612fd37d89ffbbc977959f572395c4eec8/webview-ui/src/office/components/OfficeCanvas.tsx)：上游聚焦终端，这里经公开会话视图命令打开已有对话。

只借鉴活动和交互思路。人物、桌椅、电脑、盆栽、隔断和地板均为本插件原创代码像素画，
不复制上游源码或素材，不新增外部素材下载与许可依赖。
