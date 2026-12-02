//! 协议一致性：用客户端真正用的 `smelt_runtime_client` 打真正的分发器 `handle_conn`。
//!
//! 连接器每次给出一对 socket，另一端在新线程里交给 `handle_conn`，和运行时以后接
//! iroh 流的方式相同。`event_subscribe` 要校验对端进程身份，进程内 socketpair 过不了，
//! 由 `protocol/tests.rs` 用假身份提供者覆盖。

use super::*;
use smelt_core::control_api::SessionList;
use smelt_runtime_client::protocol::control::{
    CONTROL_API_VERSION, ControlClientError, ControlErrorCode, EmptyParams,
    EventProtocolDescription, SUPPORTED_CONTROL_METHODS,
};
use smelt_runtime_client::protocol::daemon::DaemonOperation;
use smelt_runtime_client::{DEFAULT_REQUEST_TIMEOUT, RequestError, RuntimeClient};

const TEST_EXE_MTIME: u64 = 4242;

fn in_process_runtime() -> RuntimeClient {
    in_process_runtime_as(Principal::Local)
}

/// 每条连接都按 `principal` 分发：iroh 流进来时就是这样带上对端身份的。
fn in_process_runtime_as(principal: Principal) -> RuntimeClient {
    let server = ServerShared {
        sessions: new_sessions(),
        acp_sessions: new_test_acp_sessions(),
        workspace_directory: new_test_workspace_directory(),
        automations: new_test_automation_store(),
        exe_mtime: TEST_EXE_MTIME,
        daemon_fingerprint: None,
        event_hub: new_event_hub(),
    };
    RuntimeClient::new(move || {
        let (client, server_end) = RuntimeStream::pair()?;
        let context = server.context(principal.clone());
        thread::spawn(move || handle_conn(server_end, context));
        Ok(client)
    })
}

/// 未配对的远程设备只能提交配对码：连 describe 都拒绝，码不对也拒绝。
#[test]
fn unpaired_devices_can_only_submit_a_pairing_code() {
    let stranger = in_process_runtime_as(Principal::Unpaired("stranger".to_string()));
    let ControlClientError::Protocol(error) = stranger.describe().unwrap_err() else {
        panic!("未配对设备调 describe 应收到运行时的拒绝");
    };
    assert_eq!(error.code, ControlErrorCode::PermissionDenied);

    let error = stranger
        .call::<smelt_core::control_api::DevicePair>(
            &smelt_core::remote_config::PairParams {
                code: "NOPE-NOPE".to_string(),
                name: "phone".to_string(),
            },
            DEFAULT_REQUEST_TIMEOUT,
        )
        .unwrap_err();
    let ControlClientError::Protocol(error) = error else {
        panic!("错误的配对码应收到运行时的拒绝：{error:?}");
    };
    assert_eq!(error.code, ControlErrorCode::PermissionDenied);

    let open = stranger.request(
        &serde_json::json!({ "op": DaemonOperation::List }),
        DEFAULT_REQUEST_TIMEOUT,
    );
    assert!(
        matches!(open, Err(RequestError::Closed)),
        "未配对设备的非控制请求直接断开：{open:?}"
    );
}

/// 配对过的设备和本机一样拥有全部能力。
#[test]
fn paired_devices_get_the_full_api() {
    let device = in_process_runtime_as(Principal::Device("laptop".to_string()));
    assert_eq!(device.describe().unwrap().daemon.exe_mtime, TEST_EXE_MTIME);
}

#[test]
fn describe_reports_protocol_version_methods_and_platform() {
    let result = in_process_runtime().describe().unwrap();

    assert_eq!(result.control.current_version, CONTROL_API_VERSION);
    assert_eq!(
        result.control.methods,
        SUPPORTED_CONTROL_METHODS
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    );
    assert_eq!(result.daemon.version, smelt_version::VERSION);
    assert_eq!(result.daemon.exe_mtime, TEST_EXE_MTIME);
    assert_eq!(result.daemon.os.as_deref(), Some(std::env::consts::OS));
    assert_eq!(result.daemon.arch.as_deref(), Some(std::env::consts::ARCH));
    // 测试进程不开 SQLite 路由，运行时身份读不到；持久化由 runtime_identity 的单测覆盖。
    assert_eq!(result.daemon.runtime_id, None);
    // 客户端订阅前靠这几项判断解不解得了这个运行时推来的投影。
    assert_eq!(
        result.events,
        Some(EventProtocolDescription {
            protocol_version: smelt_event_protocol::EVENT_BUS_PROTOCOL_VERSION,
            projection_version: smelt_event_protocol::CORE_PROJECTION_VERSION,
            session_projection_version: smelt_event_protocol::CORE_SESSION_PROJECTION_VERSION,
            session_state_schema_version: smelt_event_protocol::CORE_SESSION_STATE_SCHEMA_VERSION,
        })
    );
}

