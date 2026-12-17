import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:smelt_mobile/ui/status.dart';
import 'package:image/image.dart' as img;
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:smelt_mobile/data/backend.dart';
import 'package:smelt_mobile/data/demo_backend.dart';
import 'package:smelt_mobile/data/models.dart';
import 'package:smelt_mobile/data/preferences.dart';
import 'package:smelt_mobile/data/stores.dart';
import 'package:smelt_mobile/features/conversation/conversation_images.dart';
import 'package:smelt_mobile/features/conversation/conversation_logic.dart';
import 'package:smelt_mobile/features/conversation/conversation_markdown.dart';
import 'package:smelt_mobile/features/conversation/entry_views.dart';
import 'package:smelt_mobile/features/conversation/tool_views.dart';
import 'package:smelt_mobile/l10n/gen/l10n.dart';
import 'package:smelt_mobile/theme/theme.dart';

import 'conversation_harness.dart' as h;

Widget _host(Widget child, {Backend? backend}) => AppScope(
  model: AppModel(backend ?? DemoBackend(), PreferencesStore.memory()),
  child: MaterialApp(
    theme: buildGalleyTheme(Brightness.dark),
    localizationsDelegates: L10n.localizationsDelegates,
    supportedLocales: L10n.supportedLocales,
    builder: (context, child) => MediaQuery(
      data: MediaQuery.of(context).copyWith(disableAnimations: true),
      child: child!,
    ),
    home: Scaffold(body: SingleChildScrollView(child: child)),
  ),
);

/// 高亮记下问了哪些文件，每行包上尖括号：看得出页面画的是内核给的片段。
class _HighlightBackend extends DemoBackend {
  final highlighted = <String>[];

  @override
  Future<List<List<TokenSpan>>> highlightDiff(
    String path,
    List<DiffLine> lines,
  ) async {
    highlighted.add(path);
    return [
      for (final line in lines)
        [TokenSpan(text: '<${line.text}>', kind: TokenKind.keyword)],
    ];
  }
}

/// 一段先删后加的 diff。
ToolOutput _diffPart(
  String path,
  List<String> before,
  List<String> after, {
  bool noNewline = false,
}) => ToolOutput(
  kind: ToolOutputKind.diff,
  text: '',
  diff: DiffView(
    path: path,
    newFile: before.isEmpty,
    lines: [
      for (final text in before)
        DiffLine(op: DiffOp.delete, text: text, noNewline: false),
      for (final (i, text) in after.indexed)
        DiffLine(
          op: DiffOp.insert,
          text: text,
          noNewline: noNewline && i == after.length - 1,
        ),
    ],
  ),
  truncated: false,
);

Uint8List _png(int width) => img.encodePng(img.Image(width: width, height: 1));

