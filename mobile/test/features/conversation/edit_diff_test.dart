import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:smelt_mobile/data/demo_backend.dart';
import 'package:smelt_mobile/data/models.dart';
import 'package:smelt_mobile/data/preferences.dart';
import 'package:smelt_mobile/data/stores.dart';
import 'package:smelt_mobile/features/conversation/conversation_logic.dart';
import 'package:smelt_mobile/features/conversation/edit_diff.dart';
import 'package:smelt_mobile/features/files/file_links.dart';
import 'package:smelt_mobile/features/files/file_preview_page.dart';
import 'package:smelt_mobile/l10n/gen/l10n.dart';
import 'package:smelt_mobile/theme/theme.dart';

const _root = '/Users/demo/code/smelt';

Future<void> _pump(WidgetTester tester, Widget child) async {
  tester.view.physicalSize = const Size(800, 2400);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final model = AppModel(
    DemoBackend(now: DateTime(2025, 6, 1, 14)),
    PreferencesStore.memory(),
  )..start();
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

void main() {
  testWidgets('打开文件按钮不把真实路径里的 %XX 再解码一次', (tester) async {
    const path = '$_root/docs/a%20b.md';
    final file = EditedFile(path)
      ..diffs.add(const DiffView(path: path, newFile: false, lines: []));
    await _pump(
      tester,
      FileLinkScope(
        runtimeId: 'r1',
        cwd: _root,
        child: EditDiffPage(files: [file], initial: 0, cwd: _root),
      ),
    );

    await tester.tap(find.byIcon(LucideIcons.fileText));
    await tester.pumpAndSettle();

    expect(
      tester.widget<FilePreviewPage>(find.byType(FilePreviewPage)).path,
      path,
    );
  });

  testWidgets('打开文件按钮不把真实路径里的 # 当成片段', (tester) async {
    const path = '$_root/docs/a#b.md';
    final file = EditedFile(path)
      ..diffs.add(const DiffView(path: path, newFile: false, lines: []));
    await _pump(
      tester,
      FileLinkScope(
        runtimeId: 'r1',
        cwd: _root,
        child: EditDiffPage(files: [file], initial: 0, cwd: _root),
      ),
    );

    await tester.tap(find.byIcon(LucideIcons.fileText));
    await tester.pumpAndSettle();

    final preview = tester.widget<FilePreviewPage>(
      find.byType(FilePreviewPage),
    );
    expect(preview.path, path);
    expect(preview.line, isNull);
  });

  testWidgets('打开文件按钮不把真实路径里的冒号数字当成行号', (tester) async {
    const path = '$_root/docs/report:12.md';
    final file = EditedFile(path)
      ..diffs.add(const DiffView(path: path, newFile: false, lines: []));
    await _pump(
      tester,
      FileLinkScope(
        runtimeId: 'r1',
        cwd: _root,
        child: EditDiffPage(files: [file], initial: 0, cwd: _root),
      ),
    );

    await tester.tap(find.byIcon(LucideIcons.fileText));
    await tester.pumpAndSettle();

    final preview = tester.widget<FilePreviewPage>(
      find.byType(FilePreviewPage),
    );
    expect(preview.path, path);
    expect(preview.line, isNull);
  });

  testWidgets('打开文件按钮不把真实路径末尾的 :行号 当成行号', (tester) async {
    const path = '$_root/docs/report:12';
    final file = EditedFile(path)
      ..diffs.add(const DiffView(path: path, newFile: false, lines: []));
    await _pump(
      tester,
      FileLinkScope(
        runtimeId: 'r1',
        cwd: _root,
        child: EditDiffPage(files: [file], initial: 0, cwd: _root),
      ),
    );

    await tester.tap(find.byIcon(LucideIcons.fileText));
    await tester.pumpAndSettle();

    final preview = tester.widget<FilePreviewPage>(
      find.byType(FilePreviewPage),
    );
    expect(preview.path, path);
    expect(preview.line, isNull);
  });
}
