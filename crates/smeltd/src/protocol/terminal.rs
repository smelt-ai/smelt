//! 终端会话：open / watch / kill / list / 输入 / resize。

use super::super::session_catalog::{published_session_states, session_connection_counts};
use super::super::*;
use smelt_runtime_client::protocol::daemon::TerminalOpenErrorCode;
use std::io::{BufReader, Write};

pub(super) fn handle_list<C: ClientSocket>(conn: C, sessions: &Sessions, acp_sessions: &AcpSessions) {
    // 附带每个会话是否「有客户端连接」（connected），供 GUI 每次启动时
    // 自动清理：死会话和长期无人认领的游离会话都没有连接，一个字段覆盖
    // 两种场景。正常使用中的会话（GUI/远程/移动端正 attach 或旁观）都有
    // 连接，不会被误清。
    let mut ids: Vec<String> = Vec::new();
    let mut states: Vec<serde_json::Value> = Vec::new();
    for state in published_session_states(sessions, acp_sessions) {
        let mut v = serde_json::to_value(&state).unwrap_or(serde_json::Value::Null);
        let (interactive_connections, watcher_connections) =
            session_connection_counts(&state.id, sessions, acp_sessions);
        let connected = interactive_connections > 0 || watcher_connections > 0;
        if let Some(obj) = v.as_object_mut() {
            obj.insert("connected".to_string(), serde_json::json!(connected));
            obj.insert(
                "interactive_connections".to_string(),
                serde_json::json!(interactive_connections),
            );
            obj.insert(
                "watcher_connections".to_string(),
                serde_json::json!(watcher_connections),
            );
        }
        ids.push(state.id);
        states.push(v);
    }
    let mut c = conn;
    let _ = smelt_runtime_client::protocol::write_json_line(
        &mut c,
        &serde_json::json!({ "sessions": ids, "states": states }),
    );
}
pub(super) fn handle_kill<C: ClientSocket>(
    conn: C,
    v: &serde_json::Value,
    sessions: &Sessions,
    event_hub: &EventHubHandle,
) {
    let id = v["id"].as_str().unwrap_or_default();
    let response = match kill_terminal_session(id, sessions, event_hub) {
        Ok(()) => serde_json::json!({ "ok": true }),
        Err(error) => serde_json::json!({ "ok": false, "error": error }),
    };
    let mut c = conn;
    let _ = smelt_runtime_client::protocol::write_json_line(&mut c, &response);
}

/// 杀终端会话。`kill` op 与控制方法 `session.delete` 共用；工作区目录由调用方处理。
pub(crate) fn kill_terminal_session(
    id: &str,
    sessions: &Sessions,
    event_hub: &EventHubHandle,
) -> Result<(), String> {
    stop_terminal_session(id, sessions, event_hub, false)
}

pub(crate) fn archive_terminal_session(
    id: &str,
    sessions: &Sessions,
    event_hub: &EventHubHandle,
) -> Result<(), String> {
    stop_terminal_session(id, sessions, event_hub, true)
}

fn stop_terminal_session(
    id: &str,
    sessions: &Sessions,
    event_hub: &EventHubHandle,
    keep_resume_identity: bool,
) -> Result<(), String> {
    let mut removed = None;
    let mut resume_state = None;
    if let Some(slot) = sessions.get(id) {
        // 与 Starting/commit 共用同一 slot 锁。kill 要么看到完整 Live runtime，
        // 要么等创建回滚。
        let _lifecycle = slot.lifecycle.lock().unwrap();
        if sessions.is_current(id, &slot) {
            if let Some(s) = sessions.live_in_slot(&slot) {
                let _output_gate = s.output_gate.lock().unwrap();
                let _input_gate = s.input_gate.lock().unwrap();
                if keep_resume_identity {
                    resume_state = Some(s.state.lock().unwrap().clone());
                }
                if !s.child.terminate_and_wait(TERMINAL_CHILD_REAP_TIMEOUT) {
                    return Err(format!(
                        "Couldn't confirm terminal process pid={} exited; try again",
                        s.child.pid()
                    ));
                }
                let mut out = s.out.lock().unwrap();
                for c in out.clients.drain(..) {
                    c.close();
                }
                for w in out.watchers.drain(..) {
                    w.close();
                }
            }
            removed = sessions.remove_if_same(id, &slot);
        }
    }
    if keep_resume_identity {
        let resume_state = resume_state.or_else(|| {
            with_session_directory(|directory| {
                directory.snapshot().into_iter().find(|state| state.id == id)
            }).flatten()
        });
        if let Some(state) = resume_state {
            suspend_terminal_identity(event_hub, &state)?;
        }
        return Ok(());
    }
    match removed {
        Some(session) => forget_session(event_hub, id, session.instance),
        None => forget_session(event_hub, id, 0),
    }
    Ok(())
}

