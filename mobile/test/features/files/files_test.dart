import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart' hide ConnectionState;
import 'package:flutter_markdown_plus/flutter_markdown_plus.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:smelt_mobile/data/demo_backend.dart';
import 'package:smelt_mobile/data/models.dart';
import 'package:smelt_mobile/data/preferences.dart';
import 'package:smelt_mobile/data/stores.dart';
import 'package:smelt_mobile/features/conversation/conversation_markdown.dart';
import 'package:smelt_mobile/features/files/file_links.dart';
import 'package:smelt_mobile/features/files/file_preview_page.dart';
import 'package:smelt_mobile/features/files/project_files_page.dart';
import 'package:smelt_mobile/l10n/gen/l10n.dart';
import 'package:smelt_mobile/theme/theme.dart';

const _root = '/Users/demo/code/smelt';

const _pngBase64 =
    'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==';

/// 演示后端，记下文件相关的调用；打开的文本记下是否被释放。
class FilesBackend extends DemoBackend {
  FilesBackend() : super(now: DateTime(2025, 6, 1, 14));

  final listed = <String>[];
  final searched = <String>[];
  final opened = <String>[];
  final texts = <_TrackedText>[];
  final systemOpened = <String>[];

  @override
  Future<bool> openDownloaded(String localPath) async {
    systemOpened.add(localPath);
    return true;
  }

  @override
  Future<List<FileEntry>> listProjectDir(
    String runtimeId, {
    required String root,
    required String dir,
  }) {
    listed.add(dir);
    return super.listProjectDir(runtimeId, root: root, dir: dir);
  }

  @override
  Future<FileSearch> searchProject(
    String runtimeId, {
    required String root,
    required String query,
  }) {
    searched.add(query);
    return super.searchProject(runtimeId, root: root, query: query);
  }

  @override
  Future<OpenedFile> openFile(String runtimeId, String path) async {
    opened.add(path);
    // 太大的文本：运行时给开头一段。
    if (path.endsWith('/huge.log')) {
      final head = _TrackedText(PlainTextSource('line 1\nline 2\n'));
      texts.add(head);
      return OpenedTooLarge(
        size: 120 * 1024 * 1024,
        limit: 8 * 1024 * 1024,
        head: head,
      );
    }
    final file = await super.openFile(runtimeId, path);
    if (file case OpenedText(:final text)) {
      final tracked = _TrackedText(text);
      texts.add(tracked);
      return OpenedText(tracked);
    }
    return file;
  }
}

/// 图片直接「下」成手机上的一个真文件；[missing] 里的路径取不到。
class _ImageBackend extends FilesBackend {
  _ImageBackend(this.local, {this.size = 68, this.missing = const {}});

  final String local;
  final int size;
  final Set<String> missing;
  final fetched = <String>[];
  final targets = <String>[];

  @override
  FileLinkTarget? resolveFileLink(
    String runtimeId, {
    String? cwd,
    required String target,
  }) {
    targets.add(target);
    // 演示替身不认 `file://`，这里照内核 `parse_file_uri` 的 Windows 规则还原成路径：
    // `file:///E:/...` 是本地盘符（少一条斜杠的写法解析前已补成三条），带主机的
    // `file://x/...` 是网络共享。盘符和相对路径走 demoResolveFileLink。
    if (target.startsWith('file:')) {
      final drive = RegExp(
        r'^file:///?([A-Za-z]):[/\\](.*)$',
      ).firstMatch(target);
      if (drive != null) {
        return FileLinkTarget(
          path:
              '${drive[1]!.toLowerCase()}:\\${drive[2]!.replaceAll('/', r'\')}',
        );
      }
      final share = RegExp(r'^file://([^/]+)/(.+)$').firstMatch(target);
      if (share != null) {
        return FileLinkTarget(
          path: '\\\\${share[1]!}\\${share[2]!.replaceAll('/', r'\')}',
        );
      }
      return null;
    }
    return super.resolveFileLink(runtimeId, cwd: cwd, target: target);
  }