void main() {
  setUp(clearThumbnailCache);

  group('条目', () {
    testWidgets('完成信号画成完成说明，不画成工具卡', (tester) async {
      await tester.pumpWidget(
        _host(
          const CompletionMessage(
            summary: 'All done',
            status: ToolStatus.completed,
            isFinal: true,
          ),
        ),
      );
      expect(find.text('Completed'), findsOneWidget);
      expect(find.text('All done'), findsOneWidget);
      expect(find.text('Tool'), findsNothing);
      expect(find.byTooltip('Copy answer'), findsOneWidget);
    });

    testWidgets('空的完成总结也说清楚结束了', (tester) async {
      await tester.pumpWidget(
        _host(
          const CompletionMessage(summary: '  ', status: ToolStatus.failed),
        ),
      );
      expect(find.text('Completion failed'), findsOneWidget);
      expect(find.text('Task completed.'), findsOneWidget);
    });

    testWidgets('思考块收着，只露第一行，点开看全文', (tester) async {
      await tester.pumpWidget(
        _host(
          const ThoughtBlock(text: '\nFirst thought line\nHidden detail line'),
        ),
      );
      expect(find.text('Thought'), findsOneWidget);
      expect(find.text('First thought line'), findsOneWidget);
      expect(find.textContaining('Hidden detail line'), findsNothing);

      await tester.tap(find.text('Thought'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Hidden detail line'), findsOneWidget);
    });

    testWidgets('最终回答下面写用时', (tester) async {
      await tester.pumpWidget(
        _host(
          const AssistantMessage(
            text: 'Answer',
            isFinal: true,
            durationMs: 102000,
          ),
        ),
      );
      expect(find.text('Took 1:42'), findsOneWidget);
    });

    testWidgets('代码块带一键复制：显示语言、复制原样代码、不带尾换行并切到已复制态', (tester) async {
      String? copied;
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform,
        (call) async {
          if (call.method == 'Clipboard.setData') {
            copied = (call.arguments as Map)['text'] as String?;
          }
          return null;
        },
      );
      addTearDown(
        () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          SystemChannels.platform,
          null,
        ),
      );

      await tester.pumpWidget(
        _host(
          const ConversationMarkdown(
            data: '```bash\ngit pull && echo "<ok>"\n```',
          ),
        ),
      );

      expect(find.text('bash'), findsOneWidget);
      expect(find.byTooltip('Copy code'), findsOneWidget);
      expect(find.text('Copy'), findsOneWidget);

      await tester.tap(find.byTooltip('Copy code'));
      await tester.pump();

      expect(copied, 'git pull && echo "<ok>"');
      expect(find.byIcon(LucideIcons.check), findsOneWidget);
      expect(find.text('Copied'), findsAtLeastNWidgets(1));

      await tester.pump(const Duration(milliseconds: 1600));
      expect(find.byIcon(LucideIcons.copy), findsOneWidget);
      expect(find.text('Copy'), findsOneWidget);
    });

    testWidgets('不写语言的代码块也能一键复制，行内代码不出现复制按钮', (tester) async {
      String? copied;
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform,
        (call) async {
          if (call.method == 'Clipboard.setData') {
            copied = (call.arguments as Map)['text'] as String?;
          }
          return null;
        },
      );
      addTearDown(
        () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          SystemChannels.platform,
          null,
        ),
      );

      await tester.pumpWidget(
        _host(
          const ConversationMarkdown(
            data: 'Run `git status` first:\n\n```\nline 1\n\nline 2\n```',
          ),
        ),
      );

      expect(find.byTooltip('Copy code'), findsOneWidget);
      await tester.tap(find.byTooltip('Copy code'));
      await tester.pump();
      expect(copied, 'line 1\n\nline 2');

      await tester.pump(const Duration(milliseconds: 1600));

      await tester.pumpWidget(
        _host(const ConversationMarkdown(data: 'Only inline `code` here.')),
      );
      expect(find.byTooltip('Copy code'), findsNothing);
    });

    testWidgets('正文里的裸网址在句子接着写的地方结束', (tester) async {
      for (final (data, expected) in [
        ('已经发布到 https://a.dev。', ['https://a.dev']),
        (
          '请看 https://a.dev/x，然后（见 https://b.dev/y）。',
          ['https://a.dev/x', 'https://b.dev/y'],
        ),
        ('打开https://a.dev看看', ['https://a.dev']),
        ('（https://a.dev/x）', ['https://a.dev/x']),
        ('**来源：https://a.dev**。后面', ['https://a.dev']),
        ('https://a.dev/wiki/中文 x', ['https://a.dev/wiki/中文']),
        ('see https://a.dev/Foo_(bar).', ['https://a.dev/Foo_(bar)']),
        ('[看：https://a.dev](https://b.dev/z)', ['看：https://a.dev']),
        ('`https://a.dev。`', <String>[]),
      ]) {
        await tester.pumpWidget(_host(ConversationMarkdown(data: data)));
        expect(_linkTexts(tester), expected, reason: data);
      }
    });

    testWidgets('问答：答了是题面加答案，跳过和没答各一行', (tester) async {
      await tester.pumpWidget(
        _host(
          const Column(
            children: [
              AskRecordRow(
                ask: AskView(
                  outcome: AskOutcome.answered,
                  answers: [
                    AskAnswerView(
                      question: 'Ship which changes?',
                      answer: ['Focus fix', 'Plain text'],
                    ),
                  ],
                ),
              ),
              AskRecordRow(
                ask: AskView(
                  outcome: AskOutcome.skipped,
                  answers: [
                    AskAnswerView(question: 'Clear the cache?', answer: []),
                  ],
                ),
              ),
              AskRecordRow(
                ask: AskView(outcome: AskOutcome.unanswered, answers: []),
              ),
            ],
          ),
        ),
      );
      expect(find.text('Ship which changes?'), findsOneWidget);
      expect(find.text('Focus fix · Plain text'), findsOneWidget);
      expect(find.text('Skipped  Clear the cache?'), findsOneWidget);
      expect(find.text('Not answered'), findsOneWidget);
    });

    testWidgets('后台任务便签：一行说明，点开看输出的尾巴', (tester) async {
      await tester.pumpWidget(
        _host(
          const TaskNoteRow(
            entry: ConversationEntry(
              index: 4,
              kind: EntryKind.taskNote,
              text: 'cargo build finished with exit code 0',
              thought: false,
              images: [],
              taskNote: TaskNoteView(
                kind: TaskNoteKind.backgroundTask,
                id: 'bg',
                title: 'cargo build',
                status: 'completed',
                exitCode: 0,
                outputTail: 'Finished release',
              ),
            ),
          ),
        ),
      );
      expect(find.text('Background task'), findsOneWidget);
      expect(
        find.text('cargo build finished with exit code 0'),
        findsOneWidget,
      );
      expect(find.text('Finished release'), findsNothing);
      await tester.tap(find.text('Background task'));
      await tester.pumpAndSettle();
      expect(find.text('Finished release'), findsOneWidget);
    });

    testWidgets('别的 Pi 对话发来的消息：标「消息」、摘要是正文，不画任务状态', (tester) async {
      await tester.pumpWidget(
        _host(
          const TaskNoteRow(
            entry: ConversationEntry(
              index: 5,
              kind: EntryKind.taskNote,
              text: '',
              thought: false,
              images: [],
              taskNote: TaskNoteView(
                kind: TaskNoteKind.peerMessage,
                id: 'msg-1',
                title: '',
                status: '',
                outputTail: '接口改好了，你那边可以接着写测试。',
              ),
            ),
          ),
        ),
      );
      expect(find.text('Message'), findsOneWidget);
      expect(find.text('Background task'), findsNothing);
      expect(find.text('接口改好了，你那边可以接着写测试。'), findsOneWidget);
      expect(find.byType(StatusMark), findsNothing);

      // 展开后全文在下面，摘要让出来，同一段话只出现一次。
      await tester.tap(find.text('Message'));
      await tester.pumpAndSettle();
      expect(find.text('接口改好了，你那边可以接着写测试。'), findsOneWidget);
    });

    testWidgets('计划是勾选清单，读屏读出每步的状态', (tester) async {
      final semantics = tester.ensureSemantics();
      await tester.pumpWidget(
        _host(
          const PlanChecklist(
            plan: [
              PlanStep(content: 'Read', status: PlanStepStatus.completed),
              PlanStep(content: 'Write', status: PlanStepStatus.inProgress),
              PlanStep(content: 'Test', status: PlanStepStatus.pending),
            ],
          ),
        ),
      );
      expect(find.text('Plan · 1/3'), findsOneWidget);
      expect(find.bySemanticsLabel('Done: Read'), findsOneWidget);
      expect(find.bySemanticsLabel('In progress: Write'), findsOneWidget);
      expect(find.bySemanticsLabel('To do: Test'), findsOneWidget);
      semantics.dispose();
    });
  });

  group('工具调用', () {
    testWidgets('改了文件的工具行下面一排文件标签，diff 不在行里展开', (tester) async {
      await tester.pumpWidget(
        _host(
          ToolCallRow(
            call: h.tool(
              'e1',
              'Update config',
              kind: ToolKind.edit,
              output: [
                _diffPart('/p/lib/config.dart', ['before'], ['after']),
              ],
            ),
          ),
        ),
      );
      expect(find.text('config.dart'), findsOneWidget);
      expect(find.text('+1'), findsOneWidget);
      expect(find.text('-1'), findsOneWidget);
      expect(
        find.byIcon(LucideIcons.chevronRight),
        findsNothing,
        reason: '只有 diff 时没有别的可展开',
      );
      expect(find.textContaining('after', findRichText: true), findsNothing);
    });

    testWidgets('点文件标签整页看 diff：用内核给的高亮，标出末尾没有换行', (tester) async {
      final backend = _HighlightBackend();
      await tester.pumpWidget(
        _host(
          ToolCallRow(
            call: h.tool(
              'e1',
              'Update config',
              kind: ToolKind.edit,
              output: [
                _diffPart(
                  '/p/lib/config.dart',
                  ['before'],
                  ['after'],
                  noNewline: true,
                ),
              ],
            ),
          ),
          backend: backend,
        ),
      );
      await tester.tap(find.text('config.dart'));
      await tester.pumpAndSettle();
      expect(backend.highlighted, ['/p/lib/config.dart']);
      expect(find.text('/p/lib/config.dart'), findsOneWidget);
      expect(
        find.textContaining('<before>', findRichText: true),
        findsOneWidget,
      );
      expect(
        find.textContaining('<after>', findRichText: true),
        findsOneWidget,
      );
      expect(
        find.textContaining('No newline at end of file', findRichText: true),
        findsOneWidget,
      );
    });

    testWidgets('收着的工具组合起整组改过的文件；整页里点标签换文件', (tester) async {
      await tester.pumpWidget(
        _host(
          ToolGroup(
            calls: [
              h.tool(
                'e1',
                'Edit a',
                kind: ToolKind.edit,
                output: [
                  _diffPart('/p/a.dart', ['x'], ['y']),
                ],
              ),
              h.tool(
                'e2',
                'Edit b',
                kind: ToolKind.edit,
                output: [
                  _diffPart('/p/b.dart', [], ['n1', 'n2']),
                ],
              ),
              h.tool(
                'e3',
                'Edit a again',
                kind: ToolKind.edit,
                output: [
                  _diffPart('/p/a.dart', [], ['z']),
                ],
              ),
            ],
          ),
          backend: _HighlightBackend(),
        ),
      );
      expect(find.text('a.dart'), findsOneWidget, reason: '同一个文件合成一个标签');
      expect(find.text('+2'), findsNWidgets(2));

      await tester.tap(find.text('a.dart'));
      await tester.pumpAndSettle();
      expect(find.text('Edit 1 of 2'), findsOneWidget);
      expect(find.text('Edit 2 of 2'), findsOneWidget);
      expect(find.text('/p/a.dart'), findsOneWidget);

      await tester.tap(find.text('b.dart'));
      await tester.pumpAndSettle();
      expect(find.text('/p/b.dart · New file'), findsOneWidget);
      expect(find.textContaining('<n2>', findRichText: true), findsOneWidget);
    });

    testWidgets('终端输出写出退出码和截断', (tester) async {
      await tester.pumpWidget(
        _host(
          ToolCallRow(
            call: h.tool(
              'x1',
              'cargo test',
              kind: ToolKind.execute,
              status: ToolStatus.failed,
              output: const [
                ToolOutput(
                  kind: ToolOutputKind.terminal,
                  text: 'test failed',
                  exitCode: 101,
                  truncated: true,
                ),
              ],
            ),
          ),
        ),
      );
      await tester.tap(find.text('cargo test'));
      await tester.pumpAndSettle();
      expect(find.text('test failed'), findsOneWidget);
      expect(find.text('Exit code 101 · Output truncated'), findsOneWidget);
    });

    testWidgets('长输出先收起，点了显示全部', (tester) async {
      final text = List.generate(20, (i) => 'line $i').join('\n');
      await tester.pumpWidget(_host(FoldedText(text: text)));
      expect(find.textContaining('line 7'), findsOneWidget);
      expect(find.textContaining('line 12'), findsNothing);
      await tester.tap(find.text('Show all 20 lines'));
      await tester.pumpAndSettle();
      expect(find.textContaining('line 19'), findsOneWidget);
    });

    testWidgets('没有输出的工具调用不可展开', (tester) async {
      final semantics = tester.ensureSemantics();
      await tester.pumpWidget(_host(ToolCallRow(call: h.tool('r', 'a.txt'))));
      expect(find.byIcon(LucideIcons.chevronRight), findsNothing);
      semantics.dispose();
    });

    testWidgets('一组工具调用收着时写合起来的状态和最后一次', (tester) async {
      await tester.pumpWidget(
        _host(
          ToolGroup(
            calls: [
              h.tool('a', 'a.txt'),
              h.tool('b', 'b.txt', status: ToolStatus.failed),
              h.tool('c', 'c.txt', status: ToolStatus.inProgress),
            ],
          ),
        ),
      );
      expect(find.text('3 tool calls'), findsOneWidget);
      expect(find.text('1 failed'), findsOneWidget);
      expect(find.text('c.txt'), findsOneWidget);
      expect(find.text('a.txt'), findsNothing);
      await tester.tap(find.text('3 tool calls'));
      await tester.pumpAndSettle();
      expect(find.text('a.txt'), findsOneWidget);
    });
  });

  group('图片', () {
    testWidgets('快照换了新对象但内容没变，不换 provider（不然会闪）', (tester) async {
      final bytes = _png(1);
      await tester.pumpWidget(
        _host(
          ConversationThumbnail(
            image: ConversationImage(mime: 'image/png', bytes: bytes),
          ),
        ),
      );
      final first = tester.widget<Image>(find.byType(Image)).image;
      await tester.pumpWidget(
        _host(
          ConversationThumbnail(
            image: ConversationImage(
              mime: 'image/png',
              bytes: Uint8List.fromList(bytes),
            ),
          ),
        ),
      );
      final second = tester.widget<Image>(find.byType(Image)).image;
      expect(identical(first, second), isTrue);
    });

    testWidgets('只有引用的大图先取缩略图', (tester) async {
      final edges = <int?>[];
      await tester.pumpWidget(
        _host(
          ConversationThumbnail(
            image: const ConversationImage(
              mime: 'image/png',
              original: ImageRef(entry: 0, digest: 'thumb'),
            ),
            loadImage: (_, {maxEdge}) async {
              edges.add(maxEdge);
              return ImageData(mime: 'image/png', bytes: _png(3));
            },
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(edges, [thumbnailMaxEdge]);
      final shown = tester.widget<Image>(find.byType(Image)).image;
      expect((shown as MemoryImage).bytes, _png(3));
    });

    testWidgets('点开取原图，失败了可以重试', (tester) async {
      final requests = <int?>[];
      var fail = true;
      await tester.pumpWidget(
        _host(
          ConversationThumbnail(
            image: ConversationImage(
              mime: 'image/png',
              bytes: _png(1),
              original: const ImageRef(entry: 3, digest: 'retry'),
            ),
            loadImage: (_, {maxEdge}) async {
              requests.add(maxEdge);
              if (fail) {
                throw const SmeltError(
                  kind: SmeltErrorKind.offline,
                  message: 'offline',
                );
              }
              return ImageData(mime: 'image/png', bytes: _png(2));
            },
          ),
        ),
      );
      await tester.tap(find.byType(ConversationThumbnail));
      await tester.pumpAndSettle();
      expect(requests, [null], reason: '点开取的是原图');
      expect(find.textContaining('offline'), findsOneWidget);

      fail = false;
      await tester.tap(find.text('Retry'));
      await tester.pumpAndSettle();
      expect(requests, [null, null]);
      expect(find.textContaining('offline'), findsNothing);
      await tester.tap(find.byTooltip('Close image'));
      await tester.pumpAndSettle();
    });
  });

  group('纯计算', () {
    test('连续的工具调用收成一组，中间的空正文不拆组', () {
      final blocks = buildBlocks([
        h.entry(0, EntryKind.user, text: 'go'),
        h.entry(1, EntryKind.toolCall, tool: h.tool('a', 'a')),
        h.entry(2, EntryKind.assistant, text: '  '),
        h.entry(3, EntryKind.toolCall, tool: h.tool('b', 'b')),
        h.entry(4, EntryKind.assistant, text: 'done'),
        h.entry(5, EntryKind.toolCall, tool: h.tool('c', 'c')),
      ], finalAnswerIndex: 4);
      expect(blocks.map((b) => b.key), ['e0', 't1', 'e4', 't5']);
      expect((blocks[1] as ToolGroupBlock).calls.map((c) => c.id), ['a', 'b']);
      expect((blocks[2] as EntryBlock).isFinal, isTrue);
    });

    test('还在等答案的提问不占行，不拆组；答完是独立的一块', () {
      const answered = AskView(
        outcome: AskOutcome.answered,
        answers: [
          AskAnswerView(question: 'Which plan?', answer: ['Recommended']),
        ],
      );
      final blocks = buildBlocks([
        h.entry(0, EntryKind.toolCall, tool: h.tool('a', 'a')),
        h.entry(1, EntryKind.ask),
        h.entry(2, EntryKind.toolCall, tool: h.tool('b', 'b')),
        h.entry(3, EntryKind.ask, ask: answered),
        h.entry(4, EntryKind.toolCall, tool: h.tool('c', 'c')),
      ]);
      expect(blocks.map((b) => b.key), ['t0', 'e3', 't4']);
      expect((blocks[0] as ToolGroupBlock).calls.map((c) => c.id), ['a', 'b']);
    });

    test('视图只带变了的那段：截到 entriesFrom 接上，窗口起点变了就整个换', () {
      List<int> indexes(List<ConversationEntry> entries) => [
        for (final e in entries) e.index,
      ];
      var entries = mergeEntries(const [], null, h.view());
      expect(indexes(entries), [0, 1, 2]);

      entries = mergeEntries(
        entries,
        0,
        h.view(
          entries: [
            h.entry(2, EntryKind.assistant, text: 'longer'),
            h.entry(3, EntryKind.user, text: 'next'),
          ],
          entriesFrom: 2,
        ),
      );
      expect(indexes(entries), [0, 1, 2, 3]);
      expect(entries[2].text, 'longer');

      entries = mergeEntries(entries, 0, h.view(entries: [], entriesFrom: 4));
      expect(indexes(entries), [0, 1, 2, 3], reason: '只变了快照头，条目原样');

      entries = mergeEntries(
        entries,
        0,
        h.view(
          entries: [h.entry(9, EntryKind.user, text: 'other')],
          entriesOffset: 9,
          entriesFrom: 9,
        ),
      );
      expect(indexes(entries), [9], reason: '窗口起点变了，整个换成视图里的');
    });

    test('diff 数增删行', () {
      DiffLine line(DiffOp op) => DiffLine(op: op, text: '', noNewline: false);
      expect(
        diffTotals([
          line(DiffOp.equal),
          line(DiffOp.delete),
          line(DiffOp.insert),
          line(DiffOp.insert),
        ]),
        (2, 1),
      );
    });

    test('改过的文件按路径合并，按第一次出现排', () {
      ToolCallView edit(String id, String path, int added) => h.tool(
        id,
        id,
        output: [
          _diffPart(path, [], [for (var i = 0; i < added; i++) 'l$i']),
        ],
      );
      final files = editedFiles([
        edit('1', '/p/b.dart', 1),
        edit('2', '/p/a.dart', 2),
        edit('3', '/p/b.dart', 3),
      ]);
      expect([for (final f in files) f.name], ['b.dart', 'a.dart']);
      expect(files.first.added, 4);
      expect(files.first.diffs, hasLength(2));
    });

    test('长的未改动段收成一行', () {
      final lines = [
        for (var i = 0; i < 20; i++)
          if (i == 10) ...[
            DiffLine(op: DiffOp.delete, text: 'l10', noNewline: false),
            DiffLine(op: DiffOp.insert, text: 'L10', noNewline: false),
          ] else
            DiffLine(op: DiffOp.equal, text: 'l$i', noNewline: false),
      ];
      final folded = foldUnchanged(lines);
      expect(folded.first, isA<DiffSkipped>());
      expect((folded.first as DiffSkipped).count, 7);
      expect(folded.last, isA<DiffSkipped>());
      expect(folded.whereType<DiffShown>(), hasLength(8));
    });

    test('数字的说法', () {
      expect(compactCount(950), '950');
      expect(compactCount(84200), '84k');
      expect(compactCount(1240), '1.2k');
      expect(compactCount(1200000), '1.2M');
      expect(formatTurnDuration(8400), '8.4s');
      expect(formatTurnDuration(102000), '1:42');
      expect(formatTurnDuration(3800000), '1:03:20');
    });
  });
}

/// 正文里可点的文字，按出现顺序。
List<String> _linkTexts(WidgetTester tester) {
  final out = <String>[];
  for (final text in tester.widgetList<SelectableText>(
    find.byType(SelectableText),
  )) {
    text.textSpan?.visitChildren((span) {
      if (span is TextSpan && span.recognizer != null && span.text != null) {
        out.add(span.text!);
      }
      return true;
    });
  }
  return out;
}
