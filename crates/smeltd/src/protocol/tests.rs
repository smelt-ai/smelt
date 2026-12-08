#[cfg(target_os = "macos")]
use super::auth::{
    KernelCodeIdentity, PeerAuditToken, PeerCodeIdentity, SystemPeerCodeIdentity,
    authenticate_event_client_with_verifier, first_party_event_client, self_audit_token,
};
use super::*;
#[cfg(target_os = "macos")]
use smelt_event_protocol::FirstPartyClientKind;
use smelt_event_protocol::{
    CORE_CAPABILITY_AUTOMATION_READ, CORE_CAPABILITY_CONVERSATION_WAKE,
    CORE_CAPABILITY_SESSION_READ, CORE_CAPABILITY_WORKSPACE_READ, CORE_TOPIC_SESSION_STATE_CHANGED,
    Capability, EVENT_BUS_PROTOCOL_VERSION, FIRST_PARTY_DESKTOP_PLUGIN_ID, PluginId, ProtocolRange,
    SubscribeErrorCode, SubscribeMessage, SubscribeRequest, SubscriptionDeclaration,
    SubscriptionId,
};
#[cfg(target_os = "macos")]
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::{
    io::{BufRead, BufReader, Write},
    net::Shutdown,
    path::PathBuf,
    time::Duration,
};

/// 测试里用确定性 token 代表一个进程实例：前 5 个字段填 0，第 6 个是 pid，
/// 末位放 pidversion，形状与内核给出的 audit token 一致。
#[cfg(target_os = "macos")]
fn token_for(pid: u32) -> PeerAuditToken {
    PeerAuditToken([0, 0, 0, 0, 0, pid, 0, pid])
}

#[cfg(target_os = "macos")]
fn peer(pid: u32, executable: Option<PathBuf>) -> PeerIdentity {
    PeerIdentity {
        pid,
        executable,
        audit_token: Some(token_for(pid)),
    }
}

#[cfg(not(target_os = "macos"))]
fn peer(pid: u32, executable: Option<PathBuf>) -> PeerIdentity {
    PeerIdentity { pid, executable }
}

#[cfg(target_os = "macos")]
struct FakePeerCodeIdentity {
    kernel: BTreeMap<u32, Result<KernelCodeIdentity, String>>,
    certs: BTreeMap<String, Result<Option<String>, String>>,
}

#[cfg(target_os = "macos")]
impl PeerCodeIdentity for FakePeerCodeIdentity {
    fn kernel_identity(&self, token: PeerAuditToken) -> Result<KernelCodeIdentity, String> {
        // daemon 侧查询的是本进程的真实 audit token，测试固定把它映射到 42 这条记录。
        let pid = if token == self_audit_token().expect("self audit token is available") {
            42
        } else {
            token.0[5]
        };
        self.kernel
            .get(&pid)
            .cloned()
            .unwrap_or_else(|| Err(format!("unexpected pid {pid}")))
    }

    fn static_cert_hash(&self, path: &std::path::Path) -> Result<Option<String>, String> {
        self.certs
            .get(&path.display().to_string())
            .cloned()
            .unwrap_or_else(|| Err(format!("unexpected static read {}", path.display())))
    }
}

