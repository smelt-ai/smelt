/// 内核的调用面：界面只认 [Backend]。
///
/// 生产实现 [FrbBackend] 一比一转给 flutter_rust_bridge 生成的函数；测试和截图审查用
/// `DemoBackend`（合成数据，不加载 Rust 动态库）。这一层不做任何业务判断——协议解析、
/// 跨机器汇总、分段排序都在 Rust 内核（`crates/smelt-mobile`）。
library;

import 'dart:async';
import 'dart:typed_data';

import 'package:open_filex/open_filex.dart';
import 'package:path_provider/path_provider.dart';

import '../src/rust/api/agents.dart' as agents;
import '../src/rust/api/automations.dart' as automations;
import '../src/rust/api/catalog.dart' as catalog;
import '../src/rust/api/conversation.dart' as conversation;
import '../src/rust/api/draft.dart' as draft;
import '../src/rust/api/files.dart' as files;
import '../src/rust/api/fleet.dart' as fleet;
import '../src/rust/api/identity.dart' as identity;
import '../src/rust/api/pass.dart' as pass;
import '../src/rust/api/push.dart' as push;
import '../src/rust/api/terminal.dart' as terminal;
import 'models.dart';

abstract interface class Backend {
  // 身份与配对 ---------------------------------------------------------------
  PairingTarget parsePairing(String uri);
  Future<RuntimeRecord> pair(String uri, String deviceName);

  // 机队 ---------------------------------------------------------------------
  Stream<FleetView> fleetEvents();
  Future<void> renameRuntime(String runtimeId, String name);
  Future<void> setRuntimeAccent(String runtimeId, int accent);
  Future<void> moveRuntime(String runtimeId, int toIndex);
  Future<void> forgetRuntime(String runtimeId);
  Future<void> reconnectRuntime(String runtimeId);
  Future<void> verifyConnections();

  /// 网络变了：让传输层重新找路径，并确认每台机器的链路。
  Future<void> networkChanged();

  /// 推送登记同步到每台机器；`null` 是关掉。见 `push.dart`。
  void setPushRegistration(PushRegistration? registration);

  // 指挥台投影 ---------------------------------------------------------------
  Stream<Pass> passEvents();

  // 会话目录 -----------------------------------------------------------------
  Stream<CatalogEvent> catalogEvents();
  void markRead(String runtimeId, String sessionId);
  Future<WorkspaceCatalog> workspaceCatalog(String runtimeId);
  Future<String> createSession(
    String runtimeId, {
    required String projectRoot,
    String? worksetId,
    String? agentOptionId,
    String? launchKey,
    String? resumeId,
    SessionKind? kind,
    String? requestId,
  });
  Future<void> deleteSession(String runtimeId, String sessionId);

  /// 逐级浏览这台机器上的目录；`path` 为空时由内核挑起点。
  Future<DirListing> browseDirs(String runtimeId, {String? path});

  /// 在这台机器上把一个目录打开为项目，返回进了目录之后的它。
  Future<WorkspaceProject> openProject(String runtimeId, String root);

  // 项目文件 -----------------------------------------------------------------
  /// 列项目里的一层：目录在前。`dir` 必须在 `root` 里面。
  Future<List<FileEntry>> listProjectDir(
    String runtimeId, {
    required String root,
    required String dir,
  });

  /// 按文件名和内容搜。
  Future<FileSearch> searchProject(
    String runtimeId, {
    required String root,
    required String query,
  });

  /// 打开一个文件预览。文本用完要 [TextSource.dispose]。
  Future<OpenedFile> openFile(String runtimeId, String path);

  /// 开始（或接着）把文件下到手机缓存，好交给系统打开。只问一下大小、对一下缓存，
  /// 下完的直接 `done`。
  Future<FileDownload> beginDownload(String runtimeId, String path);

  /// 再下一段（几 MB）。
  Future<FileDownload> continueDownload(
    String runtimeId,
    FileDownload download,
  );

  /// 把下到手机上的文件交给系统：iOS 是 Quick Look 预览，Android 是能打开它的应用。
  /// 没有能打开的返回 false。
  Future<bool> openDownloaded(String localPath);

  /// 对话里 Markdown 链接的目标是不是那台机器上的文件。同步、不走网络。
  FileLinkTarget? resolveFileLink(
    String runtimeId, {
    String? cwd,
    required String target,
  });

