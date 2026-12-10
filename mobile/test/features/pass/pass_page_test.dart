import 'package:flutter/material.dart';
import 'package:flutter_slidable/flutter_slidable.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:smelt_mobile/data/demo_backend.dart';
import 'package:smelt_mobile/data/preferences.dart';
import 'package:smelt_mobile/data/stores.dart';
import 'package:smelt_mobile/features/pass/pass_page.dart';
import 'package:smelt_mobile/l10n/gen/l10n.dart';
import 'package:smelt_mobile/theme/theme.dart';
import 'package:smelt_mobile/ui/adaptive.dart';

import '../sessions/harness.dart' show TestBackend, settle;

Future<AppModel> _pump(WidgetTester tester, {DemoBackend? backend}) async {
  final model = AppModel(backend ?? DemoBackend(), PreferencesStore.memory())
    ..start();
  addTearDown(model.dispose);
  tester.view.physicalSize = const Size(1170, 2532);
  tester.view.devicePixelRatio = 3;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(
    AppScope(
      model: model,
      child: MaterialApp(
        theme: buildGalleyTheme(Brightness.light),
        locale: const Locale('zh'),
        localizationsDelegates: L10n.localizationsDelegates,
        supportedLocales: L10n.supportedLocales,
        home: Builder(
          builder: (context) => DetailHost(
            open: (key, builder) => Navigator.of(
              context,
            ).push(MaterialPageRoute<void>(builder: builder)),
            selectedKey: null,
            child: const Scaffold(body: PassPage()),
          ),
        ),
      ),
    ),
  );
  await tester.pump();
  await tester.pump();
  return model;
}

void main() {
  testWidgets('等你处理的会话跨机器排在最上面：写在等什么、哪台机器，不在这里批', (tester) async {
    await _pump(tester);
    expect(find.text('3 件事等你'), findsOneWidget);
    expect(find.text('修复 markdown 链接解析'), findsOneWidget);
    expect(find.text('接入 sing-box 路由'), findsOneWidget);
    expect(find.textContaining('运行测试，确认链接解析的修复 · MacBook Pro'), findsOneWidget);
    expect(find.textContaining('路由规则放在哪一层？ · home-mini'), findsOneWidget);
    expect(find.text('允许'), findsNothing, reason: '审批只在对话里答');
    // 灶台仍按机器分组；离线的机器诚实地写出数据时间。
    await tester.scrollUntilVisible(
      find.textContaining('重连中… · 显示的是'),
      300,
      scrollable: find.byType(Scrollable).first,
    );
    expect(find.textContaining('重连中… · 显示的是'), findsOneWidget);
  });

  testWidgets('点等你的会话进对话页，在输入框上方的单据里处理', (tester) async {
    await _pump(tester);
    await tester.tap(find.text('修复 markdown 链接解析'));
    await tester.pumpAndSettle();
    expect(find.text('允许一次'), findsOneWidget);
    expect(find.text('cargo test -p smelt-acp-view'), findsWidgets);
  });

  testWidgets('灶台上的会话左滑出删除，确认后才删', (tester) async {
    final backend = TestBackend();
    await _pump(tester, backend: backend);
    final row = find.text('整理 workspace 文档');
    final inDialog = find.descendant(
      of: find.byType(AlertDialog),
      matching: find.text('删除'),
    );

    Future<void> askToDelete() async {
      await tester.scrollUntilVisible(
        row,
        200,
        scrollable: find.byType(Scrollable).first,
      );
      await tester.drag(row, const Offset(-400, 0));
      await settle(tester);
      await tester.tap(find.text('删除'));
      await settle(tester);
      expect(find.text('删除这段对话？'), findsOneWidget);
    }

    await askToDelete();
    await tester.tap(find.text('取消'));
    await settle(tester);
    expect(backend.deleted, isEmpty);

    await askToDelete();
    await tester.tap(inDialog);
    await settle(tester);
    expect(backend.deleted, [('rt-mbp', 's-docs')]);
  });

  testWidgets('离线机器的缓存行不给滑：删不了', (tester) async {
    await _pump(tester, backend: TestBackend());
    final row = find.text('cargo build --release');
    await tester.scrollUntilVisible(
      row,
      200,
      scrollable: find.byType(Scrollable).first,
    );
    expect(
      find.ancestor(of: row, matching: find.byType(Slidable)),
      findsNothing,
    );
  });

  testWidgets('没有机器时只谈怎么配对', (tester) async {
    final backend = DemoBackend();
    for (final id in ['rt-mbp', 'rt-mini', 'rt-build']) {
      await backend.forgetRuntime(id);
    }
    await _pump(tester, backend: backend);
    expect(find.text('配对第一台机器'), findsOneWidget);
    expect(find.text('扫描配对码'), findsOneWidget);
  });
}