#[cfg(target_os = "macos")]
fn kernel(team: Option<&str>, signing_id: Option<&str>) -> KernelCodeIdentity {
    KernelCodeIdentity {
        team: team.map(str::to_string),
        signing_id: signing_id.map(str::to_string),
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_kernel_verifier_inspects_the_running_test_process() {
    // 测试二进制是 ad-hoc 签的：无 team（ENOENT→None），查询本身必须成功。
    let identity = SystemPeerCodeIdentity
        .kernel_identity(self_audit_token().unwrap())
        .expect("kernel identity query must succeed");
    assert_eq!(identity.team, None);
}

fn identity(capabilities: &[&str]) -> AuthenticatedEventClient {
    AuthenticatedEventClient {
        plugin_id: PluginId::new("test.protocol").unwrap(),
        capabilities: capabilities
            .iter()
            .map(|capability| Capability::new(*capability).unwrap())
            .collect(),
    }
}

fn request(id: &str, topic: &str) -> serde_json::Value {
    serde_json::to_value(SubscribeRequest {
        protocol: ProtocolRange {
            min: EVENT_BUS_PROTOCOL_VERSION,
            max: EVENT_BUS_PROTOCOL_VERSION,
        },
        subscription: SubscriptionDeclaration {
            id: SubscriptionId::new(id).unwrap(),
            topics: vec![smelt_event_protocol::Topic::new(topic).unwrap()],
        },
    })
    .unwrap()
}

fn read_message(reader: &mut BufReader<RuntimeStream>) -> SubscribeMessage<serde_json::Value> {
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert!(!line.is_empty(), "event subscription closed unexpectedly");
    serde_json::from_str(&line).unwrap()
}

#[test]
fn versioned_subscription_streams_snapshot_and_event_and_cleans_up() {
    let event_hub = super::super::new_event_hub();
    let request = request("sessions", CORE_TOPIC_SESSION_STATE_CHANGED);
    let (server, client) = RuntimeStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let worker_hub = Arc::clone(&event_hub);
    let worker = thread::spawn(move || {
        handle_event_subscribe(
            server,
            Some(&request),
            Ok(identity(&[CORE_CAPABILITY_SESSION_READ])),
            &worker_hub,
        )
    });
    let mut reader = BufReader::new(client.try_clone().unwrap());
    assert!(matches!(
        read_message(&mut reader),
        SubscribeMessage::Snapshot { .. }
    ));

    event_hub
        .publish_session(&SessionState {
            id: "session-1".to_string(),
            revision: 1,
            ..Default::default()
        })
        .unwrap();
    let SubscribeMessage::Event { envelope, .. } = read_message(&mut reader) else {
        panic!("expected versioned event");
    };
    assert_eq!(envelope.topic.as_str(), CORE_TOPIC_SESSION_STATE_CHANGED);

    client.shutdown(Shutdown::Both).unwrap();
    worker.join().unwrap();
    let topics =
        BTreeSet::from([
            smelt_event_protocol::Topic::new(CORE_TOPIC_SESSION_STATE_CHANGED).unwrap(),
        ]);
    let replacement = event_hub
        .subscribe(
            PluginId::new("test.protocol").unwrap(),
            SubscriptionId::new("sessions").unwrap(),
            topics,
            &BTreeSet::from([Capability::new(CORE_CAPABILITY_SESSION_READ).unwrap()]),
        )
        .expect("disconnect must remove the prior subscription");
    drop(replacement);
}

#[test]
fn appearance_request_is_unicast_to_the_authenticated_local_subscription() {
    use smelt_event_protocol::{
        AppearanceApplyOutcome, AppearanceApplyRequested, CORE_TOPIC_APPEARANCE_APPLY_REQUESTED,
        FirstPartyClientKind,
    };
    let event_hub = super::super::new_event_hub();
    let mut request = request("appearance-desktop", CORE_TOPIC_SESSION_STATE_CHANGED);
    request["subscription"]["topics"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!(CORE_TOPIC_APPEARANCE_APPLY_REQUESTED));
    let desktop = peer(123, None);
    let (server, client) = RuntimeStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let worker_hub = Arc::clone(&event_hub);
    let worker_peer = desktop.clone();
    let worker = thread::spawn(move || {
        subscribe::handle_event_subscribe_with_peer(
            server,
            Some(&request),
            Ok(auth::first_party_event_client(
                FirstPartyClientKind::Desktop,
            )),
            Some(worker_peer),
            &worker_hub,
        )
    });
    let mut reader = BufReader::new(client.try_clone().unwrap());
    assert!(matches!(
        read_message(&mut reader),
        SubscribeMessage::Snapshot { .. }
    ));
    let pending = event_hub
        .appearance_requests
        .dispatch(std::collections::BTreeMap::from([(
            "appearance.theme".into(),
            serde_json::json!("unknown theme"),
        )]))
        .unwrap();
    let SubscribeMessage::Event { envelope, .. } = read_message(&mut reader) else {
        panic!("expected appearance request");
    };
    assert_eq!(
        envelope.topic.as_str(),
        CORE_TOPIC_APPEARANCE_APPLY_REQUESTED
    );
    let request: AppearanceApplyRequested = serde_json::from_value(envelope.payload).unwrap();
    event_hub
        .appearance_requests
        .respond(
            &desktop,
            &request.request_id,
            AppearanceApplyOutcome::Invalid {
                message: "未知主题".into(),
            },
        )
        .unwrap();
    assert!(matches!(pending.wait(Duration::from_secs(1)),
        Err(crate::app_requests::RequestError::Invalid(message)) if message == "未知主题"));
    client.shutdown(Shutdown::Both).unwrap();
    worker.join().unwrap();
}

#[test]
fn app_command_request_is_unicast_to_the_desktop_and_answered_by_receipt() {
    use smelt_event_protocol::{
        AppCommandOutcome, AppCommandRequest, AppCommandRequested,
        CORE_TOPIC_APP_COMMAND_REQUESTED, FirstPartyClientKind,
    };
    let event_hub = super::super::new_event_hub();
    let mut request = request("command-desktop", CORE_TOPIC_SESSION_STATE_CHANGED);
    request["subscription"]["topics"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!(CORE_TOPIC_APP_COMMAND_REQUESTED));
    let desktop = peer(123, None);
    let (server, client) = RuntimeStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let worker_hub = Arc::clone(&event_hub);
    let worker_peer = desktop.clone();
    let worker = thread::spawn(move || {
        subscribe::handle_event_subscribe_with_peer(
            server,
            Some(&request),
            Ok(auth::first_party_event_client(
                FirstPartyClientKind::Desktop,
            )),
            Some(worker_peer),
            &worker_hub,
        )
    });
    let mut reader = BufReader::new(client.try_clone().unwrap());
    assert!(matches!(
        read_message(&mut reader),
        SubscribeMessage::Snapshot { .. }
    ));
    // 只订了命令话题，不算外观的桌面。
    assert_eq!(
        event_hub
            .appearance_requests
            .dispatch(Default::default())
            .err(),
        Some(crate::app_requests::RequestError::NoDesktop)
    );
    let pending = event_hub
        .command_requests
        .dispatch(AppCommandRequest::Run {
            command: "smelt.app/open-view".into(),
            args: serde_json::json!({ "view": "hello/main" }),
        })
        .unwrap();
    let SubscribeMessage::Event { envelope, .. } = read_message(&mut reader) else {
        panic!("expected command request");
    };
    assert_eq!(envelope.topic.as_str(), CORE_TOPIC_APP_COMMAND_REQUESTED);
    let request: AppCommandRequested = serde_json::from_value(envelope.payload).unwrap();
    assert!(
        matches!(request.request, AppCommandRequest::Run { ref command, .. }
        if command == "smelt.app/open-view")
    );
    // 回执只认收到请求的那个进程。
    assert!(
        event_hub
            .command_requests
            .respond(
                &peer(456, None),
                &request.request_id,
                AppCommandOutcome::Done {
                    value: serde_json::json!(false),
                },
            )
            .is_err()
    );
    event_hub
        .command_requests
        .respond(
            &desktop,
            &request.request_id,
            AppCommandOutcome::Done {
                value: serde_json::json!(true),
            },
        )
        .unwrap();
    assert_eq!(
        pending.wait(Duration::from_secs(1)),
        Ok(serde_json::json!(true))
    );
    // 桌面断开就注销：之后的请求当场报没有桌面。
    client.shutdown(Shutdown::Both).unwrap();
    worker.join().unwrap();
    assert_eq!(
        event_hub
            .command_requests
            .dispatch(AppCommandRequest::List)
            .err(),
        Some(crate::app_requests::RequestError::NoDesktop)
    );
}

#[test]
fn appearance_subscription_is_rejected_without_local_peer() {
    use smelt_event_protocol::{CORE_TOPIC_APPEARANCE_APPLY_REQUESTED, FirstPartyClientKind};
    let event_hub = super::super::new_event_hub();
    let request = request("remote-appearance", CORE_TOPIC_APPEARANCE_APPLY_REQUESTED);
    let (server, client) = RuntimeStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let worker = thread::spawn(move || {
        handle_event_subscribe(
            server,
            Some(&request),
            Ok(auth::first_party_event_client(
                FirstPartyClientKind::Desktop,
            )),
            &event_hub,
        )
    });
    let mut reader = BufReader::new(client);
    assert!(matches!(
        read_message(&mut reader),
        SubscribeMessage::Error { .. }
    ));
    worker.join().unwrap();
}

/// origin/main（协议 v7）`DaemonStateEventClient::new` 发出的订阅请求原样：协议范围
/// `MIN_SUPPORTED(6)..=7`，订阅 id 为 `desktop-<uuid simple>`，topic 按
/// `SubscriptionShape::topics()` 的固定顺序。这里写字面量，避免测试随当前代码改动而变形。
fn v7_subscribe_request(topics: &[&str]) -> serde_json::Value {
    serde_json::json!({
        "protocol": { "min": 6, "max": 7 },
        "subscription": {
            "id": "desktop-0123456789abcdef0123456789abcdef",
            "topics": topics,
        },
    })
}

/// v7 `SubscriptionShape::CATALOG`（手机目录）。
const V7_CATALOG_TOPICS: &[&str] = &[
    "session.state_changed",
    "session.removed",
    "workspace.changed",
    "automations.changed",
];

/// v7 `SubscriptionShape::DESKTOP`（桌面核心订阅），含旧话题 `appearance.change_requested`。
const V7_DESKTOP_TOPICS: &[&str] = &[
    "session.state_changed",
    "session.removed",
    "workspace.changed",
    "automations.changed",
    "conversation.wake_requested",
    "appearance.change_requested",
    "project.changed",
    "agent_memory.changed",
    "terminal.notification",
    "terminal.progress",
];

/// v7 客户端身份恒为桌面第一方（见 origin/main `DaemonStateEventClient::new`）。
fn expect_v7_snapshot(request: serde_json::Value, local_peer: Option<PeerIdentity>) {
    let event_hub = super::super::new_event_hub();
    let (server, client) = RuntimeStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let worker = thread::spawn(move || {
        subscribe::handle_event_subscribe_with_peer(
            server,
            Some(&request),
            Ok(auth::first_party_event_client(
                smelt_event_protocol::FirstPartyClientKind::Desktop,
            )),
            local_peer,
            &event_hub,
        )
    });
    let mut reader = BufReader::new(client.try_clone().unwrap());
    let message = read_message(&mut reader);
    assert!(
        matches!(message, SubscribeMessage::Snapshot { .. }),
        "v7 subscription must be accepted, got {message:?}"
    );
    client.shutdown(Shutdown::Both).unwrap();
    worker.join().unwrap();
}

#[test]
fn v7_mobile_catalog_subscription_connects_to_new_runtime() {
    // 手机走远程配对：`handle_event_subscribe_op` 按桌面第一方身份、无本机对端处理。
    expect_v7_snapshot(v7_subscribe_request(V7_CATALOG_TOPICS), None);
}

#[test]
fn v7_local_desktop_core_subscription_connects_to_new_runtime() {
    expect_v7_snapshot(
        v7_subscribe_request(V7_DESKTOP_TOPICS),
        Some(peer(123, None)),
    );
}

#[test]
fn v7_remote_desktop_core_subscription_connects_to_new_runtime() {
    // 已配对的另一台旧桌面经远程通道接入，同样没有本机对端。
    expect_v7_snapshot(v7_subscribe_request(V7_DESKTOP_TOPICS), None);
}

#[test]
fn version_and_capability_rejections_are_explicit() {
    let event_hub = super::super::new_event_hub();
    let mut unsupported = request("sessions", CORE_TOPIC_SESSION_STATE_CHANGED);
    unsupported["protocol"] = serde_json::json!({
        "min": EVENT_BUS_PROTOCOL_VERSION + 1,
        "max": EVENT_BUS_PROTOCOL_VERSION + 2,
    });
    for (request, identity, expected) in [
        (
            unsupported,
            identity(&[CORE_CAPABILITY_SESSION_READ]),
            "unsupported event protocol range",
        ),
        (
            request("sessions", CORE_TOPIC_SESSION_STATE_CHANGED),
            identity(&[]),
            "missing subscribe capability",
        ),
    ] {
        let (server, client) = RuntimeStream::pair().unwrap();
        handle_event_subscribe(server, Some(&request), Ok(identity), &event_hub);
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).unwrap();
        assert!(line.contains(expected), "{line}");
    }
}

#[test]
fn first_party_auth_assigns_fixed_minimum_capabilities_from_peer_facts() {
    let root = std::env::current_dir()
        .unwrap()
        .join("target/peer-auth-tests");
    std::fs::create_dir_all(&root).unwrap();
    let daemon_executable = root.join("smeltd");
    // Windows 上桌面程序是 `smelt.exe`，兄弟校验按这个名字找。
    let desktop_executable = root.join(if cfg!(windows) { "smelt.exe" } else { "smelt" });
    std::fs::write(&daemon_executable, b"daemon").unwrap();
    std::fs::write(&desktop_executable, b"desktop").unwrap();
    let desktop_peer = peer(7, Some(desktop_executable.clone()));
    #[cfg(target_os = "macos")]
    let desktop = authenticate_event_client_with_verifier(
        &serde_json::json!({
            "auth": {
                "type": "first_party",
                "kind": "desktop"
            }
        }),
        &desktop_peer,
        42,
        &daemon_executable,
        &FakePeerCodeIdentity {
            kernel: BTreeMap::from([(42, Ok(kernel(None, None))), (7, Ok(kernel(None, None)))]),
            certs: BTreeMap::from([
                (daemon_executable.display().to_string(), Ok(None)),
                (desktop_executable.display().to_string(), Ok(None)),
            ]),
        },
    )
    .unwrap();
    #[cfg(not(target_os = "macos"))]
    let desktop = super::auth::authenticate_event_client_for_platform(
        &serde_json::json!({
            "auth": {
                "type": "first_party",
                "kind": "desktop"
            }
        }),
        &desktop_peer,
        42,
        &daemon_executable,
    )
    .unwrap();
    assert_eq!(desktop.plugin_id.as_str(), FIRST_PARTY_DESKTOP_PLUGIN_ID);
    assert_eq!(
        desktop.capabilities,
        BTreeSet::from([
            Capability::new(CORE_CAPABILITY_SESSION_READ).unwrap(),
            Capability::new(CORE_CAPABILITY_WORKSPACE_READ).unwrap(),
            Capability::new(CORE_CAPABILITY_AUTOMATION_READ).unwrap(),
            Capability::new(CORE_CAPABILITY_CONVERSATION_WAKE).unwrap(),
            Capability::new(smelt_event_protocol::CORE_CAPABILITY_APPEARANCE_CONTROL).unwrap(),
            Capability::new(smelt_event_protocol::CORE_CAPABILITY_APP_COMMAND).unwrap(),
        ])
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn first_party_auth_rejects_kind_spoofing_and_untrusted_peers() {
    let daemon_executable = PathBuf::from("/Applications/Smelt.app/Contents/MacOS/smeltd");
    let self_peer = peer(42, Some(daemon_executable.clone()));
    let error = authenticate_event_client(
        &serde_json::json!({
            "auth": {"type": "first_party", "kind": "desktop"}
        }),
        &self_peer,
        42,
        &daemon_executable,
    )
    .unwrap_err();
    assert!(
        error.contains("smeltd itself is not an event client"),
        "{error}"
    );

    #[cfg(target_os = "macos")]
    let error = authenticate_event_client_with_verifier(
        &serde_json::json!({
            "auth": {"type": "first_party", "kind": "desktop"}
        }),
        &peer(7, Some(PathBuf::from("/usr/local/bin/smelt"))),
        42,
        &daemon_executable,
        &FakePeerCodeIdentity {
            kernel: BTreeMap::from([
                (42, Ok(kernel(Some("SMELTTEAM"), Some("smeltd")))),
                (
                    7,
                    Ok(kernel(Some("EVILTEAM"), Some("com.example.attacker"))),
                ),
            ]),
            certs: BTreeMap::new(),
        },
    )
    .unwrap_err();
    #[cfg(not(target_os = "macos"))]
    let error = authenticate_event_client(
        &serde_json::json!({
            "auth": {"type": "first_party", "kind": "desktop"}
        }),
        &peer(7, Some(PathBuf::from("/usr/local/bin/smelt"))),
        42,
        &daemon_executable,
    )
    .unwrap_err();
    #[cfg(target_os = "macos")]
    // 签名身份在场即是唯一分类依据：非第一方签名 id 直接拒绝，basename 无权翻案。
    assert!(error.contains("is not first-party"), "{error}");
    #[cfg(not(target_os = "macos"))]
    assert!(error.contains("not an authenticated first-party"));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_auth_accepts_the_signed_app_desktop_but_not_basename_alone() {
    let daemon = PathBuf::from("/Users/test/.smelt/bin/smeltd");
    let desktop = PathBuf::from("/Applications/Smelt.app/Contents/MacOS/smelt");
    let impostor = PathBuf::from("/untrusted/smelt");
    let renamed_team_binary = PathBuf::from("/Applications/Other.app/Contents/MacOS/smelt");
    let verifier = FakePeerCodeIdentity {
        kernel: BTreeMap::from([
            (42, Ok(kernel(Some("SMELTTEAM"), Some("smeltd")))),
            (7, Ok(kernel(Some("SMELTTEAM"), Some("com.zzfn.smelt")))),
            (
                9,
                Ok(kernel(Some("EVILTEAM"), Some("com.example.impostor"))),
            ),
            (
                10,
                Ok(kernel(Some("SMELTTEAM"), Some("com.zzfn.other-product"))),
            ),
        ]),
        certs: BTreeMap::new(),
    };
    let authenticated = authenticate_event_client_with_verifier(
        &serde_json::json!({
            "auth": {
                "type": "first_party",
                "kind": "desktop"
            }
        }),
        &peer(7, Some(desktop)),
        42,
        &daemon,
        &verifier,
    )
    .unwrap();
    assert_eq!(
        authenticated,
        first_party_event_client(FirstPartyClientKind::Desktop)
    );

    let error = authenticate_event_client_with_verifier(
        &serde_json::json!({
            "auth": {"type": "first_party", "kind": "desktop"}
        }),
        &peer(9, Some(impostor)),
        42,
        &daemon,
        &verifier,
    )
    .unwrap_err();
    // 分型直接拒绝：非第一方签名 id，不再看 basename。
    assert!(error.contains("is not first-party"), "{error}");

    let error = authenticate_event_client_with_verifier(
        &serde_json::json!({
            "auth": {"type": "first_party", "kind": "desktop"}
        }),
        &peer(10, Some(renamed_team_binary)),
        42,
        &daemon,
        &verifier,
    )
    .unwrap_err();
    // 同上：本队签名的其他产品（com.zzfn.other-product）改名成 smelt 也不认。
    assert!(error.contains("is not first-party"), "{error}");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_auth_classifies_by_kernel_identity_when_path_is_unavailable() {
    // 2026-09-18 事故回归：磁盘二进制被换名换掉后老进程还活着，proc_pidpath
    // ENOENT（executable=None），但内核 code identity 照常可得——生产
    // first-party 鉴权必须照常通过，不能跟着文件系统状态走。
    let daemon = PathBuf::from("/Users/test/.smelt/bin/smeltd");
    let verifier = FakePeerCodeIdentity {
        kernel: BTreeMap::from([
            (42, Ok(kernel(Some("SMELTTEAM"), Some("smeltd")))),
            (7, Ok(kernel(Some("SMELTTEAM"), Some("com.zzfn.smelt")))),
        ]),
        certs: BTreeMap::new(),
    };
    let authenticated = authenticate_event_client_with_verifier(
        &serde_json::json!({
            "auth": {
                "type": "first_party",
                "kind": "desktop"
            }
        }),
        &peer(7, None),
        42,
        &daemon,
        &verifier,
    )
    .unwrap();
    assert_eq!(
        authenticated,
        first_party_event_client(FirstPartyClientKind::Desktop)
    );

    // 无 token 且无路径 → 无从判定身份，拒绝。
    let no_identity = PeerIdentity {
        pid: 7,
        executable: None,
        audit_token: None,
    };
    let error = authenticate_event_client_with_verifier(
        &serde_json::json!({
            "auth": {"type": "first_party", "kind": "desktop"}
        }),
        &no_identity,
        42,
        &daemon,
        &verifier,
    )
    .unwrap_err();
    assert!(
        error.contains("neither a first-party kernel identity nor an executable path"),
        "{error}"
    );

    // 有 token 但内核查询失败（进程已死/复用）→ fail closed，不退化到路径。
    let error = authenticate_event_client_with_verifier(
        &serde_json::json!({
            "auth": {"type": "first_party", "kind": "desktop"}
        }),
        &peer(
            7,
            Some(PathBuf::from(
                "/Applications/Smelt.app/Contents/MacOS/smelt",
            )),
        ),
        42,
        &daemon,
        &FakePeerCodeIdentity {
            kernel: BTreeMap::from([
                (42, Ok(kernel(Some("SMELTTEAM"), Some("smeltd")))),
                (
                    7,
                    Err("csops identity for pid 7 failed: errno ESRCH".to_string()),
                ),
            ]),
            certs: BTreeMap::new(),
        },
    )
    .unwrap_err();
    assert!(error.contains("ESRCH"), "{error}");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_auth_accepts_matching_local_certificate_without_team_identifier() {
    let daemon = PathBuf::from("/Users/test/.smelt/bin/smeltd");
    let desktop = PathBuf::from("/Applications/Smelt.app/Contents/MacOS/smelt");
    let authenticated = authenticate_event_client_with_verifier(
        &serde_json::json!({
            "auth": {"type": "first_party", "kind": "desktop"}
        }),
        &peer(7, Some(desktop.clone())),
        42,
        &daemon,
        &FakePeerCodeIdentity {
            kernel: BTreeMap::from([
                (42, Ok(kernel(None, Some("smeltd")))),
                (7, Ok(kernel(None, Some("com.zzfn.smelt")))),
            ]),
            certs: BTreeMap::from([
                (
                    daemon.display().to_string(),
                    Ok(Some("local-cert".to_string())),
                ),
                (
                    desktop.display().to_string(),
                    Ok(Some("local-cert".to_string())),
                ),
            ]),
        },
    )
    .unwrap();
    assert_eq!(
        authenticated.plugin_id.as_str(),
        FIRST_PARTY_DESKTOP_PLUGIN_ID
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_auth_uses_running_pid_identity_and_rejects_team_mismatch() {
    let daemon = PathBuf::from("/Users/test/.smelt/bin/smeltd");
    let desktop = PathBuf::from("/Applications/Smelt.app/Contents/MacOS/smelt");
    let verifier = FakePeerCodeIdentity {
        kernel: BTreeMap::from([
            (42, Ok(kernel(Some("SMELTTEAM"), Some("smeltd")))),
            (7, Ok(kernel(Some("OTHERTEAM"), Some("com.zzfn.smelt")))),
        ]),
        certs: BTreeMap::new(),
    };

    let error = authenticate_event_client_with_verifier(
        &serde_json::json!({
            "auth": {"type": "first_party", "kind": "desktop"}
        }),
        &peer(7, Some(desktop)),
        42,
        &daemon,
        &verifier,
    )
    .unwrap_err();
    assert!(error.contains("not an authenticated first-party"));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_peer_identity_reads_a_real_audit_token_from_the_socket() {
    // LOCAL_PEERTOKEN 取不到时代码会静默退化为 audit_token: None，而那会让所有鉴权全部
    // 失败。这里用真实 socket 验证内核确实返回 token，且其 pid 字段与对端一致。
    let (server, _client) = RuntimeStream::pair().unwrap();
    let identity = super::auth::system_peer_identity(&server).unwrap();
    assert_eq!(identity.pid, std::process::id());
    let token = identity
        .audit_token
        .expect("kernel provides an audit token for a Unix socket peer");
    assert_eq!(token.0[5], std::process::id());
    // 同一进程的 token 应与 task_info 读到的一致。
    assert_eq!(token, self_audit_token().unwrap());
    // 真实签名查询也应能用这个 token 跑通。
    assert!(SystemPeerCodeIdentity.kernel_identity(token).is_ok());
}

#[cfg(target_os = "macos")]
#[test]
fn probe_identity_print_for_spawned_copy() {
    // 只给 macos_local_signed_kernel_identity_values 派生的子进程用：
    // 父进程正常跑单测时 env 未设置，直接返回。
    if std::env::var_os("SMELTD_IDENTITY_PROBE_CHILD").is_none() {
        return;
    }
    let identity = SystemPeerCodeIdentity
        .kernel_identity(self_audit_token().unwrap())
        .expect("child identity query");
    println!(
        "SMELTD_IDENTITY_PROBE team={:?} signing_id={:?}",
        identity.team, identity.signing_id
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_local_signed_kernel_identity_values() {
    // 本地自签名进程的内核身份形状：team 应为 None（无 Apple team），
    // signing-id 应为签名时 -i 指定的值。把测试二进制拷一份、自签名后拉起来
    // 自查——这是截图场景里那类构建，不覆盖它就等于没覆盖生产。
    // 需要本机 "Smelt Local Signing" 身份（setup-codesign-identity.sh）；
    // 没有（CI 裸机）则大声跳过。codesign 卡住超过 60s 也跳过，绝不 hanging suite。
    if std::process::Command::new("security")
        .args(["find-certificate", "-c", "Smelt Local Signing"])
        .output()
        .map(|output| !output.status.success())
        .unwrap_or(true)
    {
        eprintln!("SKIP: 本机没有 Smelt Local Signing 身份");
        return;
    }
    let dir = std::env::current_dir()
        .unwrap()
        .join("target/identity-probe-tests");
    std::fs::create_dir_all(&dir).unwrap();
    let copy = dir.join(format!("probe-child-{}", std::process::id()));
    let _ = std::fs::remove_file(&copy);
    std::fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();

    let sign_copy = copy.clone();
    let sign_status = std::thread::scope(|scope| {
        let (sender, receiver) = std::sync::mpsc::channel();
        scope.spawn(move || {
            let _ = sender.send(
                std::process::Command::new("codesign")
                    .args([
                        "--force",
                        "--sign",
                        "Smelt Local Signing",
                        "--identifier",
                        "smeltd-probe",
                    ])
                    .arg(&sign_copy)
                    .output(),
            );
        });
        receiver.recv_timeout(std::time::Duration::from_secs(60))
    });
    let Ok(Ok(sign_output)) = sign_status else {
        eprintln!("SKIP: codesign 无响应（钥匙串可能在弹框要密码）");
        let _ = std::fs::remove_file(&copy);
        return;
    };
    assert!(
        sign_output.status.success(),
        "codesign 失败：{}",
        String::from_utf8_lossy(&sign_output.stderr)
    );

    let mut child = std::process::Command::new(&copy)
        .env("SMELTD_IDENTITY_PROBE_CHILD", "1")
        .args([
            "probe_identity_print_for_spawned_copy",
            "--nocapture",
            "--test-threads=1",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn signed copy");
    let mut output = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let status = loop {
        match child.try_wait().expect("try_wait") {
            Some(status) => break status,
            None if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            None => {
                child.kill().ok();
                panic!("签名副本 60s 内没跑完，自查失败");
            }
        }
    };
    use std::io::Read;
    child
        .stdout
        .take()
        .unwrap()
        .read_to_end(&mut output)
        .unwrap();
    let _ = std::fs::remove_file(&copy);
    assert!(status.success(), "签名副本退出码非零");
    let output = String::from_utf8_lossy(&output);
    let marker = output
        .lines()
        .find(|line| line.contains("SMELTD_IDENTITY_PROBE"))
        .unwrap_or_else(|| panic!("子进程没输出身份行：{output}"));
    assert!(
        marker.contains("team=None"),
        "本地自签名应无 team：{marker}"
    );
    assert!(
        marker.contains("signing_id=Some(\"smeltd-probe\")"),
        "内核 signing-id 应与 codesign -i 一致：{marker}"
    );
}

/// 探针进程认这个变量；平时跑单测时探针直接返回。
#[cfg(target_os = "macos")]
const REPLACEMENT_PROBE_ENV: &str = "SMELTD_REPLACEMENT_PROBE_CHILD";

#[cfg(target_os = "macos")]
#[test]
fn macos_kernel_identity_survives_binary_replacement() {
    // 活体回归：进程运行中把它的二进制文件原地换掉（rename 语义，和安装器同一招），
    // 再查它的身份必须成功且一致。
    //
    // 背景：旧实现（Security framework 动态查询）在**签名构建**于此报 -67034
    // （生产实证×2：昨天 CheckValidity，今天 SigningInformation 链）。
    // ad-hoc 下旧链条碰巧不报错（无 CMS 可比）——这也正是 dev 难以复现生产
    // 故障的原因。新路径只问内核，对构建类型无依赖，一律免疫；Fake 永远
    // 表达不出这条（它不进框架）。
    //
    // 换的是测试二进制的一份拷贝，由拷贝拉起的探针进程查自己的身份。不能换正在跑的
    // 测试二进制本身：同一个测试进程里还有别的用例并发读它（证书、拷贝），会读到垃圾；
    // 进程中途被杀时，坏文件还会一直留在 target 里。
    let dir = std::env::temp_dir().join(format!(
        "smeltd-identity-replacement-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    struct RemoveDir(PathBuf);
    impl Drop for RemoveDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = RemoveDir(dir.clone());
    let copy = dir.join("probe");
    std::fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();

    let mut probe = std::process::Command::new(&copy)
        .env(REPLACEMENT_PROBE_ENV, "1")
        .args([
            "--exact",
            "protocol::tests::replacement_probe_child",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn probe copy");
    /// 不管测试怎么结束都收掉探针，并让看门狗退出（否则它可能在 pid 被复用后误杀）。
    struct KillOnDrop(
        std::process::Child,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
    );
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
            self.1.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    let mut stdin = probe.stdin.take().unwrap();
    let mut stdout = std::io::BufReader::new(probe.stdout.take().unwrap());
    let mut stderr = probe.stderr.take().unwrap();
    // 看门狗：60 秒内没走完就杀掉探针，读端随之 EOF，测试失败而不是挂住。
    let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let finished = std::sync::Arc::clone(&finished);
        let pid = probe.id() as libc::pid_t;
        std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while std::time::Instant::now() < deadline {
                if finished.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            // SAFETY: 只传整数、不碰内存；pid 是这个测试拉起的探针进程。
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        });
    }
    let probe = KillOnDrop(probe, finished);

    // 探针先报一次身份，然后停在 stdin 上等我们换文件。
    let before = read_probe_line(&mut stdout, "before=");
    // 原地换掉运行中二进制的文件（新 inode；运行中进程不受影响）。
    // 注意：绝不能原地写旧 inode——内核会按代码签名 crash 直接 SIGKILL 进程。
    let replacement = dir.join("probe.new");
    std::fs::write(&replacement, b"not-a-macho-at-all").unwrap();
    std::fs::rename(&replacement, &copy).unwrap();
    {
        use std::io::Write as _;
        writeln!(stdin, "replaced").unwrap();
    }
    let during = read_probe_line(&mut stdout, "during=");
    assert_eq!(before, during, "换文件前后内核身份必须一致");

    let mut rest = String::new();
    {
        use std::io::Read as _;
        let _ = stdout.read_to_string(&mut rest);
    }
    let mut probe = probe;
    let status = probe.0.wait().unwrap();
    let mut err = String::new();
    {
        use std::io::Read as _;
        let _ = stderr.read_to_string(&mut err);
    }
    assert!(status.success(), "探针失败：{status}\n{rest}\n{err}");
    assert!(
        rest.contains("1 passed"),
        "探针必须真的跑过（改名后 --exact 匹配不到也会返回成功）：{rest}"
    );
}

/// 读探针输出，直到出现带 `prefix` 的那一行，返回它后面的内容。探针卡住时由看门狗杀掉，
/// 这里读到 EOF 就失败，不会挂住测试。
#[cfg(target_os = "macos")]
fn read_probe_line(reader: &mut impl std::io::BufRead, prefix: &str) -> String {
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            panic!("探针没有输出 {prefix}（已退出或被看门狗杀掉）");
        }
        // libtest 先打出「test xxx ... 」不换行，探针的第一行会接在它后面，不能按行首匹配。
        if let Some(at) = line.find(prefix) {
            return line[at + prefix.len()..].trim_end().to_string();
        }
    }
}

/// 只在 `macos_kernel_identity_survives_binary_replacement` 拉起的拷贝里有意义：
/// 报一次自己的内核身份，等父进程把自己的二进制换掉，再报一次。
#[cfg(target_os = "macos")]
#[test]
#[ignore = "由 macos_kernel_identity_survives_binary_replacement 在独立进程里启动"]
fn replacement_probe_child() {
    if std::env::var_os(REPLACEMENT_PROBE_ENV).is_none() {
        return;
    }
    let verifier = SystemPeerCodeIdentity;
    let token = self_audit_token().expect("self audit token");
    let before = verifier
        .kernel_identity(token)
        .expect("identity query must succeed");
    println!("before={before:?}");
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).unwrap();
    let during = verifier
        .kernel_identity(token)
        .expect("identity must survive on-disk replacement (this was -67034)");
    println!("during={during:?}");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_auth_rejects_mismatched_local_certificates() {
    // Local leg 否定：证书不同 → 拒绝（且有证书就不进 debug sibling leg）。
    let daemon = PathBuf::from("/Users/test/.smelt/bin/smeltd");
    let desktop = PathBuf::from("/Applications/Smelt.app/Contents/MacOS/smelt");
    let error = authenticate_event_client_with_verifier(
        &serde_json::json!({
            "auth": {"type": "first_party", "kind": "desktop"}
        }),
        &peer(7, Some(desktop.clone())),
        42,
        &daemon,
        &FakePeerCodeIdentity {
            kernel: BTreeMap::from([
                (42, Ok(kernel(None, Some("smeltd")))),
                (7, Ok(kernel(None, Some("com.zzfn.smelt")))),
            ]),
            certs: BTreeMap::from([
                (
                    daemon.display().to_string(),
                    Ok(Some("local-cert-daemon".to_string())),
                ),
                (
                    desktop.display().to_string(),
                    Ok(Some("local-cert-attacker".to_string())),
                ),
            ]),
        },
    )
    .unwrap_err();
    assert!(
        error.contains("not an authenticated first-party"),
        "{error}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_auth_rejects_mixed_cert_and_certless_sides() {
    // 单边有证书（local daemon + ad-hoc peer）：与旧 `(Signed, Unsigned) =>
    // false` 一致，直接拒绝——即使 debug 构建也不进 sibling 通道。
    let daemon = PathBuf::from("/Users/test/.smelt/bin/smeltd");
    let desktop = PathBuf::from("/Applications/Smelt.app/Contents/MacOS/smelt");
    let error = authenticate_event_client_with_verifier(
        &serde_json::json!({
            "auth": {"type": "first_party", "kind": "desktop"}
        }),
        &peer(7, Some(desktop.clone())),
        42,
        &daemon,
        &FakePeerCodeIdentity {
            kernel: BTreeMap::from([
                (42, Ok(kernel(None, Some("smeltd")))),
                (7, Ok(kernel(None, Some("com.zzfn.smelt")))),
            ]),
            certs: BTreeMap::from([
                (
                    daemon.display().to_string(),
                    Ok(Some("local-cert".to_string())),
                ),
                (desktop.display().to_string(), Ok(None)),
            ]),
        },
    )
    .unwrap_err();
    assert!(
        error.contains("not an authenticated first-party"),
        "{error}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_auth_rejects_peers_without_an_audit_token() {
    // 没有 audit token 就无法避开 pid 复用竞态，此时必须拒绝，而不是退回用 pid 查签名。
    let daemon = PathBuf::from("/Users/test/.smelt/bin/smeltd");
    let error = authenticate_event_client_with_verifier(
        &serde_json::json!({
            "auth": {"type": "first_party", "kind": "desktop"}
        }),
        &PeerIdentity {
            pid: 7,
            executable: Some(PathBuf::from(
                "/Applications/Smelt.app/Contents/MacOS/smelt",
            )),
            audit_token: None,
        },
        42,
        &daemon,
        &FakePeerCodeIdentity {
            kernel: BTreeMap::new(),
            certs: BTreeMap::new(),
        },
    )
    .unwrap_err();
    assert!(error.contains("did not provide an audit token"), "{error}");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_unsigned_auth_is_limited_to_exact_development_siblings() {
    let root = std::env::current_dir()
        .unwrap()
        .join("target/unsigned-peer-auth-tests");
    std::fs::create_dir_all(&root).unwrap();
    let daemon = root.join("smeltd");
    let desktop = root.join("smelt");
    let elsewhere = root.join("elsewhere/smelt");
    std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
    for executable in [&daemon, &desktop, &elsewhere] {
        std::fs::write(executable, b"unsigned").unwrap();
    }
    let verifier = FakePeerCodeIdentity {
        kernel: BTreeMap::from([
            (42, Ok(kernel(None, None))),
            (7, Ok(kernel(None, None))),
            (8, Ok(kernel(None, None))),
        ]),
        certs: BTreeMap::from([
            (daemon.display().to_string(), Ok(None)),
            (desktop.display().to_string(), Ok(None)),
            (elsewhere.display().to_string(), Ok(None)),
        ]),
    };

    authenticate_event_client_with_verifier(
        &serde_json::json!({
            "auth": {"type": "first_party", "kind": "desktop"}
        }),
        &peer(7, Some(desktop)),
        42,
        &daemon,
        &verifier,
    )
    .unwrap();
    assert!(
        authenticate_event_client_with_verifier(
            &serde_json::json!({
                "auth": {"type": "first_party", "kind": "desktop"}
            }),
            &peer(8, Some(elsewhere)),
            42,
            &daemon,
            &verifier,
        )
        .is_err()
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn wire_auth_rejects_capability_escalation_and_removed_plugin_auth() {
    let peer = peer(42, None);
    let daemon_executable = PathBuf::from("/Applications/Smelt.app/Contents/MacOS/smeltd");
    let escalation = authenticate_event_client(
        &serde_json::json!({
            "auth": {
                "type": "first_party",
                "kind": "desktop",
                "capabilities": ["task.read"]
            }
        }),
        &peer,
        42,
        &daemon_executable,
    )
    .unwrap_err();
    assert!(escalation.contains("unknown field"));

    let plugin = authenticate_event_client(
        &serde_json::json!({
            "auth": {
                "type": "plugin",
                "credential": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            }
        }),
        &peer,
        42,
        &daemon_executable,
    )
    .unwrap_err();
    assert!(plugin.contains("unknown variant"));
}

#[test]
fn client_message_after_subscribe_closes_socket_and_reclaims_reader_worker() {
    let event_hub = super::super::new_event_hub();
    let request = request("sessions", CORE_TOPIC_SESSION_STATE_CHANGED);
    let (server, mut client) = RuntimeStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let worker_hub = Arc::clone(&event_hub);
    let worker = thread::spawn(move || {
        handle_event_subscribe(
            server,
            Some(&request),
            Ok(identity(&[CORE_CAPABILITY_SESSION_READ])),
            &worker_hub,
        )
    });
    let mut reader = BufReader::new(client.try_clone().unwrap());
    assert!(matches!(
        read_message(&mut reader),
        SubscribeMessage::Snapshot { .. }
    ));
    // 订阅建立后客户端不该再说话：以前的 ack 现在也只是一行多余的输入。
    writeln!(client, r#"{{"type":"ack"}}"#).unwrap();
    let SubscribeMessage::Error { code, .. } = read_message(&mut reader) else {
        panic!("unexpected client input should be a structured protocol error");
    };
    assert_eq!(code, SubscribeErrorCode::Rejected);
    let mut eof = String::new();
    assert_eq!(reader.read_line(&mut eof).unwrap(), 0);
    worker
        .join()
        .expect("subscription and reader workers must exit");
}

/// 停机握着写锁时，新的终端打开拿许可要立刻被拒，不能排队：排队就是等到进程 exec、
/// 连接被无声关掉。同一线程里测，排队就会死锁，测试挂住即失败。
#[test]
fn spawn_permit_is_refused_without_queueing_once_shutdown_begins() {
    let gate = std::sync::RwLock::new(());
    let first = crate::acquire_spawn_permit(&gate, false).expect("平时拿得到许可");
    let second = crate::acquire_spawn_permit(&gate, false).expect("许可可以并存");
    drop((first, second));
    // 停机已置标记、还没拿到写锁。
    assert!(crate::acquire_spawn_permit(&gate, true).is_err());
    // 停机握着写锁。
    let _shutdown = gate.write().unwrap();
    assert!(crate::acquire_spawn_permit(&gate, false).is_err());
}

#[test]
fn daemon_stopping_reply_carries_a_typed_code_and_plain_errors_do_not() {
    use smelt_runtime_client::protocol::daemon::TerminalOpenErrorCode;
    let header = |reply: Vec<u8>| -> serde_json::Value {
        let line = reply.split(|byte| *byte == b'\n').next().unwrap().to_vec();
        serde_json::from_slice(&line).unwrap()
    };
    let stopping = header(terminal_error_reply(
        "The runtime is shutting down",
        Some(TerminalOpenErrorCode::DaemonStopping),
        24,
        80,
    ));
    assert_eq!(stopping["ok"], false);
    assert_eq!(stopping["code"], "daemon_stopping");
    assert_eq!(stopping["replay_len"], 0);
    let plain = header(terminal_error_reply(
        "The terminal session doesn't exist",
        None,
        24,
        80,
    ));
    assert_eq!(plain["err"], "The terminal session doesn't exist");
    assert!(plain.get("code").is_none());
}