#[test]
fn typed_control_call_round_trips_through_the_dispatcher() {
    let result = in_process_runtime()
        .call::<SessionList>(&EmptyParams::default(), DEFAULT_REQUEST_TIMEOUT)
        .unwrap();

    assert!(result.sessions.is_empty());
}

#[test]
fn control_version_outside_the_supported_range_is_a_structured_error() {
    let error = in_process_runtime()
        .call_with_version::<SessionList>(
            CONTROL_API_VERSION + 1,
            &EmptyParams::default(),
            DEFAULT_REQUEST_TIMEOUT,
        )
        .unwrap_err();

    let ControlClientError::Protocol(error) = error else {
        panic!("expected a protocol error, got {error}");
    };
    assert_eq!(error.code, ControlErrorCode::UnsupportedVersion);
}

#[test]
fn first_frame_request_returns_the_handler_response() {
    let response = in_process_runtime()
        .request(
            &serde_json::json!({ "op": DaemonOperation::Version }),
            DEFAULT_REQUEST_TIMEOUT,
        )
        .unwrap();

    assert_eq!(response["exe_mtime"], TEST_EXE_MTIME);
    assert_eq!(response["pid"], std::process::id());
}

/// 运行时不认识的 op 直接断开、不回包。客户端据此判断「老运行时不支持」，
/// 所以这个行为本身是契约。
#[test]
fn unknown_operation_closes_without_a_response() {
    let error = in_process_runtime()
        .request(
            &serde_json::json!({ "op": "not_a_real_operation" }),
            DEFAULT_REQUEST_TIMEOUT,
        )
        .unwrap_err();

    assert!(matches!(error, RequestError::Closed), "{error}");
}

fn git_repo_with_change(tag: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!(
        "smeltd-git-{tag}-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?} failed");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "t@t"]);
    git(&["config", "user.name", "t"]);
    std::fs::write(root.join("f.txt"), "before\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-qm", "init"]);
    std::fs::write(root.join("f.txt"), "after\n").unwrap();
    root
}

#[test]
fn git_status_runs_on_the_runtime() {
    use smelt_runtime_client::protocol::git::{GitRootParams, GitStatusCall};
    let root = git_repo_with_change("status");

    let status = in_process_runtime()
        .call::<GitStatusCall>(
            &GitRootParams {
                root: root.to_string_lossy().into_owned(),
            },
            DEFAULT_REQUEST_TIMEOUT,
        )
        .unwrap();

    assert!(status.ok);
    assert_eq!(status.branch, "main");
    assert_eq!(status.files, vec![(" M".to_string(), "f.txt".to_string())]);
    let _ = std::fs::remove_dir_all(root);
}

/// 外观补丁的形状不对，在碰库、找桌面之前就按输入错拒掉。测试进程不启用默认库、也没有
/// 桌面：报的是输入错，就说明顺序对。没有桌面时的错误码见 `control` 的单元测试。
#[test]
fn invalid_appearance_patch_is_rejected_before_store_and_desktop() {
    use smelt_core::appearance_settings::SettingsPatch;
    use smelt_core::control_api::SettingsUpdate;

    let error = in_process_runtime()
        .call::<SettingsUpdate>(
            &SettingsPatch {
                settings: std::collections::BTreeMap::from([(
                    "appearance.theme_mode".to_string(),
                    serde_json::json!("purple"),
                )]),
            },
            DEFAULT_REQUEST_TIMEOUT,
        )
        .unwrap_err();

    let ControlClientError::Protocol(error) = error else {
        panic!("expected a protocol error, got {error}");
    };
    assert_eq!(
        error.code,
        ControlErrorCode::InvalidParams,
        "{}",
        error.message
    );
}