pub(super) fn handle_action<C: ClientSocket>(
    conn: C,
    v: &serde_json::Value,
    sessions: &Sessions,
    event_hub: &EventHubHandle,
) {
    let id = v["id"].as_str().unwrap_or_default();
    let mut c = conn;
    let payload = match action_payload(v["kind"].as_str(), v["text"].as_str()) {
        Ok(p) => p,
        Err(err) => {
            let _ = smelt_runtime_client::protocol::write_json_line(
                &mut c,
                &serde_json::json!({ "ok": false, "err": err }),
            );
            return;
        }
    };
    let write_result = sessions
        .with_live(id, |sess| {
            // Phase 检查和 PTY 写入必须属于同一个实例租约。
            let phase = sess.state.lock().unwrap().phase;
            if !matches!(phase, Phase::AwaitingApproval | Phase::WaitingForUser) {
                return Err(
                    "The agent isn't waiting for you right now; try again later".to_string()
                );
            }
            write_session_input(sess, &payload).map_err(|error| error.to_string())
        })
        .unwrap_or_else(|| Err("No such session".to_string()));
    match write_result {
        Ok(()) => {
            // 手机上批准、回复就是看过了。
            event_hub.mark_attention_read(id);
            let _ = smelt_runtime_client::protocol::write_json_line(
                &mut c,
                &serde_json::json!({ "ok": true }),
            );
        }
        Err(error) => {
            let _ = smelt_runtime_client::protocol::write_json_line(
                &mut c,
                &serde_json::json!({ "ok": false, "err": error }),
            );
        }
    }
}

pub(super) fn handle_raw_input<C: ClientSocket>(
    conn: C,
    v: &serde_json::Value,
    sessions: &Sessions,
    event_hub: &EventHubHandle,
) {
    // 原始输入：工作延续，无 phase 门闩。权限在连接身份（未配对的设备进不来），这里
    // 只做「会话在不在 + 载荷非空 + 写进 master」。
    let id = v["id"].as_str().unwrap_or_default();
    let mut c = conn;
    let Some(payload) = input_payload(v) else {
        let _ = smelt_runtime_client::protocol::write_json_line(
            &mut c,
            &serde_json::json!({ "ok": false, "err": "data can't be empty" }),
        );
        return;
    };
    let write_result = sessions
        .with_live(id, |sess| {
            write_session_input(sess, &payload).map_err(|error| error.to_string())
        })
        .unwrap_or_else(|| Err("No such session".to_string()));
    match write_result {
        Ok(()) => {
            // 手机上批准、回复就是看过了。
            event_hub.mark_attention_read(id);
            let _ = smelt_runtime_client::protocol::write_json_line(
                &mut c,
                &serde_json::json!({ "ok": true }),
            );
        }
        Err(error) => {
            let _ = smelt_runtime_client::protocol::write_json_line(
                &mut c,
                &serde_json::json!({ "ok": false, "err": error }),
            );
        }
    }
}

pub(super) fn handle_resize<C: ClientSocket>(conn: C, v: &serde_json::Value, sessions: &Sessions) {
    // 手机端按视口改 PTY 尺寸，让 Claude 等 TUI SIGWINCH 重排，
    // 避免「镜像桌面大窗口 → 底部空一大截」。
    let id = v["id"].as_str().unwrap_or_default();
    let cols = v["cols"].as_u64().unwrap_or(0) as u16;
    let rows = v["rows"].as_u64().unwrap_or(0) as u16;
    let cell_w = v["cell_w"].as_u64().unwrap_or(0) as u16;
    let cell_h = v["cell_h"].as_u64().unwrap_or(0) as u16;
    let mut c = conn;
    if cols == 0 || rows == 0 {
        let _ = smelt_runtime_client::protocol::write_json_line(
            &mut c,
            &serde_json::json!({ "ok": false, "err": "cols/rows must be > 0" }),
        );
        return;
    }
    let resized = sessions.with_live(id, |sess| {
        // 尺寸变了才 ioctl/SIGWINCH；同尺寸不再人为 jolt。
        resize_session(sess, cols, rows, cell_w, cell_h);
    });
    if resized.is_none() {
        let _ = smelt_runtime_client::protocol::write_json_line(
            &mut c,
            &serde_json::json!({ "ok": false, "err": "No such session" }),
        );
        return;
    }
    let _ = smelt_runtime_client::protocol::write_json_line(
        &mut c,
        &serde_json::json!({ "ok": true, "cols": cols, "rows": rows }),
    );
}
/// 终端 open 的失败回执：头行之后再跟一段红字，直接把字节流画出来的客户端也看得到。
/// `code` 只在调用方要分开处理的失败上带，见 [`TerminalOpenErrorCode`]。
pub(crate) fn terminal_error_reply(
    reason: &str,
    code: Option<TerminalOpenErrorCode>,
    rows: u16,
    cols: u16,
) -> Vec<u8> {
    let reason: String = reason
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let mut header = serde_json::json!({
        "ok": false,
        "err": reason,
        "rows": rows,
        "cols": cols,
        "replay_len": 0,
    });
    if let Some(code) = code {
        header["code"] = serde_json::json!(code);
    }
    format!("{header}\n\r\n\x1b[31m{reason}\x1b[0m\r\n").into_bytes()
}