  /// [paths]（那台机器上的绝对路径）里哪些是文件。没问到（断线、超时）抛错。
  Future<List<String>> existingFiles(String runtimeId, List<String> paths);

  /// 对话里一段 diff 的语法高亮，和 `lines` 一一对应。按 `path` 认语言，不走网络。
  Future<List<List<TokenSpan>>> highlightDiff(
    String path,
    List<DiffLine> lines,
  );
  Future<AutomationCatalog> automationCatalog(String runtimeId);
  Future<AutomationCatalog> setAutomationEnabled(
    String runtimeId,
    String automationId,
    bool enabled,
  );
  Future<AutomationCatalog> runAutomationOnce(
    String runtimeId,
    String automationId,
  );

  /// 编辑器：要编辑的那条和这台机器上的智能体。[automationId] 为空是新建。
  Future<AutomationEditor> automationEditor(
    String runtimeId, {
    String? automationId,
  });

  /// 保存，返回保存后的目录。[automationId] 为空是新建。
  Future<AutomationCatalog> saveAutomation(
    String runtimeId, {
    String? automationId,
    required AutomationDraft draft,
  });

  /// 删除，连同运行记录。返回删除后的目录。
  Future<AutomationCatalog> deleteAutomation(
    String runtimeId,
    String automationId,
  );

  /// 一条自动化最近的运行，新的在前。
  Future<List<AutomationRunSummary>> automationRuns(
    String runtimeId,
    String automationId,
  );

  /// 一次运行的完整记录：指令、输出、对话。跑完以后会话就没有了，看这里。
  Future<AutomationRunDetail> automationRunDetail(
    String runtimeId,
    String runId,
  );
  Future<List<HistorySessionSummary>> listHistory(
    String runtimeId,
    String projectRoot,
    String agentOptionId,
  );
  Future<HistoryRenameResult> renameHistory(
    String runtimeId, {
    required String projectRoot,
    required String agentOptionId,
    required String resumeId,
    String? title,
  });

  // 智能体 -------------------------------------------------------------------
  /// 编辑页要的配置和可选项；`agentId` 为空是新建。
  Future<AgentEditor> agentEditor(String runtimeId, {String? agentId});

  /// 只取能力库里的模型、插件、MCP（把 id 显示成名字用）。
  Future<AgentChoices> agentChoices(String runtimeId);
  Future<AgentDefinitionSummary> createAgent(
    String runtimeId,
    AgentDraft draft,
  );

  /// 只把 [edited] 里和 [original] 不同的字段发给运行时。
  Future<AgentDefinitionSummary> updateAgent(
    String runtimeId,
    String agentId, {
    required AgentDraft original,
    required AgentDraft edited,
  });
  Future<void> deleteAgent(String runtimeId, String agentId);
  Future<AgentMemories> agentMemories(String runtimeId, String agentId);
  Future<AgentMemories> approveMemory(
    String runtimeId,
    String agentId,
    MemoryLayer layer,
    String fileName,
  );
  Future<AgentMemories> deleteMemory(
    String runtimeId,
    String agentId,
    MemoryLayer layer,
    String fileName,
  );

  // 对话 ---------------------------------------------------------------------
  /// 订阅一个会话。每次调用是一个独立的订阅者：同一会话可以同时有几个（新页先订、旧页
  /// 后退），取消流就退掉自己这一个，不影响别人。
  Stream<ConversationEvent> watchConversation(
    String runtimeId,
    String sessionId,
  );
  Future<bool> loadOlder(String runtimeId, String sessionId);
  String newRequestId();
  Future<void> sendMessage(
    String runtimeId,
    String sessionId, {
    required String requestId,
    required String text,
    required List<ImageInput> images,
  });
  Future<void> cancelTurn(String runtimeId, String sessionId);
  Future<void> setConfigOption(
    String runtimeId,
    String sessionId, {
    required String configId,
    required String valueId,
    bool? boolean,
  });
  Future<void> respondApproval(
    String runtimeId,
    String sessionId, {
    required String toolCallId,
    required String optionId,
  });
  Future<void> chooseElicitation(
    String runtimeId,
    String sessionId, {
    required int fieldIndex,
    required int optionIndex,
  });
  Future<void> updateElicitationText(
    String runtimeId,
    String sessionId, {
    required int fieldIndex,
    required String value,
  });
  Future<void> submitElicitation(
    String runtimeId,
    String sessionId,
    List<ElicitationTextInput> textValues,
  );
  Future<void> dismissElicitation(String runtimeId, String sessionId);
  Future<SessionSkills> listSkills(String runtimeId, String sessionId);
  Future<ImageData> loadImage(
    String runtimeId,
    String sessionId, {
    required int entry,
    required String digest,
    int? maxEdge,
  });

