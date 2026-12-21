import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:smelt_mobile/data/models.dart';
import 'package:smelt_mobile/data/push.dart';
import 'package:smelt_mobile/data/stores.dart';
import 'package:smelt_mobile/features/conversation/composer.dart';
import 'package:smelt_mobile/features/conversation/conversation_page.dart';
import 'package:smelt_mobile/features/home_shell.dart';
import 'package:smelt_mobile/features/machines/machine_detail_page.dart';
import 'package:smelt_mobile/features/sessions/sessions_page.dart';
import 'package:smelt_mobile/ui/glass_nav_bar.dart';
import 'package:smelt_mobile/ui/page.dart';

import 'conversation/conversation_harness.dart';

/// 平板横屏：列表栏 + 详情栏。
void _useTablet(WidgetTester tester) {
  tester.view.physicalSize = const Size(1194 * 2, 834 * 2);
  tester.view.devicePixelRatio = 2;
  addTearDown(tester.view.reset);
}

/// 演示数据里在线机器上最近动过的会话（MacBook Pro 上，42 秒前）。
const _latestTitle = '修复 markdown 链接解析';

Future<void> _settle(WidgetTester tester) async {
  for (var i = 0; i < 5; i++) {
    await tester.pump(const Duration(milliseconds: 200));
  }
}

Future<void> _tapNav(WidgetTester tester, String label) async {
  await tester.tap(
    find.descendant(
      of: find.byType(NavigationRail),
      matching: find.text(label),
    ),
  );
  await _settle(tester);
}

Future<void> _tapRow(WidgetTester tester, String title) async {
  await tester.tap(
    find.descendant(of: find.byType(SessionsPage), matching: find.text(title)),
  );
  await _settle(tester);
}

int _count(RecordingBackend backend, String call) =>
    backend.calls.where((c) => c == call).length;

/// 推一条「首页文案改版已完成」的提醒。正文是真实数据没标题时的兜底。
Future<void> _attention(WidgetTester tester, AppModel model) async {
  model.catalog.apply(
    const CatalogEvent(
      runtimeId: 'rt-mbp',
      kind: CatalogEventKind.attention,
      attention: AttentionItem(
        sessionId: 's-copy',
        title: '已完成',
        message: '会话 s-copy',
        kind: AttentionKind.success,
      ),
    ),
  );
  await _settle(tester);
}