  @override
  Future<FileDownload> beginDownload(String runtimeId, String path) async {
    fetched.add(path);
    if (missing.contains(path)) throw Exception('no such file');
    return FileDownload(
      path: path,
      size: size,
      fetched: 0,
      done: false,
      localPath: local,
    );
  }

  @override
  Future<FileDownload> continueDownload(
    String runtimeId,
    FileDownload download,
  ) async => FileDownload(
    path: download.path,
    size: size,
    fetched: size,
    done: true,
    localPath: local,
  );
}

Widget _message(String data) => Scaffold(
  body: FileLinkScope(
    runtimeId: 'r1',
    cwd: _root,
    child: SingleChildScrollView(child: ConversationMarkdown(data: data)),
  ),
);

class _TrackedText implements TextSource {
  _TrackedText(this._inner);
  final TextSource _inner;
  bool disposed = false;

  @override
  int get lineCount => _inner.lineCount;
  @override
  int get maxLineChars => _inner.maxLineChars;
  @override
  String? get language => _inner.language;
  @override
  bool get highlighted => _inner.highlighted;
  @override
  Future<List<HighlightedLine>> lines(int start, int end) =>
      _inner.lines(start, end);
  @override
  Future<String> fullText() => _inner.fullText();
  @override
  void dispose() => disposed = true;
}

Future<void> _pump(
  WidgetTester tester,
  FilesBackend backend,
  Widget child,
) async {
  tester.view.physicalSize = const Size(800, 2400);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final model = AppModel(backend, PreferencesStore.memory())..start();
  await tester.pumpWidget(
    AppScope(
      model: model,
      child: MaterialApp(
        locale: const Locale('en'),
        theme: buildGalleyTheme(Brightness.light),
        localizationsDelegates: L10n.localizationsDelegates,
        supportedLocales: L10n.supportedLocales,
        home: child,
      ),
    ),
  );
  await tester.pumpAndSettle();
  addTearDown(model.dispose);
}

/// 可选中的 Markdown 里链接点不到字上，直接走它的点击回调（就是界面点链接时调的那个）。
void _tapLink(WidgetTester tester, String href) {
  final body = tester.widget<MarkdownBody>(find.byType(MarkdownBody));
  body.onTapLink!(href, href, '');
}

/// 对话页的替身：一个按钮进文件浏览。
class _Host extends StatelessWidget {
  const _Host();

  @override
  Widget build(BuildContext context) => Scaffold(
    body: Center(
      child: TextButton(
        onPressed: () => openProjectFiles(
          context,
          runtimeId: 'r1',
          root: _root,
          title: 'smelt',
        ),
        child: const Text('host'),
      ),
    ),
  );
}

Future<void> _enterFiles(WidgetTester tester, FilesBackend backend) async {
  await _pump(tester, backend, const _Host());
  await tester.tap(find.text('host'));
  await tester.pumpAndSettle();
}

/// 演示后端一段一段地假装下载（每段有延时），推着时间走到下完。
Future<void> _pumpDownload(WidgetTester tester) async {
  for (var i = 0; i < 20; i++) {
    await tester.pump(const Duration(milliseconds: 150));
  }
  await tester.pumpAndSettle();
}