  // 终端 ---------------------------------------------------------------------
  Stream<TerminalEvent> terminalAttach(
    String runtimeId,
    String sessionId, {
    required TerminalGeometry geometry,
    int? maxScrollbackLines,
  });
  void terminalResize(
    String runtimeId,
    String sessionId,
    TerminalGeometry geometry,
  );
  void terminalInput(String runtimeId, String sessionId, String data);
  void terminalInputSegments(
    String runtimeId,
    String sessionId,
    List<String> segments,
  );
  Future<String> terminalStageImage(
    String runtimeId,
    String sessionId,
    ImageInput image,
  );
  void terminalDetach(String runtimeId, String sessionId);

  // 草稿 ---------------------------------------------------------------------
  Future<MessageDraft?> loadDraft(String runtimeId, String sessionId);
  Future<void> saveDraft(String runtimeId, String sessionId, MessageDraft d);
  Future<void> clearDraft(String runtimeId, String sessionId);

  /// 一次发送有了结论：草稿还属于这次发送（requestId 相同）才处理——成功删掉，失败清掉
  /// requestId 留着内容。发送途中用户又改了草稿就不动它，返回 false。
  Future<bool> resolveDraft(
    String runtimeId,
    String sessionId, {
    required String requestId,
    required bool succeeded,
  });
}

/// 系统给 App 的缓存目录：空间紧张时系统可以清掉，不进备份。
Future<String> _cacheDir() async =>
    _cacheDirPath ??= (await getApplicationCacheDirectory()).path;
String? _cacheDirPath;

class FrbBackend implements Backend {
  const FrbBackend();

  @override
  PairingTarget parsePairing(String uri) => identity.parsePairing(uri: uri);

  @override
  Future<RuntimeRecord> pair(String uri, String deviceName) =>
      identity.pair(uri: uri, deviceName: deviceName);

  @override
  Stream<FleetView> fleetEvents() => fleet.fleetEvents();

  @override
  Future<void> renameRuntime(String runtimeId, String name) =>
      fleet.renameRuntime(runtimeId: runtimeId, name: name);

  @override
  Future<void> setRuntimeAccent(String runtimeId, int accent) =>
      fleet.setRuntimeAccent(runtimeId: runtimeId, accent: accent);

  @override
  Future<void> moveRuntime(String runtimeId, int toIndex) =>
      fleet.moveRuntime(runtimeId: runtimeId, toIndex: toIndex);

  @override
  Future<void> forgetRuntime(String runtimeId) =>
      fleet.forgetRuntime(runtimeId: runtimeId);

  @override
  Future<void> reconnectRuntime(String runtimeId) =>
      fleet.reconnectRuntime(runtimeId: runtimeId);

  @override
  Future<void> verifyConnections() => fleet.verifyConnections();

  @override
  Future<void> networkChanged() => fleet.networkChanged();

  @override
  void setPushRegistration(PushRegistration? registration) =>
      push.setPushRegistration(registration: registration);

  @override
  Stream<Pass> passEvents() => pass.passEvents();

  @override
  Stream<CatalogEvent> catalogEvents() => catalog.catalogEvents();

  @override
  void markRead(String runtimeId, String sessionId) =>
      catalog.markRead(runtimeId: runtimeId, sessionId: sessionId);

  @override
  Future<WorkspaceCatalog> workspaceCatalog(String runtimeId) =>
      catalog.workspaceCatalog(runtimeId: runtimeId);

  @override
  Future<String> createSession(
    String runtimeId, {
    required String projectRoot,
    String? worksetId,
    String? agentOptionId,
    String? launchKey,
    String? resumeId,
    SessionKind? kind,
    String? requestId,
  }) => catalog.createSession(
    runtimeId: runtimeId,
    projectRoot: projectRoot,
    worksetId: worksetId,
    agentOptionId: agentOptionId,
    launchKey: launchKey,
    resumeId: resumeId,
    kind: kind,
    requestId: requestId,
  );