pub(crate) fn write_terminal_error(conn: &mut impl Write, reason: &str, rows: u16, cols: u16) {
    let _ = conn.write_all(&terminal_error_reply(reason, None, rows, cols));
}

/// 回「守护正在停机」，然后把这条连接留到本进程 exec 或退出。
///
/// 客户端读完回执接着读同一条连接，读到 EOF 就是旧守护已经走了，这时再连才连得到
/// 接班的守护，不用隔一会儿去试。连接的两个句柄都还在：`conn` 在这里，reader 在调用方
/// 的栈上，本线程不再返回。停机只会以 exec 或退出收场，停住的线程活不过这次停机。
fn reply_daemon_stopping_until_exit(conn: &mut impl Write, rows: u16, cols: u16) -> ! {
    let reply = terminal_error_reply(
        &DaemonStopping.to_string(),
        Some(TerminalOpenErrorCode::DaemonStopping),
        rows,
        cols,
    );
    let _ = conn.write_all(&reply);
    let _ = conn.flush();
    // park 可能假醒，套在循环里。
    loop {
        std::thread::park();
    }
}

/// 要起的是哪种 runtime。终端和 ACP 共用一个会话 id 空间。
#[derive(Clone, Copy)]
pub(crate) enum RuntimeKind {
    Terminal,
    Acp,
}

pub(crate) fn runtime_id_taken_by_other_kind(
    id: &str,
    sessions: &Sessions,
    acp_sessions: &AcpSessions,
    want: RuntimeKind,
) -> Option<String> {
    match want {
        RuntimeKind::Terminal if acp_sessions.get(id).is_some() => {
            Some("session id already belongs to an ACP runtime".into())
        }
        RuntimeKind::Acp if sessions.get(id).is_some() => {
            Some("session id already belongs to a terminal runtime".into())
        }
        _ => None,
    }
}

/// 打开（或新建）一个终端 runtime 的参数。`open` op 与控制方法 `session.create`
/// 共用，两条路径在 slot 生命周期、远程目录事务上不能各写一套。
pub(crate) struct TerminalOpenRequest {
    pub(crate) id: String,
    pub(crate) cols: u16,
    pub(crate) rows: u16,
    pub(crate) cwd: Option<String>,
    /// 新建 PTY 时先跑的命令。reattach 已有会话时忽略。
    pub(crate) launch: Option<String>,
    pub(crate) create_if_missing: bool,
}

/// [`open_terminal_runtime`] 失败的原因。
#[derive(Debug)]
pub(crate) enum TerminalOpenError {
    /// 守护已经开始停机，不再起新会话，也不再接回要被收割的旧会话。
    DaemonStopping,
    /// 其它失败，原因给人看。
    Failed(String),
}

impl From<String> for TerminalOpenError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<DaemonStopping> for TerminalOpenError {
    fn from(_: DaemonStopping) -> Self {
        Self::DaemonStopping
    }
}