#[test]
fn mixed_appearance_and_memory_patch_is_rejected_before_desktop_check() {
    use smelt_core::appearance_settings::SettingsPatch;
    use smelt_core::control_api::SettingsUpdate;

    let error = in_process_runtime()
        .call::<SettingsUpdate>(
            &SettingsPatch {
                settings: std::collections::BTreeMap::from([
                    (
                        "appearance.theme_mode".to_string(),
                        serde_json::json!("light"),
                    ),
                    (
                        "memory.embedding_model".to_string(),
                        serde_json::json!("bge-m3"),
                    ),
                ]),
            },
            DEFAULT_REQUEST_TIMEOUT,
        )
        .unwrap_err();

    let ControlClientError::Protocol(error) = error else {
        panic!("expected a protocol error, got {error}");
    };
    assert_eq!(error.code, ControlErrorCode::InvalidParams);
    assert!(error.message.contains("separately"), "{}", error.message);
}

#[test]
fn git_failure_reaches_the_client_as_an_operation_error() {
    use smelt_runtime_client::protocol::git::{GitBranchParams, GitCheckoutCall};
    let root = git_repo_with_change("checkout");

    let error = in_process_runtime()
        .call::<GitCheckoutCall>(
            &GitBranchParams {
                root: root.to_string_lossy().into_owned(),
                branch: "no-such-branch".to_string(),
            },
            DEFAULT_REQUEST_TIMEOUT,
        )
        .unwrap_err();

    let ControlClientError::Protocol(error) = error else {
        panic!("expected a protocol error, got {error}");
    };
    assert_eq!(error.code, ControlErrorCode::OperationFailed);
    assert!(!error.message.is_empty(), "git 的失败原因要带回客户端");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn file_save_with_a_stale_version_is_a_conflict() {
    use smelt_runtime_client::protocol::files::{
        FileContent, FileOpenCall, FilePathParams, FileSaveCall, FileSaveParams,
    };
    let dir = std::env::temp_dir().join(format!("smeltd-file-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("a.txt");
    std::fs::write(&file, "v1").unwrap();
    let path = file.to_string_lossy().into_owned();
    let runtime = in_process_runtime();

    let opened = runtime
        .call::<FileOpenCall>(&FilePathParams::new(path.clone()), DEFAULT_REQUEST_TIMEOUT)
        .unwrap();
    let FileContent::Text { text, version } = opened.content else {
        panic!("应作为文本打开");
    };
    assert_eq!(text, "v1");

    let not_modified = runtime
        .call::<FileOpenCall>(
            &FilePathParams {
                path: path.clone(),
                if_none_match: Some(version.clone()),
            },
            DEFAULT_REQUEST_TIMEOUT,
        )
        .unwrap();
    assert_eq!(
        not_modified.content,
        FileContent::NotModified {
            version: version.clone()
        }
    );

    std::fs::write(&file, "changed elsewhere").unwrap();
    let error = runtime
        .call::<FileSaveCall>(
            &FileSaveParams {
                path,
                text: "mine".to_string(),
                base_version: Some(version),
            },
            DEFAULT_REQUEST_TIMEOUT,
        )
        .unwrap_err();
    let ControlClientError::Protocol(error) = error else {
        panic!("expected a protocol error, got {error}");
    };
    assert_eq!(error.code, ControlErrorCode::Conflict);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "changed elsewhere");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn fs_read_dir_reports_a_missing_directory_instead_of_listing_it_empty() {
    use smelt_runtime_client::protocol::files::FilePathParams;
    use smelt_runtime_client::protocol::fs::FsReadDirCall;
    // 要绝对路径：Windows 上 `/no/such/dir` 不算绝对，先报 InvalidParams。
    let missing = std::env::temp_dir().join(format!("smeltd-missing-{}", uuid::Uuid::new_v4()));
    let error = in_process_runtime()
        .call::<FsReadDirCall>(
            &FilePathParams::new(missing.to_string_lossy()),
            DEFAULT_REQUEST_TIMEOUT,
        )
        .unwrap_err();

    let ControlClientError::Protocol(error) = error else {
        panic!("expected a protocol error, got {error}");
    };
    assert_eq!(error.code, ControlErrorCode::NotFound);
}

/// 写进去的能原样读回来；已存在时只新建的写法报 `conflict`。
#[test]
fn fs_write_then_read_round_trips_and_create_refuses_an_existing_file() {
    use smelt_runtime_client::protocol::fs::{
        FsEncoding, FsReadCall, FsReadParams, FsWriteCall, FsWriteMode, FsWriteParams,
    };
    let dir = std::env::temp_dir().join(format!("smeltd-fs-rw-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.txt").to_str().unwrap().to_string();
    let runtime = in_process_runtime();
    let write = |mode| {
        runtime.call::<FsWriteCall>(
            &FsWriteParams {
                path: path.clone(),
                content: "你好".into(),
                encoding: FsEncoding::Utf8,
                mode,
            },
            DEFAULT_REQUEST_TIMEOUT,
        )
    };
    write(FsWriteMode::Create).unwrap();
    let ControlClientError::Protocol(error) = write(FsWriteMode::Create).unwrap_err() else {
        panic!("expected a protocol error");
    };
    assert_eq!(error.code, ControlErrorCode::Conflict);

    let read = runtime
        .call::<FsReadCall>(
            &FsReadParams {
                path: path.clone(),
                encoding: FsEncoding::Utf8,
                ..Default::default()
            },
            DEFAULT_REQUEST_TIMEOUT,
        )
        .unwrap();
    assert_eq!(read.content, "你好");
    assert_eq!(read.size, 6);
    let _ = std::fs::remove_dir_all(dir);
}

/// `process.run` 跑完交回退出码和输出；程序不存在报 `not_found`。
#[cfg(unix)]
#[test]
fn process_run_returns_exit_code_and_output() {
    use smelt_runtime_client::protocol::process::{ProcessRunCall, ProcessRunParams};
    let runtime = in_process_runtime();
    let result = runtime
        .call::<ProcessRunCall>(
            &ProcessRunParams {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), "printf hi; printf no >&2; exit 4".into()],
                ..Default::default()
            },
            DEFAULT_REQUEST_TIMEOUT,
        )
        .unwrap();
    assert_eq!(result.code, Some(4));
    assert_eq!(result.stdout, "hi");
    assert_eq!(result.stderr, "no");

    let error = runtime
        .call::<ProcessRunCall>(
            &ProcessRunParams {
                program: "/no/such/smelt-program".into(),
                ..Default::default()
            },
            DEFAULT_REQUEST_TIMEOUT,
        )
        .unwrap_err();
    let ControlClientError::Protocol(error) = error else {
        panic!("expected a protocol error, got {error}");
    };
    assert_eq!(error.code, ControlErrorCode::NotFound);
}

#[test]
fn fs_usage_scan_rolls_up_sizes_and_is_released() {
    use smelt_runtime_client::protocol::control::EmptyParams;
    use smelt_runtime_client::protocol::files::FilePathParams;
    use smelt_runtime_client::protocol::fs::{
        FsUsageChildrenCall, FsUsageChildrenParams, FsUsageReleaseCall, FsUsageScanCall,
        FsUsageScanParams,
    };
    let dir = std::env::temp_dir().join(format!("smeltd-fs-usage-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("big")).unwrap();
    std::fs::write(dir.join("big/a.bin"), vec![1u8; 200 * 1024]).unwrap();
    std::fs::write(dir.join("small.txt"), "x").unwrap();
    let root = dir.to_str().unwrap().to_string();
    let runtime = in_process_runtime();

    let scan = runtime
        .call::<FsUsageScanCall>(&FilePathParams::new(root.clone()), DEFAULT_REQUEST_TIMEOUT)
        .unwrap()
        .scan;
    let children = |path: &str| {
        runtime.call::<FsUsageChildrenCall>(
            &FsUsageChildrenParams {
                scan: scan.clone(),
                path: path.to_string(),
            },
            DEFAULT_REQUEST_TIMEOUT,
        )
    };
    // 测试里没有事件订阅，扫完前隔一会儿再问；几个文件转眼就扫完。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let result = loop {
        let result = children(&root).unwrap();
        if result.done {
            break result;
        }
        assert!(std::time::Instant::now() < deadline, "扫描没结束");
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert_eq!(result.progress.files, 2);
    assert_eq!(result.entry.unwrap().files, 2);
    let names: Vec<_> = result.children.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["big", "small.txt"]);

    let _: EmptyParams = runtime
        .call::<FsUsageReleaseCall>(
            &FsUsageScanParams { scan: scan.clone() },
            DEFAULT_REQUEST_TIMEOUT,
        )
        .unwrap();
    let ControlClientError::Protocol(error) = children(&root).unwrap_err() else {
        panic!("expected a protocol error");
    };
    assert_eq!(error.code, ControlErrorCode::NotFound);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn history_list_rejects_an_unknown_source_and_lists_an_empty_project() {
    use smelt_runtime_client::protocol::history::{HistoryListCall, HistoryListParams};
    let runtime = in_process_runtime();

    let error = runtime
        .call::<HistoryListCall>(
            &HistoryListParams {
                agent: "no-such-agent".to_string(),
                profile_id: None,
                cwd: "/no/such/project".to_string(),
            },
            DEFAULT_REQUEST_TIMEOUT,
        )
        .unwrap_err();
    let ControlClientError::Protocol(error) = error else {
        panic!("expected a protocol error, got {error}");
    };
    assert_eq!(error.code, ControlErrorCode::InvalidParams);

    let listed = runtime
        .call::<HistoryListCall>(
            &HistoryListParams {
                agent: "antigravity".to_string(),
                profile_id: None,
                cwd: "/no/such/project".to_string(),
            },
            DEFAULT_REQUEST_TIMEOUT,
        )
        .unwrap();
    assert!(listed.sessions.is_empty());
}

/// 分段把文件拉进本机缓存：内容逐字节一致；断开后接着下；下载途中文件变了报错；
/// 下完的再开直接命中。
#[test]
fn file_fetch_pulls_a_file_in_chunks_resumes_and_detects_changes() {
    use smelt_runtime_client::file_fetch::{self, FIRST_CHUNK_BYTES, FetchCache, FetchError};
    let dir = std::env::temp_dir().join(format!("smeltd-fetch-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join("clip.mp4");
    let bytes: Vec<u8> = (0..(FIRST_CHUNK_BYTES * 3 + 123))
        .map(|i| (i * 31 % 251) as u8)
        .collect();
    std::fs::write(&source, &bytes).unwrap();
    let path = source.to_str().unwrap().to_string();
    let cache = FetchCache {
        root: dir.join("cache"),
        budget: u64::MAX,
    };
    let runtime = in_process_runtime();

    // 下一段就停，再开从断处接着。
    let first = file_fetch::begin(&runtime, &cache, "m", &path).unwrap();
    assert_eq!((first.fetched, first.size), (0, bytes.len() as u64));
    let after_one = file_fetch::step(&runtime, &cache, "m", first).unwrap();
    assert_eq!(after_one.fetched, FIRST_CHUNK_BYTES);
    assert!(after_one.chunk > 0, "next chunk follows the measured speed");
    let mut state = file_fetch::begin(&runtime, &cache, "m", &path).unwrap();
    assert_eq!(state.fetched, FIRST_CHUNK_BYTES);
    while !state.done() {
        state = file_fetch::step(&runtime, &cache, "m", state).unwrap();
    }
    let local = cache.local_path("m", &state);
    assert_eq!(local.file_name().unwrap(), "clip.mp4");
    assert_eq!(std::fs::read(&local).unwrap(), bytes);

    // 下完的再开直接是下完的。
    let again = file_fetch::begin(&runtime, &cache, "m", &path).unwrap();
    assert!(again.done());

    // 开始之后文件变长了：不拼前后不一的文件。
    let other = dir.join("log.txt");
    std::fs::write(&other, vec![b'a'; 10]).unwrap();
    let other_path = other.to_str().unwrap().to_string();
    let state = file_fetch::begin(&runtime, &cache, "m", &other_path).unwrap();
    std::fs::write(&other, vec![b'a'; 20]).unwrap();
    let error = file_fetch::step(&runtime, &cache, "m", state).unwrap_err();
    assert!(matches!(error, FetchError::Changed), "{error}");

    // 长度没变、内容改了（修改时间变了）也认得出。
    std::fs::write(&other, vec![b'b'; 20]).unwrap();
    let state = file_fetch::begin(&runtime, &cache, "m", &other_path).unwrap();
    std::fs::File::options()
        .append(true)
        .open(&other)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60))
        .unwrap();
    let error = file_fetch::step(&runtime, &cache, "m", state).unwrap_err();
    assert!(matches!(error, FetchError::Changed), "{error}");

    // 不存在的文件：运行时的原话。
    let error = file_fetch::begin(&runtime, &cache, "m", "/no/such/file").unwrap_err();
    assert!(matches!(error, FetchError::Refused(_)), "{error}");

    // 目录不是文件。
    let error = file_fetch::begin(&runtime, &cache, "m", dir.to_str().unwrap()).unwrap_err();
    assert!(matches!(error, FetchError::NotAFile), "{error}");
    let _ = std::fs::remove_dir_all(dir);
}