  @override
  Future<void> deleteSession(String runtimeId, String sessionId) =>
      catalog.deleteSession(runtimeId: runtimeId, sessionId: sessionId);

  @override
  Future<DirListing> browseDirs(String runtimeId, {String? path}) =>
      catalog.browseDirs(runtimeId: runtimeId, path: path);

  @override
  Future<WorkspaceProject> openProject(String runtimeId, String root) =>
      catalog.openProject(runtimeId: runtimeId, root: root);

  @override
  Future<List<FileEntry>> listProjectDir(
    String runtimeId, {
    required String root,
    required String dir,
  }) => files.listProjectDir(runtimeId: runtimeId, dir: dir);

  @override
  Future<FileSearch> searchProject(
    String runtimeId, {
    required String root,
    required String query,
  }) => files.searchProject(runtimeId: runtimeId, root: root, query: query);

  @override
  Future<OpenedFile> openFile(String runtimeId, String path) async =>
      openedFromPreview(await files.openFile(runtimeId: runtimeId, path: path));

  @override
  Future<FileDownload> beginDownload(String runtimeId, String path) async =>
      FileDownload.fromRust(
        await files.fetchFileBegin(
          runtimeId: runtimeId,
          path: path,
          cacheDir: await _cacheDir(),
        ),
      );

  @override
  Future<FileDownload> continueDownload(
    String runtimeId,
    FileDownload download,
  ) async => FileDownload.fromRust(
    await files.fetchFileStep(
      runtimeId: runtimeId,
      fetch: download.token! as files.FileFetch,
      cacheDir: await _cacheDir(),
    ),
  );

  @override
  Future<bool> openDownloaded(String localPath) async =>
      (await OpenFilex.open(localPath)).type == ResultType.done;

  @override
  FileLinkTarget? resolveFileLink(
    String runtimeId, {
    String? cwd,
    required String target,
  }) => files.resolveFileLink(runtimeId: runtimeId, cwd: cwd, target: target);

  @override
  Future<List<String>> existingFiles(String runtimeId, List<String> paths) =>
      files.existingFiles(runtimeId: runtimeId, paths: paths);

  @override
  Future<List<List<TokenSpan>>> highlightDiff(
    String path,
    List<DiffLine> lines,
  ) => files.highlightDiff(path: path, lines: lines);

  @override
  Future<AutomationCatalog> automationCatalog(String runtimeId) =>
      catalog.automationCatalog(runtimeId: runtimeId);

  @override
  Future<AutomationCatalog> setAutomationEnabled(
    String runtimeId,
    String automationId,
    bool enabled,
  ) => catalog.setAutomationEnabled(
    runtimeId: runtimeId,
    automationId: automationId,
    enabled: enabled,
  );

  @override
  Future<AutomationCatalog> runAutomationOnce(
    String runtimeId,
    String automationId,
  ) => catalog.runAutomationOnce(
    runtimeId: runtimeId,
    automationId: automationId,
  );

  @override
  Future<AutomationEditor> automationEditor(
    String runtimeId, {
    String? automationId,
  }) => automations.automationEditor(
    runtimeId: runtimeId,
    automationId: automationId,
  );

  @override
  Future<AutomationCatalog> saveAutomation(
    String runtimeId, {
    String? automationId,
    required AutomationDraft draft,
  }) => automations.saveAutomation(
    runtimeId: runtimeId,
    automationId: automationId,
    draft: draft,
  );

  @override
  Future<AutomationCatalog> deleteAutomation(
    String runtimeId,
    String automationId,
  ) => automations.deleteAutomation(
    runtimeId: runtimeId,
    automationId: automationId,
  );

  @override
  Future<List<AutomationRunSummary>> automationRuns(
    String runtimeId,
    String automationId,
  ) => automations.automationRuns(
    runtimeId: runtimeId,
    automationId: automationId,
  );

  @override
  Future<AutomationRunDetail> automationRunDetail(
    String runtimeId,
    String runId,
  ) => automations.automationRunDetail(runtimeId: runtimeId, runId: runId);