/// 确保终端 runtime 在跑：已有就复用，没有就创建并起 PTY 泵。`attach` 在同一把 slot
/// 生命周期锁里执行，kill 因此要么看到挂好的 attachment，要么等它挂完；第二个参数表示
/// 复用的是已有 runtime。
pub(crate) fn open_terminal_runtime<R>(
    request: TerminalOpenRequest,
    sessions: &Sessions,
    acp_sessions: &AcpSessions,
    event_hub: &EventHubHandle,
    attach: impl FnOnce(&Arc<Session>, bool) -> R,
) -> Result<(Arc<TerminalSlot<Session>>, R), TerminalOpenError> {
    let TerminalOpenRequest {
        id,
        cols,
        rows,
        cwd,
        launch,
        create_if_missing,
    } = request;
    // 整段都握着 spawn 许可：停机要等进行中的打开把会话登记、广播完才拿得到写锁，
    // 收割那一步一定看得到新会话，这里也不会在停机握着的提交锁上卡住。停机开始后来的
    // 请求立刻拿到 DaemonStopping：旧会话马上要被收割，新会话也起不了。
    let _spawn_permit = spawn_permit()?;

    // 一个 slot 覆盖 Starting -> Live -> Removed 的全部转换。创建和 kill 都先取得这把
    // 同 ID 生命周期锁，因此 runtime 与状态发布不会出现半提交窗口。
    let (slot, created) = sessions.reserve(&id);
    if let Some(error) =
        runtime_id_taken_by_other_kind(&id, sessions, acp_sessions, RuntimeKind::Terminal)
    {
        if created {
            let _ = sessions.remove_if_same(&id, &slot);
        }
        return Err(error.into());
    }
    let lifecycle = slot.lifecycle.lock().unwrap();
    if !sessions.is_current(&id, &slot) {
        return Err("The terminal session is shutting down; try again"
            .to_string()
            .into());
    }

    let existing = sessions.live_in_slot(&slot);
    if !created && existing.is_none() {
        return Err("The terminal session is shutting down; try again"
            .to_string()
            .into());
    }
    let mut pty_pump = None;

    let reattached = existing.is_some();
    let sess = match existing {
        Some(s) => s,
        None if !create_if_missing => {
            let _ = sessions.remove_if_same(&id, &slot);
            return Err("No such terminal session".to_string().into());
        }
        None => {
            let instance = next_session_instance();
            // 守护停过，这个终端还留在目录里：接回它停下前那段对话，不另起一段。
            let resume =
                with_session_directory(|directory| directory.resume_launch(&id)).flatten();
            let terminal_launch = match &resume {
                Some(resume) => TerminalLaunch {
                    run: Some(resume.run.as_str()),
                    recorded: resume.launch.as_deref(),
                },
                None => TerminalLaunch {
                    run: launch.as_deref(),
                    recorded: launch.as_deref(),
                },
            };
            let spawned_at = Instant::now();
            let result = spawn_session(
                &id,
                instance,
                rows,
                cols,
                cwd.as_deref(),
                terminal_launch,
            );
            let (sess, pty_reader) = match result {
                Ok(result) => result,
                Err(error) => {
                    let _ = sessions.remove_if_same(&id, &slot);
                    smelt_core::app_log::error(
                        "session",
                        &format!("会话 {id} 启动失败：{error:#}"),
                    );
                    return Err(format!("Couldn't start the terminal: {error:#}").into());
                }
            };
            smelt_core::app_log::info(
                "session",
                &format!(
                    "会话 {id} 已创建，起进程用时 {}ms",
                    spawned_at.elapsed().as_millis()
                ),
            );
            if let Some(resume) = &resume {
                dlog(&format!(
                    "terminal: 会话 {id} 续接 {} 对话 {}",
                    resume.provider, resume.conversation_id
                ));
            }
            // 新 runtime 的状态从空开始。续接的（停机恢复，或历史页的启动命令就选了对话）
            // 现在就带上身份和名字，不等下一条 hook：agy 续接时一直到用户发消息都没有 hook。
            // 名字只在对话 id 变了时才查（`terminal_names::refresh`），之后 hook 报的还是这段
            // 对话，所以这里先查上。
            if let Some(initial) =
                initial_terminal_identity(resume.as_ref(), launch.as_deref(), None, None)
            {
                let mut state = sess.state.lock().unwrap();
                state.provider = Some(initial.provider);
                state.conversation_id = Some(initial.conversation_id);
                state.custom_title = crate::terminal_names::lookup(&state);
                state.title = initial.title;
            }
            let sess = Arc::new(sess);
            // lifecycle 锁同时挡住 kill，提交之前没人看得到这个 runtime。
            if !sessions.commit_if_current(&id, &slot, Arc::clone(&sess)) {
                if !sess.child.terminate_and_wait(TERMINAL_CHILD_REAP_TIMEOUT) {
                    dlog(&format!(
                        "terminal: 创建回滚未能确认 pid={} 已回收",
                        sess.child.pid()
                    ));
                }
                return Err("Creating the terminal session was cancelled"
                    .to_string()
                    .into());
            }
            let opened_state = {
                let mut state = sess.state.lock().unwrap();
                bump_state_revision(&mut state);
                state.clone()
            };
            broadcast_state(event_hub, &opened_state);
            pty_pump = Some((Arc::clone(&sess), pty_reader, spawned_at));
            sess
        }
    };

    if let Some((pump_session, pty_reader, spawned_at)) = pty_pump {
        start_pty_pump(
            pump_session,
            pty_reader,
            id.clone(),
            Arc::clone(sessions),
            Arc::clone(event_hub),
            Arc::clone(&slot),
            spawned_at,
        );
    }
    let attached = attach(&sess, reattached);
    drop(lifecycle);
    Ok((slot, attached))
}

