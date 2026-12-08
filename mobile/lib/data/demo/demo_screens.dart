/// 演示模式的直达入口：`tool/demo_screenshots.sh` 把屏幕名写进 App 数据目录，
/// 启动后直接打开那一屏。模拟器没有点按命令，截图审查靠它走到每一屏。
///
/// 只在 `--dart-define=SMELT_DEMO=true` 时生效，生产构建走不到这里。
library;

import 'package:flutter/material.dart';

import '../../features/agents/agents_board.dart';
import '../../features/agents/automation_edit_page.dart';
import '../../features/conversation/conversation_logic.dart';
import '../../features/conversation/conversation_page.dart';
import '../../features/conversation/edit_diff.dart';
import 'demo_conversation.dart';
import '../../features/files/file_preview_page.dart';
import '../../features/files/project_files_page.dart';
import '../models.dart';
import '../stores.dart';
import '../../features/home_shell.dart';
import '../../features/launch/new_session_sheet.dart';
import '../../features/machines/machine_detail_page.dart';
import '../../features/pass/triage_page.dart';
import '../../features/terminal/terminal_page.dart';

abstract interface class DemoShell {
  BuildContext get context;
  BuildContext get innerContext;
  void selectTab(HomeTab tab);
  void openDetail(String key, WidgetBuilder builder);
}

void openDemoScreen(DemoShell shell, String screen) {
  final context = shell.context;
  switch (screen) {
    case 'sessions':
      shell.selectTab(HomeTab.sessions);
    case 'agents':
      shell.selectTab(HomeTab.agents);
    case 'settings':
      shell.selectTab(HomeTab.settings);
    case 'triage':
      Navigator.of(context).push(
        MaterialPageRoute<void>(
          fullscreenDialog: true,
          builder: (_) => TriagePage(initialIndex: 0, onOpenSession: (_, _) {}),
        ),
      );
    case 'conversation':
      shell.openDetail(
        'rt-mbp/s-fleet',
        (_) =>
            const ConversationPage(runtimeId: 'rt-mbp', sessionId: 's-fleet'),
      );
    case 'edit-diff':
      Navigator.of(context).push(
        MaterialPageRoute<void>(
          builder: (_) => EditDiffPage(
            files: editedFiles(demoEditCalls()),
            initial: 0,
            cwd: '/Users/demo/smelt',
          ),
        ),
      );
    case 'approval':
      shell.openDetail(
        'rt-mbp/s-md',
        (_) => const ConversationPage(runtimeId: 'rt-mbp', sessionId: 's-md'),
      );
    case 'stamped':
      // 在指挥台上批掉 tc-1，再打开那段对话：时间线里那条工具调用下面留着章。
      final model = AppScope.of(shell.innerContext);
      model.pass.decide('rt-mbp', 's-md', 'tc-1', StampKind.allowed);
      model.backend
          .respondApproval(
            'rt-mbp',
            's-md',
            toolCallId: 'tc-1',
            optionId: 'allow',
          )
          .then((_) {
            shell.openDetail(
              'rt-mbp/s-md',
              (_) => const ConversationPage(
                runtimeId: 'rt-mbp',
                sessionId: 's-md',
              ),
            );
          });
    case 'terminal':
      shell.openDetail(
        'rt-mbp/s-zsh',
        (_) => const TerminalPage(runtimeId: 'rt-mbp', sessionId: 's-zsh'),
      );
    case 'terminal-offline':
      // 机器在重连时打开它的终端：标题写机器的状态，不写「实时」。
      shell.openDetail(
        'rt-build/s-build',
        (_) => const TerminalPage(runtimeId: 'rt-build', sessionId: 's-build'),
      );
    case 'machine':
      shell.selectTab(HomeTab.settings);
      shell.openDetail(
        'machine/rt-mini',
        (_) => const MachineDetailPage(runtimeId: 'rt-mini'),
      );
    case 'launch':
      showNewSessionSheet(shell.innerContext);
    case 'automation-edit':
      final board = AgentsBoard(AppScope.of(context));
      shell.openDetail(
        'automation-edit/auto-standup',
        (_) => AutomationEditPage(
          board: board,
          runtimeId: 'rt-mbp',
          automationId: 'auto-standup',
        ),
      );
    case 'automation-schedule':
      shell.openDetail(
        'automation-schedule',
        (_) => const Scaffold(
          body: ScheduleSheet(
            initial: AutomationSchedule(
              kind: ScheduleKind.during,
              hour: 9,
              minute: 0,
              minutes: 30,
              hours: 0,
              days: 0x1f,
              endHour: 18,
              endMinute: 0,
            ),
          ),
        ),
      );
    case 'files':
      shell.openDetail(
        'files/smelt',
        (_) => const ProjectFilesPage(
          runtimeId: 'rt-mbp',
          root: '/Users/demo/code/smelt',
          title: 'smelt',
        ),
      );
    case 'file':
      shell.openDetail(
        'file/main.rs',
        (_) => const FilePreviewPage(
          runtimeId: 'rt-mbp',
          path: '/Users/demo/code/smelt/src/main.rs',
          line: 6,
        ),
      );
    case 'file-video':
      shell.openDetail(
        'file/demo.mp4',
        (_) => const FilePreviewPage(
          runtimeId: 'rt-mbp',
          path: '/Users/demo/code/smelt/media/demo.mp4',
        ),
      );
    case 'file-binary':
      shell.openDetail(
        'file/icon.bin',
        (_) => const FilePreviewPage(
          runtimeId: 'rt-mbp',
          path: '/Users/demo/code/smelt/assets/icon.bin',
        ),
      );
    case 'file-image':
      shell.openDetail(
        'file/logo.svg',
        (_) => const FilePreviewPage(
          runtimeId: 'rt-mbp',
          path: '/Users/demo/code/smelt/assets/logo.svg',
        ),
      );
    case 'file-log':
      shell.openDetail(
        'file/server.log',
        (_) => const FilePreviewPage(
          runtimeId: 'rt-mbp',
          path: '/Users/demo/code/smelt/logs/server.log',
        ),
      );
    case 'file-md':
      shell.openDetail(
        'file/README.md',
        (_) => const FilePreviewPage(
          runtimeId: 'rt-mbp',
          path: '/Users/demo/code/smelt/README.md',
        ),
      );
  }
}