  @override
  Future<List<HistorySessionSummary>> listHistory(
    String runtimeId,
    String projectRoot,
    String agentOptionId,
  ) => catalog.listHistory(
    runtimeId: runtimeId,
    projectRoot: projectRoot,
    agentOptionId: agentOptionId,
  );

  @override
  Future<HistoryRenameResult> renameHistory(
    String runtimeId, {
    required String projectRoot,
    required String agentOptionId,
    required String resumeId,
    String? title,
  }) => catalog.renameHistory(
    runtimeId: runtimeId,
    projectRoot: projectRoot,
    agentOptionId: agentOptionId,
    resumeId: resumeId,
    title: title,
  );

  /// 订阅者编号，进程内不重复。
  static int _nextWatchId = 0;

  @override
  Future<AgentEditor> agentEditor(String runtimeId, {String? agentId}) =>
      agents.agentEditor(runtimeId: runtimeId, agentId: agentId);

  @override
  Future<AgentChoices> agentChoices(String runtimeId) =>
      agents.agentChoices(runtimeId: runtimeId);

  @override
  Future<AgentDefinitionSummary> createAgent(
    String runtimeId,
    AgentDraft draft,
  ) => agents.createAgent(runtimeId: runtimeId, draft: draft);

  @override
  Future<AgentDefinitionSummary> updateAgent(
    String runtimeId,
    String agentId, {
    required AgentDraft original,
    required AgentDraft edited,
  }) => agents.updateAgent(
    runtimeId: runtimeId,
    agentId: agentId,
    original: original,
    edited: edited,
  );

  @override
  Future<void> deleteAgent(String runtimeId, String agentId) =>
      agents.deleteAgent(runtimeId: runtimeId, agentId: agentId);

  @override
  Future<AgentMemories> agentMemories(String runtimeId, String agentId) =>
      agents.agentMemories(runtimeId: runtimeId, agentId: agentId);

  @override
  Future<AgentMemories> approveMemory(
    String runtimeId,
    String agentId,
    MemoryLayer layer,
    String fileName,
  ) => agents.approveMemory(
    runtimeId: runtimeId,
    agentId: agentId,
    layer: layer,
    fileName: fileName,
  );

  @override
  Future<AgentMemories> deleteMemory(
    String runtimeId,
    String agentId,
    MemoryLayer layer,
    String fileName,
  ) => agents.deleteMemory(
    runtimeId: runtimeId,
    agentId: agentId,
    layer: layer,
    fileName: fileName,
  );

  @override
  Stream<ConversationEvent> watchConversation(
    String runtimeId,
    String sessionId,
  ) async* {
    final watchId = _nextWatchId++;
    try {
      yield* conversation.watchConversation(
        runtimeId: runtimeId,
        sessionId: sessionId,
        watchId: watchId,
      );
    } finally {
      // 流被取消（或内核那头结束）：退掉自己这个订阅者。
      unawaited(
        conversation
            .unwatchConversation(
              runtimeId: runtimeId,
              sessionId: sessionId,
              watchId: watchId,
            )
            .catchError((Object _) {}),
      );
    }
  }

  @override
  Future<bool> loadOlder(String runtimeId, String sessionId) =>
      conversation.loadOlder(runtimeId: runtimeId, sessionId: sessionId);

  @override
  String newRequestId() => conversation.newRequestId();

  @override
  Future<void> sendMessage(
    String runtimeId,
    String sessionId, {
    required String requestId,
    required String text,
    required List<ImageInput> images,
  }) => conversation.sendMessage(
    runtimeId: runtimeId,
    sessionId: sessionId,
    requestId: requestId,
    text: text,
    images: images,
  );

  @override
  Future<void> cancelTurn(String runtimeId, String sessionId) =>
      conversation.cancelTurn(runtimeId: runtimeId, sessionId: sessionId);

  @override
  Future<void> setConfigOption(
    String runtimeId,
    String sessionId, {
    required String configId,
    required String valueId,
    bool? boolean,
  }) => conversation.setConfigOption(
    runtimeId: runtimeId,
    sessionId: sessionId,
    configId: configId,
    valueId: valueId,
    boolean: boolean,
  );