pub(crate) fn handle_open<C: ClientSocket>(
    mut conn: C,
    mut reader: BufReader<C>,
    v: &serde_json::Value,
    sessions: Sessions,
    acp_sessions: AcpSessions,
    event_hub: EventHubHandle,
) {
    let id = v["id"].as_str().unwrap_or_default().to_string();
    if id.is_empty() {
        return;
    }
    let cols = v["cols"].as_u64().unwrap_or(80) as u16;
    let rows = v["rows"].as_u64().unwrap_or(24) as u16;
    // 客户端能显示 kitty 图形（桌面端）。不声明的拿到的输出和快照里不带图片。
    let graphics = v["graphics"].as_str() == Some("kitty");
    let request = TerminalOpenRequest {
        id: id.clone(),
        cols,
        rows,
        cwd: v["cwd"].as_str().map(String::from),
        launch: v["initial_launch"].as_str().map(String::from),
        create_if_missing: v["create_if_missing"].as_bool().unwrap_or(true),
    };

    // attach：回报 PTY 当前尺寸 → 网格 ANSI 快照 → 接管转发。
    //
    // 输出闸门保证 snapshot 与挂载之间不被泵插入。header + keyframe 会先进入该
    // attachment 的专属写队列；若先释放闸门再注册，泵可能 advance(D) 后发现还没
    // client 而丢弃 D，新客户端的网格就永久缺字节（正是「吐快照」要避免的错位）。
    let attach = |sess: &Arc<Session>, reattached: bool| {
        if reattached {
            // reattach：只挂 jolt 旗，等客户端首帧 type-1 resize（含真实 cell
            // 像素）再消费。attach 当下不 SIGWINCH：GUI 仍是旧几何，错尺寸重画
            // 才是「显示不全」的根因。
            sess.ctl.lock().unwrap().jolt = true;
        }
        let _output_gate = sess.output_gate.lock().unwrap();
        let c = conn.try_clone().ok()?;

        let (cur_cols, cur_rows) = {
            let ctl = sess.ctl.lock().unwrap();
            (ctl.cols, ctl.rows)
        };
        // 和流控合并后补的是同一种关键帧；快照分流只看真实 ALT_SCREEN。
        let snapshot = terminal_keyframe(sess, KeyframeNeed::Full, graphics);

        // replay_len = 快照字节数：客户端仍用它划「历史/实时」边界，跳过快照里的
        // 历史 OSC 9（网格快照本身不含旧通知序列，但边界语义保留兼容）。
        let replay_len = snapshot.len();
        let header = format!(
            "{}\n",
            serde_json::json!({
                "cols": cur_cols,
                "rows": cur_rows,
                "replay_len": replay_len,
                "geometry_token": sess.geometry_token.as_str(),
                // 旧桌面只认这一项：靠它不重复答颜色查询。
                "daemon_handles_color_requests": true,
                // 程序的查询（设备属性、光标位置、尺寸、颜色）全由守护答，桌面不再答。
                "daemon_answers_queries": true,
            })
        )
        .into_bytes();
        let attachment =
            OutputAttachment::interactive(c, header, snapshot, &id, graphics).ok()?;
        let fd = attachment.fd;
        sess.out.lock().unwrap().clients.push(attachment);
        Some((Arc::clone(sess), fd))
    };
    let (slot, sess, attached_fd) = match open_terminal_runtime(
        request,
        &sessions,
        &acp_sessions,
        &event_hub,
        attach,
    ) {
        Ok((slot, Some((sess, fd)))) => (slot, sess, fd),
        Ok((_, None)) => return,
        Err(TerminalOpenError::DaemonStopping) => {
            reply_daemon_stopping_until_exit(&mut conn, rows, cols)
        }
        Err(TerminalOpenError::Failed(error)) => {
            write_terminal_error(&mut conn, &error, rows, cols);
            return;
        }
    };
    // reattach jolt：只挂旗，不定时补枪。
    // 客户端首帧 type-1 resize（含真实 cell 像素）进 `resize_session` 即消费 jolt；
    // 同尺寸无 resize 即无 SIGWINCH（tmux 同款：尺寸没变就不重画，快照本身准确）。
    // 不在此处 SIGWINCH：attach 当下 GUI 仍是旧几何，错尺寸重画即“显示不全”根因。
    // 旧 350ms+200ms 双补枪已删除：时序猜+无条件第二枪正是叠补丁，白抖还会把
    // 不切备用屏 CLI 的整段对话重排重印一遍。

    // 帧循环：输入 / resize，直到客户端断开。
    loop {
        let mut hdr = [0u8; 5];
        if reader.read_exact(&mut hdr).is_err() {
            break;
        }
        let len = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
        if len > (1 << 20) {
            break; // 异常长度，掐断
        }
        let mut payload = vec![0u8; len];
        if reader.read_exact(&mut payload).is_err() {
            break;
        }
        match hdr[0] {
            0 => {
                if sessions
                    .with_current(&id, &slot, |session| {
                        // 桌面侧有人在敲键盘：人回到 PC 了，手机离开后留下的几何宽限立即作废，
                        // 不要让桌面对着一个手机尺寸的网格干等。
                        cancel_remote_viewport_grace(session);
                        let _ = write_session_input(session, &payload);
                    })
                    .is_none()
                {
                    break;
                }
                // 在终端里打字就是看过了。
                event_hub.mark_attention_read(&id);
            }
            1 if len == 8 || len == 16 => {
                let cols = u32::from_be_bytes(payload[0..4].try_into().unwrap()) as u16;
                let rows = u32::from_be_bytes(payload[4..8].try_into().unwrap()) as u16;
                // 可选：单元格像素（新客户端 16 字节帧）；整窗像素 = 行列 × 格像素。
                let (cell_w, cell_h) = if len == 16 {
                    let cw = u32::from_be_bytes(payload[8..12].try_into().unwrap()) as u16;
                    let ch = u32::from_be_bytes(payload[12..16].try_into().unwrap()) as u16;
                    (cw, ch)
                } else {
                    (0, 0)
                };
                if sessions
                    .with_current(&id, &slot, |session| {
                        resize_session(session, cols, rows, cell_w, cell_h);
                    })
                    .is_none()
                {
                    break;
                }
            }
            // 确认：客户端已处理到快照起第几个字节（累计）。流控据此放行或补关键帧。
            2 if len == 8 => {
                let consumed = u64::from_be_bytes(payload[..8].try_into().unwrap());
                if sessions
                    .with_current(&id, &slot, |session| {
                        acknowledge_terminal_output(session, attached_fd, consumed);
                    })
                    .is_none()
                {
                    break;
                }
            }
            _ => break,
        }
    }

    // 断开：只摘掉本 attachment，不影响同一 PTY 的其它渲染层。
    let _output_gate = sess.output_gate.lock().unwrap();
    let mut out = sess.out.lock().unwrap();
    if let Some(pos) = out.clients.iter().position(|c| c.fd == attached_fd) {
        let client = out.clients.swap_remove(pos);
        client.close();
    }
}