void main() {
  testWidgets('平板：点默认详情里正显示的会话、再点已选中的会话，页面原样留着不重订', (tester) async {
    _useTablet(tester);
    final backend = RecordingBackend();
    await tester.pumpWidget(host(startModel(backend), const HomeShell()));
    await _settle(tester);
    expect(
      find.byType(ConversationPage),
      findsOneWidget,
      reason: '指挥台的默认详情是最早等你的那条对话',
    );

    await _tapNav(tester, 'Sessions');
    expect(find.byType(ConversationPage), findsOneWidget);
    final watched = _count(backend, 'watch s-md');
    final unwatched = _count(backend, 'unwatch s-md');
    expect(watched, unwatched + 1, reason: '默认详情显示最近的会话');

    await _tapRow(tester, _latestTitle);
    expect(_count(backend, 'watch s-md'), watched, reason: '默认详情就是它：不重建');
    expect(_count(backend, 'unwatch s-md'), unwatched);

    await _tapRow(tester, _latestTitle);
    expect(_count(backend, 'watch s-md'), watched, reason: '已选中的再点一次：不重建');
    expect(_count(backend, 'unwatch s-md'), unwatched);

    await _tapRow(tester, '首页文案改版');
    expect(_count(backend, 'watch s-copy'), 1);
    expect(_count(backend, 'unwatch s-md'), unwatched + 1, reason: '换了会话，旧页退订');

    await tester.pumpWidget(const SizedBox.shrink());
    await _settle(tester);
  });

  testWidgets('平板：打开过详情再切 tab，详情栏回到那个 tab 的默认内容', (tester) async {
    _useTablet(tester);
    final backend = RecordingBackend();
    await tester.pumpWidget(host(startModel(backend), const HomeShell()));
    await _settle(tester);

    await _tapNav(tester, 'Sessions');
    await _tapRow(tester, '首页文案改版');
    expect(_count(backend, 'watch s-copy'), 1);

    await _tapNav(tester, 'Settings');
    expect(
      find.byType(ConversationPage),
      findsNothing,
      reason: '上一个 tab 的详情不留着',
    );
    expect(find.byType(MachineDetailPage), findsOneWidget);
    expect(_count(backend, 'unwatch s-copy'), 1);

    final before = _count(backend, 'watch s-md');
    await _tapNav(tester, 'Sessions');
    expect(find.byType(ConversationPage), findsOneWidget);
    expect(_count(backend, 'watch s-md'), before + 1, reason: '默认内容重新放上来');

    await tester.pumpWidget(const SizedBox.shrink());
    await _settle(tester);
  });

  testWidgets('手机：提醒提示条显示会话标题，点「打开」压进对话页', (tester) async {
    usePhone(tester);
    final backend = RecordingBackend();
    final model = startModel(backend);
    await tester.pumpWidget(host(model, const HomeShell()));
    await _settle(tester);

    await tester.tap(
      find.descendant(
        of: find.byType(GlassNavBar),
        matching: find.text('Sessions'),
      ),
    );
    await _settle(tester);
    await _attention(tester, model);

    expect(find.text('MacBook Pro · 首页文案改版 · 已完成'), findsOneWidget);
    expect(find.byType(ConversationPage), findsNothing);

    await tester.tap(find.widgetWithText(SnackBarAction, 'Open'));
    await _settle(tester);
    expect(find.byType(ConversationPage), findsOneWidget);
    expect(_count(backend, 'watch s-copy'), 1);

    await tester.pumpWidget(const SizedBox.shrink());
    await _settle(tester);
  });

  testWidgets('提醒提示条带「打开」也会过几秒自己消失', (tester) async {
    usePhone(tester);
    final model = startModel(RecordingBackend());
    await tester.pumpWidget(host(model, const HomeShell()));
    await _settle(tester);

    // 首屏是待办：那里本来就列着这条，外壳不弹提示条。切到会话页才弹。
    await tester.tap(
      find.descendant(
        of: find.byType(GlassNavBar),
        matching: find.text('Sessions'),
      ),
    );
    await _settle(tester);
    await _attention(tester, model);
    expect(find.byType(SnackBar), findsOneWidget);

    await tester.pump(const Duration(seconds: 5));
    await _settle(tester);
    expect(find.byType(SnackBar), findsNothing, reason: '不点也不该一直挂着');

    await tester.pumpWidget(const SizedBox.shrink());
    await _settle(tester);
  });

  testWidgets('手机：对话页上的提醒提示条浮在输入框上方，键盘弹起时也不压住', (tester) async {
    usePhone(tester);
    final model = startModel(RecordingBackend());
    await tester.pumpWidget(host(model, const HomeShell()));
    await _settle(tester);

    await tester.tap(
      find.descendant(
        of: find.byType(GlassNavBar),
        matching: find.text('Sessions'),
      ),
    );
    await _settle(tester);
    await _tapRow(tester, _latestTitle);
    expect(find.byType(ConversationPage), findsOneWidget);

    await _attention(tester, model);
    expect(
      tester.getRect(find.byType(SnackBar)).bottom,
      lessThanOrEqualTo(tester.getRect(find.byType(Composer)).top),
    );

    tester.view.viewInsets = const FakeViewPadding(bottom: 300 * 3);
    await _settle(tester);
    // 外壳压在对话页下面是 offstage 的，按屏幕量。
    final screen = tester.view.physicalSize / tester.view.devicePixelRatio;
    final composer = tester.getRect(find.byType(Composer));
    expect(
      composer.bottom,
      lessThanOrEqualTo(screen.height - 300),
      reason: '输入框跟着键盘抬起',
    );
    expect(
      tester.getRect(find.byType(SnackBar)).bottom,
      lessThanOrEqualTo(composer.top),
    );

    await tester.pumpWidget(const SizedBox.shrink());
    await _settle(tester);
  });

  testWidgets('平板：提醒提示条点「打开」放进详情栏', (tester) async {
    _useTablet(tester);
    final backend = RecordingBackend();
    final model = startModel(backend);
    await tester.pumpWidget(host(model, const HomeShell()));
    await _settle(tester);

    await _tapNav(tester, 'Sessions');
    final unwatched = _count(backend, 'unwatch s-md');
    await _attention(tester, model);
    await tester.tap(find.widgetWithText(SnackBarAction, 'Open'));
    await _settle(tester);

    expect(_count(backend, 'watch s-copy'), 1);
    expect(_count(backend, 'unwatch s-md'), unwatched + 1, reason: '换掉默认详情');
    expect(find.byType(ConversationPage), findsOneWidget);

    await tester.pumpWidget(const SizedBox.shrink());
    await _settle(tester);
  });

  testWidgets('手机：内容伸到玻璃底栏下面，页面底部留白让开它', (tester) async {
    usePhone(tester);
    tester.view.padding = const FakeViewPadding(bottom: 34 * 3);
    tester.view.viewPadding = const FakeViewPadding(bottom: 34 * 3);
    final model = startModel(RecordingBackend());
    await tester.pumpWidget(host(model, const HomeShell()));
    await _settle(tester);

    final screen = tester.getSize(find.byType(HomeShell));
    final bar = tester.getRect(find.byType(GlassNavBar));
    final page = find.byType(GalleyPage).first;
    expect(
      tester.getRect(page).bottom,
      screen.height,
      reason: '页面铺到屏幕底，滚到胶囊下面',
    );
    expect(
      MediaQuery.paddingOf(tester.element(page)).bottom,
      greaterThanOrEqualTo(screen.height - bar.top),
      reason: '最后一行能滚出胶囊',
    );

    await tester.pumpWidget(const SizedBox.shrink());
    await _settle(tester);
  });

  testWidgets('手机：已在会话里时点同一会话的推送，不重复压栈也不重订', (tester) async {
    usePhone(tester);
    final backend = RecordingBackend();
    final model = startModel(backend);
    await tester.pumpWidget(host(model, const HomeShell()));
    await _settle(tester);

    await tester.tap(
      find.descendant(
        of: find.byType(GlassNavBar),
        matching: find.text('Sessions'),
      ),
    );
    await _settle(tester);
    await _tapRow(tester, _latestTitle);
    expect(find.byType(ConversationPage), findsOneWidget);
    final watched = _count(backend, 'watch s-md');
    final unwatched = _count(backend, 'unwatch s-md');

    model.push.pendingOpen.value = const PushTarget('rt-mbp', 's-md');
    await _settle(tester);

    expect(find.byType(ConversationPage), findsOneWidget);
    expect(_count(backend, 'watch s-md'), watched, reason: '不重建同一会话页');
    expect(_count(backend, 'unwatch s-md'), unwatched);

    await tester.pumpWidget(const SizedBox.shrink());
    await _settle(tester);
  });

  testWidgets('手机：已在会话 A 时点会话 B 的推送，替换而不是叠在上面', (tester) async {
    usePhone(tester);
    final backend = RecordingBackend();
    final model = startModel(backend);
    await tester.pumpWidget(host(model, const HomeShell()));
    await _settle(tester);

    await tester.tap(
      find.descendant(
        of: find.byType(GlassNavBar),
        matching: find.text('Sessions'),
      ),
    );
    await _settle(tester);
    await _tapRow(tester, _latestTitle);
    expect(_count(backend, 'watch s-md'), 1);

    model.push.pendingOpen.value = const PushTarget('rt-mbp', 's-copy');
    await _settle(tester);

    expect(find.byType(ConversationPage), findsOneWidget);
    expect(_count(backend, 'watch s-copy'), 1);
    expect(_count(backend, 'unwatch s-md'), 1, reason: '旧会话页被替换掉');

    Navigator.of(tester.element(find.byType(ConversationPage))).pop();
    await _settle(tester);
    expect(find.byType(ConversationPage), findsNothing, reason: '返回直接回主界面');

    await tester.pumpWidget(const SizedBox.shrink());
    await _settle(tester);
  });
}