void main() {
  testWidgets('每层目录一页：返回（含右滑）退回上一层', (tester) async {
    final backend = FilesBackend();
    await _enterFiles(tester, backend);
    expect(find.text('smelt'), findsOneWidget);
    // 根目录不放「关闭」，返回键就是离开。
    expect(find.byTooltip('Close'), findsNothing);
    // 目录在前。
    expect(
      tester.getTopLeft(find.text('src')).dy,
      lessThan(tester.getTopLeft(find.text('README.md')).dy),
    );

    await tester.tap(find.text('src'));
    await tester.pumpAndSettle();
    expect(backend.listed, [_root, '$_root/src']);
    expect(find.text('main.rs'), findsOneWidget);

    // iOS 从屏幕左缘右滑退回上一层。
    await tester.dragFrom(const Offset(4, 600), const Offset(600, 0));
    await tester.pumpAndSettle();
    expect(find.text('README.md'), findsOneWidget);
    expect(find.byType(ProjectFilesPage), findsOneWidget);

    // 返回键同样只退一层；在根目录再退就离开文件浏览。
    await tester.tap(find.text('src'));
    await tester.pumpAndSettle();
    await tester.pageBack();
    await tester.pumpAndSettle();
    expect(find.byType(ProjectFilesPage), findsOneWidget);
    await tester.pageBack();
    await tester.pumpAndSettle();
    expect(find.text('host'), findsOneWidget);
  }, variant: TargetPlatformVariant.only(TargetPlatform.iOS));

  testWidgets('深层目录和预览里「关闭」一次退出整个文件浏览', (tester) async {
    final backend = FilesBackend();
    await _enterFiles(tester, backend);
    await tester.tap(find.text('src'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('main.rs'));
    await tester.pumpAndSettle();
    expect(find.byType(FilePreviewPage), findsOneWidget);

    await tester.tap(find.byTooltip('Close'));
    await tester.pumpAndSettle();
    expect(find.byType(ProjectFilesPage), findsNothing);
    expect(find.byType(FilePreviewPage), findsNothing);
    expect(find.text('host'), findsOneWidget);
  });

  testWidgets('搜索：停手后才发请求，点内容命中带行号打开', (tester) async {
    final backend = FilesBackend();
    await _pump(
      tester,
      backend,
      const ProjectFilesPage(runtimeId: 'r1', root: _root, title: 'smelt'),
    );
    await tester.enterText(find.byType(TextField), 'prin');
    await tester.pump(const Duration(milliseconds: 100));
    await tester.enterText(find.byType(TextField), 'println');
    await tester.pump(const Duration(milliseconds: 400));
    await tester.pumpAndSettle();
    expect(backend.searched, ['println']);

    await tester.tap(find.textContaining('Line 7'));
    await tester.pumpAndSettle();
    expect(backend.opened, ['$_root/src/main.rs']);
    final preview = tester.widget<FilePreviewPage>(
      find.byType(FilePreviewPage),
    );
    expect(preview.line, 7);
    expect(find.text('main.rs'), findsOneWidget);
  });

  testWidgets('文本预览带行号；离开时释放内核里的正文', (tester) async {
    final backend = FilesBackend();
    await _pump(
      tester,
      backend,
      const ProjectFilesPage(runtimeId: 'r1', root: _root, title: 'smelt'),
    );
    await tester.tap(find.text('Cargo.toml'));
    await tester.pumpAndSettle();
    expect(find.text('[package]', findRichText: true), findsOneWidget);
    expect(find.text('4 lines'), findsOneWidget);

    await tester.pageBack();
    await tester.pumpAndSettle();
    expect(backend.texts.single.disposed, isTrue);
  });

  testWidgets('Markdown 默认渲染，能切到源码；里面的相对链接按文件所在目录打开', (tester) async {
    final backend = FilesBackend();
    await _pump(
      tester,
      backend,
      const FilePreviewPage(runtimeId: 'r1', path: '$_root/README.md'),
    );
    expect(find.byType(ConversationMarkdown), findsOneWidget);

    await tester.tap(find.byTooltip('Show source'));
    await tester.pumpAndSettle();
    expect(find.byType(ConversationMarkdown), findsNothing);
    expect(find.text('# Demo project', findRichText: true), findsOneWidget);

    await tester.tap(find.byTooltip('Show preview'));
    await tester.pumpAndSettle();
    _tapLink(tester, 'docs/guide.md');
    await tester.pumpAndSettle();
    expect(backend.opened.last, '$_root/docs/guide.md');
  });

  testWidgets('二进制只给说明', (tester) async {
    await _pump(
      tester,
      FilesBackend(),
      const FilePreviewPage(runtimeId: 'r1', path: '$_root/assets/icon.bin'),
    );
    expect(find.text('Not a text file'), findsOneWidget);
  });

  testWidgets('过大的文件说明大小和上限', (tester) async {
    final backend = FilesBackend();
    await _pump(
      tester,
      backend,
      const FilePreviewPage(runtimeId: 'r1', path: '$_root/logs/build.log'),
    );
    expect(find.text('Too large to preview'), findsOneWidget);
    expect(find.textContaining('12.0 MB'), findsOneWidget);
  });

  testWidgets('视频不读内容，下载到手机后交给系统打开，可以取消', (tester) async {
    final backend = FilesBackend();
    await _pump(
      tester,
      backend,
      const FilePreviewPage(runtimeId: 'r1', path: '$_root/media/demo.mp4'),
    );
    expect(backend.opened, isEmpty, reason: '视频不走应用内预览');
    expect(find.text('Opens in the system viewer'), findsOneWidget);

    // 下到一半取消：不交给系统，按钮回来。
    await tester.tap(find.text('Download and open · 48.0 MB'));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 130));
    expect(find.textContaining('Downloading'), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(backend.systemOpened, isEmpty);
    expect(find.textContaining('Download and open'), findsOneWidget);

    // 下完交给系统。
    await tester.tap(find.textContaining('Download and open'));
    await _pumpDownload(tester);
    expect(backend.systemOpened, ['$_root/media/demo.mp4']);
  });

  testWidgets('太大的文本看开头，也能整个下载后交给系统；离开时释放开头', (tester) async {
    final backend = FilesBackend();
    await _pump(
      tester,
      backend,
      const FilePreviewPage(runtimeId: 'r1', path: '$_root/logs/huge.log'),
    );
    expect(
      find.text('Showing only the beginning of this 120.0 MB file'),
      findsOneWidget,
    );
    expect(find.textContaining('line 2'), findsOneWidget);
    await tester.tap(find.textContaining('Download and open'));
    await _pumpDownload(tester);
    expect(backend.systemOpened, ['$_root/logs/huge.log']);

    await tester.pumpWidget(const SizedBox());
    expect(backend.texts.single.disposed, isTrue);
  });

  testWidgets('App 里看得了的图片也能从顶栏交给系统，点了直接下载，打开后收起面板', (tester) async {
    final backend = FilesBackend();
    await _pump(
      tester,
      backend,
      const FilePreviewPage(runtimeId: 'r1', path: '$_root/assets/logo.svg'),
    );
    await tester.tap(find.byTooltip('Open in another app'));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 130));
    expect(find.textContaining('Downloading'), findsOneWidget);
    await _pumpDownload(tester);
    expect(backend.systemOpened, ['$_root/assets/logo.svg']);
    expect(find.textContaining('Downloading'), findsNothing);
    expect(find.byType(BottomSheet), findsNothing);
  });

  testWidgets('看不了的说明在正文正中', (tester) async {
    final backend = FilesBackend();
    await _pump(
      tester,
      backend,
      const FilePreviewPage(runtimeId: 'r1', path: '$_root/media/demo.mp4'),
    );
    final page = tester.getRect(find.byType(Scaffold).first);
    final title = tester.getCenter(find.text('Opens in the system viewer'));
    expect(title.dx, moreOrLessEquals(page.center.dx, epsilon: 1));
    expect(title.dy, greaterThan(page.top + page.height * 0.3));
  });

  testWidgets('过大的文件也能下载后交给系统', (tester) async {
    final backend = FilesBackend();
    await _pump(
      tester,
      backend,
      const FilePreviewPage(runtimeId: 'r1', path: '$_root/logs/build.log'),
    );
    await tester.tap(find.textContaining('Download and open'));
    await _pumpDownload(tester);
    expect(backend.systemOpened, ['$_root/logs/build.log']);
  });

  testWidgets('对话里的文件链接带行号在 App 里预览', (tester) async {
    final backend = FilesBackend();
    await _pump(
      tester,
      backend,
      const Scaffold(
        body: FileLinkScope(
          runtimeId: 'r1',
          cwd: _root,
          child: ConversationMarkdown(
            data: 'See [main](src/main.rs:5) and [site](https://example.com).',
          ),
        ),
      ),
    );
    _tapLink(tester, 'src/main.rs:5');
    await tester.pumpAndSettle();
    expect(backend.opened, ['$_root/src/main.rs']);
    expect(
      tester.widget<FilePreviewPage>(find.byType(FilePreviewPage)).line,
      5,
    );
  });

  testWidgets('链接目标里的 %23、%3A 是文件名的一部分，#L12 才是行号', (tester) async {
    final backend = FilesBackend();
    await _pump(
      tester,
      backend,
      _message('[x](a%23b.md#L12) [y](a%3A5) [z](src/main.rs#L12)'),
    );
    // href 是 markdown 解析器实际给出的形式：`%23`、`%3A` 原样保留，中文、空格、反斜杠
    // 写成 `%XX`。
    _tapLink(tester, 'a%23b.md#L12');
    await tester.pumpAndSettle();
    var preview = tester.widget<FilePreviewPage>(find.byType(FilePreviewPage));
    expect(preview.path, '$_root/a#b.md');
    expect(preview.line, 12);
    await tester.pageBack();
    await tester.pumpAndSettle();

    _tapLink(tester, 'a%3A5');
    await tester.pumpAndSettle();
    preview = tester.widget<FilePreviewPage>(find.byType(FilePreviewPage));
    expect(preview.path, '$_root/a:5');
    expect(preview.line, isNull);
    await tester.pageBack();
    await tester.pumpAndSettle();

    _tapLink(tester, 'src/main.rs#L12');
    await tester.pumpAndSettle();
    preview = tester.widget<FilePreviewPage>(find.byType(FilePreviewPage));
    expect(preview.path, '$_root/src/main.rs');
    expect(preview.line, 12);
  });

  group('对话里的图片', () {
    late Directory dir;
    late String png;
    setUp(() {
      dir = Directory.systemTemp.createTempSync('smelt-image');
      png = '${dir.path}/a.png';
      File(png).writeAsBytesSync(base64Decode(_pngBase64));
    });
    tearDown(() => dir.deleteSync(recursive: true));

    testWidgets('从那台机器取来直接显示，点了进预览', (tester) async {
      final backend = _ImageBackend(png);
      await _pump(
        tester,
        backend,
        _message(
          '**① 桥头**\n\n![桥头](E:\\荣国府\\v29.png)\n\n'
          '![溪上](<E:/my art/v28.png>)',
        ),
      );
      expect(backend.fetched, [r'e:\荣国府\v29.png', 'e:/my art/v28.png']);
      expect(find.byType(Image), findsNWidgets(2));
      // 读文件和解码是真的异步，要让出真实时间才画得出来。
      await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 200)),
      );
      await tester.pumpAndSettle();
      final drawn = tester.widgetList<RawImage>(find.byType(RawImage));
      expect(drawn.every((raw) => raw.image != null), isTrue);

      await tester.tap(find.byType(Image).first);
      await tester.pumpAndSettle();
      expect(
        tester.widget<FilePreviewPage>(find.byType(FilePreviewPage)).path,
        r'e:\荣国府\v29.png',
      );
    });

    testWidgets('图片目标里的 %23 是文件名的一部分', (tester) async {
      final backend = _ImageBackend(png);
      await _pump(tester, backend, _message('![x](a%23b.png)'));
      expect(backend.fetched, ['$_root/a#b.png']);
    });

    testWidgets('同一张图出现两次只取一次', (tester) async {
      final backend = _ImageBackend(png);
      await _pump(
        tester,
        backend,
        _message('![a](/x/a.png)\n\n![b](/x/a.png)'),
      );
      expect(backend.fetched, ['/x/a.png']);
      expect(find.byType(Image), findsNWidgets(2));
    });

    testWidgets('缺斜杠的 file:// 盘符补成三斜杠，单字符主机照旧是共享主机', (tester) async {
      final backend = _ImageBackend(png);
      await _pump(
        tester,
        backend,
        _message(
          '![drive](file://E:/art/a.png)\n\n![share](file://x/share/a.png)',
        ),
      );
      expect(backend.targets, ['file:///E:/art/a.png', 'file://x/share/a.png']);
      // 缺斜杠的盘符照旧自动下载；单字符共享主机那张不去取，只留下名字。
      expect(backend.fetched, [r'e:\art\a.png']);
      expect(find.text('share'), findsOneWidget);
      expect(find.byType(Image), findsOneWidget);
    });

    testWidgets('嵌在链接里的图片点了还是打开链接', (tester) async {
      final backend = _ImageBackend(png);
      await _pump(
        tester,
        backend,
        _message('[![pic](data:image/png;base64,$_pngBase64)](README.md)'),
      );
      await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 300)),
      );
      await tester.pumpAndSettle();
      expect(find.byType(Image), findsOneWidget);
      await tester.tap(find.byType(Image), warnIfMissed: false);
      await tester.pumpAndSettle();
      expect(
        tester.widget<FilePreviewPage>(find.byType(FilePreviewPage)).path,
        '$_root/README.md',
      );
    });

    testWidgets('显示不了的图片，留下的名字还原成看的样子', (tester) async {
      final backend = _ImageBackend(png);
      await _pump(tester, backend, _message('![](~/截图.png)'));
      expect(find.text('截图.png'), findsOneWidget);
    });

    testWidgets('取不到的留下名字，仍能点开', (tester) async {
      final backend = _ImageBackend(png, missing: {'/x/gone.png'});
      await _pump(tester, backend, _message('![桥头看花](/x/gone.png)'));
      expect(find.byType(Image), findsNothing);
      await tester.tap(find.text('桥头看花'));
      await tester.pumpAndSettle();
      expect(find.byType(FilePreviewPage), findsOneWidget);
    });

    testWidgets('太大的不自动下完，网络共享上的连问都不问', (tester) async {
      final backend = _ImageBackend(png, size: 200 * 1024 * 1024);
      await _pump(
        tester,
        backend,
        _message('![](/x/huge.png)\n\n![share](//host/s/a.png)'),
      );
      expect(backend.fetched, ['/x/huge.png']);
      expect(find.byType(Image), findsNothing);
      expect(find.text('huge.png'), findsOneWidget);
      expect(find.text('share'), findsOneWidget);
    });
  });

  testWidgets('链接里的中文、空格和反斜杠还原后再解析', (tester) async {
    final backend = FilesBackend();
    await _pump(tester, backend, _message(r'[图](<E:\荣国府\my 图.png>)'));
    // markdown 解析器给出的 href：中文、空格、反斜杠写成 `%XX`。
    _tapLink(tester, 'E:%5C%E8%8D%A3%E5%9B%BD%E5%BA%9C%5Cmy%20%E5%9B%BE.png');
    await tester.pumpAndSettle();
    expect(
      tester.widget<FilePreviewPage>(find.byType(FilePreviewPage)).path,
      r'E:\荣国府\my 图.png',
    );
  });

  test('文件大小给人看的写法', () {
    expect(formatBytes(512), '512 B');
    expect(formatBytes(12 * 1024 * 1024), '12.0 MB');
  });
}