pub(crate) struct RemoteViewportLease {
    pub(crate) sessions: Sessions,
    pub(crate) id: String,
    pub(crate) slot: Arc<TerminalSlot<Session>>,
}

/// 断开一律走宽限，不分「切后台」还是「退出会话页」。
///
/// 两者在链路上无法区分，更重要的是：即便能区分，退出页面也**不该**立刻还尺寸——
/// 退出再进来是手机上最频繁的动作，中间还一次、进来再抢一次，等于白白让不切备用屏的
/// CLI 把整段对话重印两遍。真正的归还信号是桌面侧有人敲键盘。
impl Drop for RemoteViewportLease {
    fn drop(&mut self) {
        let paused = self
            .sessions
            .with_current(&self.id, &self.slot, |session| {
                pause_remote_viewport(session)
            })
            .flatten();
        let Some(seq) = paused else {
            return;
        };
        let sessions = Arc::clone(&self.sessions);
        let slot = Arc::clone(&self.slot);
        let id = self.id.clone();
        thread::spawn(move || {
            thread::sleep(REMOTE_VIEWPORT_GRACE);
            let _ = sessions.with_current(&id, &slot, |session| {
                expire_remote_viewport(session, seq);
            });
        });
    }
}

/// 旁观/远程渲染连接。普通 watch 仍严格只读；声明
/// `controls_geometry` 的移动端连接在自己的生命周期内持有 PTY 尺寸租约，并可在
/// 同一连接上发送 type-1 resize 帧。跟 `handle_open` 的核心区别——
/// 1. 不兜底 spawn：会话必须已存在，旁观一个不存在的会话没有意义；
/// 2. 不影响 `out.clients`，也不顶替其它 watcher——`push` 进去，多个旁观者可并存；
/// 3. 移动端只取得尺寸所有权，不替换桌面 attachment；断开时自动归还。
pub(crate) fn handle_watch<C: ClientSocket>(
    conn: C,
    mut reader: BufReader<C>,
    v: &serde_json::Value,
    sessions: Sessions,
) {
    let id = v["id"].as_str().unwrap_or_default().to_string();
    if id.is_empty() {
        return;
    }
    let controls_geometry = v["controls_geometry"].as_bool().unwrap_or(false);
    // 消费端声明的 scrollback 预算。不传 = 要全量（桌面），行为不变。
    let max_scrollback_lines = v["max_scrollback_lines"]
        .as_u64()
        .map(|lines| lines.min(SNAPSHOT_MAX_LINES as u64) as usize)
        .unwrap_or(SNAPSHOT_MAX_LINES);
    let remote_geometry = controls_geometry.then(|| {
        (
            v["cols"].as_u64().unwrap_or(0).min(1000) as u16,
            v["rows"].as_u64().unwrap_or(0).min(1000) as u16,
            v["cell_w"].as_u64().unwrap_or(0).min(256) as u16,
            v["cell_h"].as_u64().unwrap_or(0).min(256) as u16,
        )
    });
    if remote_geometry.is_some_and(|(cols, rows, _, _)| cols == 0 || rows == 0) {
        return;
    }
    let Some(slot) = sessions.get(&id) else {
        return;
    };
    let attached = sessions.with_current(&id, &slot, |session| {
        if let Some((cols, rows, cell_w, cell_h)) = remote_geometry {
            let _ = begin_remote_viewport(session, cols, rows, cell_w, cell_h);
        }
        let attached = (|| {
            let (cur_cols, cur_rows) = {
                let ctl = session.ctl.lock().unwrap();
                (ctl.cols, ctl.rows)
            };
            let launch_for_snap = session.state.lock().unwrap().launch.clone();
            let _output_gate = session.output_gate.lock().unwrap();
            let c = conn.try_clone().ok()?;
            let term = session.term.lock().unwrap();
            let snapshot =
                snapshot_ansi_for_watch(&term, launch_for_snap.as_deref(), max_scrollback_lines);
            // 客户端靠这个判断「还有没有更老的内容」：截断过就还有，没截断就到头了。
            let history_lines = available_snapshot_lines(&term);
            drop(term);

            let replay_len = snapshot.len();
            let mut initial = format!(
                "{}\n",
                serde_json::json!({
                    "cols": cur_cols,
                    "rows": cur_rows,
                    "replay_len": replay_len,
                    "history_lines": history_lines,
                })
            )
            .into_bytes();
            initial.extend_from_slice(&snapshot);
            let attachment = OutputAttachment::new(c, initial, &id, "watcher").ok()?;
            let fd = attachment.fd;
            session.out.lock().unwrap().watchers.push(attachment);
            Some((Arc::clone(session), fd))
        })();
        if attached.is_none() && remote_geometry.is_some() {
            end_remote_viewport(session);
        }
        attached
    });
    let Some(Some((sess, attached_fd))) = attached else {
        return;
    };
    let _remote_viewport = remote_geometry.map(|_| RemoteViewportLease {
        sessions: Arc::clone(&sessions),
        id: id.clone(),
        slot: Arc::clone(&slot),
    });
    // 几何变化的那一次 SIGWINCH 已在 `begin_remote_viewport` 内打过（仅变才打，
    // 同尺寸续租一次不抖）。watcher 挂载后不再补抖：快照即准确画面，重绘画
    // 面随实时流自然到达。

    if controls_geometry {
        loop {
            let mut header = [0u8; 5];
            if reader.read_exact(&mut header).is_err() {
                break;
            }
            let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
            if header[0] != 1 || (len != 8 && len != 16) {
                break;
            }
            let mut payload = vec![0u8; len];
            if reader.read_exact(&mut payload).is_err() {
                break;
            }
            let cols = u32::from_be_bytes(payload[0..4].try_into().unwrap()) as u16;
            let rows = u32::from_be_bytes(payload[4..8].try_into().unwrap()) as u16;
            let (cell_w, cell_h) = if len == 16 {
                (
                    u32::from_be_bytes(payload[8..12].try_into().unwrap()) as u16,
                    u32::from_be_bytes(payload[12..16].try_into().unwrap()) as u16,
                )
            } else {
                (0, 0)
            };
            if cols == 0 || rows == 0 {
                break;
            }
            if sessions
                .with_current(&id, &slot, |session| {
                    resize_session_remote(session, cols, rows, cell_w, cell_h);
                })
                .is_none()
            {
                break;
            }
        }
    } else {
        // Legacy watch remains read-only. Any byte (or EOF) ends the watch.
        let mut scratch = [0u8; 64];
        let _ = reader.read(&mut scratch);
    }

    let _output_gate = sess.output_gate.lock().unwrap();
    let mut out = sess.out.lock().unwrap();
    if let Some(pos) = out.watchers.iter().position(|w| w.fd == attached_fd) {
        let watcher = out.watchers.swap_remove(pos);
        watcher.close();
    }
}