  @override
  Future<void> respondApproval(
    String runtimeId,
    String sessionId, {
    required String toolCallId,
    required String optionId,
  }) => conversation.respondApproval(
    runtimeId: runtimeId,
    sessionId: sessionId,
    toolCallId: toolCallId,
    optionId: optionId,
  );

  @override
  Future<void> chooseElicitation(
    String runtimeId,
    String sessionId, {
    required int fieldIndex,
    required int optionIndex,
  }) => conversation.chooseElicitation(
    runtimeId: runtimeId,
    sessionId: sessionId,
    fieldIndex: fieldIndex,
    optionIndex: optionIndex,
  );

  @override
  Future<void> updateElicitationText(
    String runtimeId,
    String sessionId, {
    required int fieldIndex,
    required String value,
  }) => conversation.updateElicitationText(
    runtimeId: runtimeId,
    sessionId: sessionId,
    fieldIndex: fieldIndex,
    value: value,
  );

  @override
  Future<void> submitElicitation(
    String runtimeId,
    String sessionId,
    List<ElicitationTextInput> textValues,
  ) => conversation.submitElicitation(
    runtimeId: runtimeId,
    sessionId: sessionId,
    textValues: textValues,
  );

  @override
  Future<void> dismissElicitation(String runtimeId, String sessionId) =>
      conversation.dismissElicitation(
        runtimeId: runtimeId,
        sessionId: sessionId,
      );

  @override
  Future<SessionSkills> listSkills(String runtimeId, String sessionId) =>
      conversation.listSkills(runtimeId: runtimeId, sessionId: sessionId);

  @override
  Future<ImageData> loadImage(
    String runtimeId,
    String sessionId, {
    required int entry,
    required String digest,
    int? maxEdge,
  }) => conversation.loadImage(
    runtimeId: runtimeId,
    sessionId: sessionId,
    entry: entry,
    digest: digest,
    maxEdge: maxEdge,
  );

  @override
  Stream<TerminalEvent> terminalAttach(
    String runtimeId,
    String sessionId, {
    required TerminalGeometry geometry,
    int? maxScrollbackLines,
  }) => terminal.terminalAttach(
    runtimeId: runtimeId,
    sessionId: sessionId,
    geometry: geometry,
    maxScrollbackLines: maxScrollbackLines,
  );

  @override
  void terminalResize(
    String runtimeId,
    String sessionId,
    TerminalGeometry geometry,
  ) => terminal.terminalResize(
    runtimeId: runtimeId,
    sessionId: sessionId,
    geometry: geometry,
  );

  @override
  void terminalInput(String runtimeId, String sessionId, String data) =>
      terminal.terminalInput(
        runtimeId: runtimeId,
        sessionId: sessionId,
        data: data,
      );

  @override
  void terminalInputSegments(
    String runtimeId,
    String sessionId,
    List<String> segments,
  ) => terminal.terminalInputSegments(
    runtimeId: runtimeId,
    sessionId: sessionId,
    segments: segments,
  );

  @override
  Future<String> terminalStageImage(
    String runtimeId,
    String sessionId,
    ImageInput image,
  ) => terminal.terminalStageImage(
    runtimeId: runtimeId,
    sessionId: sessionId,
    image: image,
  );

  @override
  void terminalDetach(String runtimeId, String sessionId) =>
      terminal.terminalDetach(runtimeId: runtimeId, sessionId: sessionId);

  @override
  Future<MessageDraft?> loadDraft(String runtimeId, String sessionId) =>
      draft.loadDraft(runtimeId: runtimeId, sessionId: sessionId);

  @override
  Future<void> saveDraft(String runtimeId, String sessionId, MessageDraft d) =>
      draft.saveDraft(runtimeId: runtimeId, sessionId: sessionId, draft: d);

  @override
  Future<void> clearDraft(String runtimeId, String sessionId) =>
      draft.clearDraft(runtimeId: runtimeId, sessionId: sessionId);

  @override
  Future<bool> resolveDraft(
    String runtimeId,
    String sessionId, {
    required String requestId,
    required bool succeeded,
  }) => draft.resolveDraft(
    runtimeId: runtimeId,
    sessionId: sessionId,
    requestId: requestId,
    succeeded: succeeded,
  );
}

/// 图片字节的别名，方便调用方不直接依赖 typed_data。
typedef Bytes = Uint8List;