#[derive(Debug, PartialEq, Eq)]
struct InitialTerminalIdentity {
    provider: String,
    conversation_id: String,
    title: Option<String>,
}

/// 续接终端一打开就知道的身份和会话名。库里的名字比停机前记下的新，有就用库里的。
fn initial_terminal_identity(
    resume: Option<&crate::terminal_resume::ResumeLaunch>,
    launch: Option<&str>,
    antigravity_root: Option<&str>,
    codex_home: Option<&str>,
) -> Option<InitialTerminalIdentity> {
    let (kind, conversation_id, dormant_title) = if let Some(resume) = resume {
        let kind = smelt_core::agent_kind::TerminalAgentKind::from_id(&resume.provider)?;
        (kind, resume.conversation_id.clone(), resume.title.clone())
    } else {
        let (kind, conversation_id) =
            launch.and_then(crate::terminal_resume::launch_resume_identity)?;
        (kind, conversation_id, None)
    };
    let title = native_conversation_title(kind, &conversation_id, antigravity_root, codex_home)
        .or_else(|| dormant_title.filter(|title| !title.trim().is_empty()));
    Some(InitialTerminalIdentity {
        provider: kind.id().to_string(),
        conversation_id,
        title,
    })
}

/// agy、Codex 把会话名存在自己的库里（smelt-notify 每次 hook 也查这里）；Claude 的在转录里，
/// 要 hook 带来转录路径才找得到。
fn native_conversation_title(
    kind: smelt_core::agent_kind::TerminalAgentKind,
    conversation_id: &str,
    antigravity_root: Option<&str>,
    codex_home: Option<&str>,
) -> Option<String> {
    match kind {
        smelt_core::agent_kind::TerminalAgentKind::Antigravity => {
            smelt_core::antigravity_history::conversation_title(antigravity_root, conversation_id)
        }
        smelt_core::agent_kind::TerminalAgentKind::Codex => {
            smelt_core::session_history::codex_thread_title(codex_home, conversation_id)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_identity_reads_antigravity_title_from_resume_launch_command() {
        let root = std::env::temp_dir().join(format!(
            "smelt-terminal-init-agy-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let conn = rusqlite::Connection::open(root.join("conversation_summaries.db")).unwrap();
        conn.execute_batch(
            "create table conversation_summaries (conversation_id text primary key, \
             title text not null default '');
             insert into conversation_summaries values ('a6480b37', 'Ep18 动态壁纸设计方案');",
        )
        .unwrap();
        drop(conn);
        let dir = root.to_str();

        let initial = initial_terminal_identity(
            None,
            Some("agy --dangerously-skip-permissions --conversation 'a6480b37'"),
            dir,
            None,
        )
        .expect("应从续接命令解析出 Antigravity 身份与标题");
        assert_eq!(initial.provider, "antigravity");
        assert_eq!(initial.conversation_id, "a6480b37");
        assert_eq!(initial.title.as_deref(), Some("Ep18 动态壁纸设计方案"));

        // 停机恢复时库里已有更新后的原生标题，应覆盖缓存的旧标题；库里没有（如未知会话或
        // Claude 这类无独立标题库的 CLI）时回退保留停机前记录的标题。
        let dormant = crate::terminal_resume::ResumeLaunch {
            run: "agy --conversation a6480b37".into(),
            launch: Some("agy".into()),
            provider: "antigravity".into(),
            conversation_id: "a6480b37".into(),
            title: Some("旧的兜底标题".into()),
        };
        let restored = initial_terminal_identity(Some(&dormant), None, dir, None).unwrap();
        assert_eq!(restored.title.as_deref(), Some("Ep18 动态壁纸设计方案"));

        let dormant_without_db = crate::terminal_resume::ResumeLaunch {
            run: "claude --resume c-1".into(),
            launch: Some("claude".into()),
            provider: "claude".into(),
            conversation_id: "c-1".into(),
            title: Some("停机前记录的标题".into()),
        };
        let restored_fallback =
            initial_terminal_identity(Some(&dormant_without_db), None, dir, None).unwrap();
        assert_eq!(restored_fallback.title.as_deref(), Some("停机前记录的标题"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
