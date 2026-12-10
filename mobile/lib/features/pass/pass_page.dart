import 'package:flutter/material.dart';
import 'package:flutter/semantics.dart';
import 'package:flutter_slidable/flutter_slidable.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

import '../../data/models.dart';
import '../../data/stores.dart';
import '../../l10n/gen/l10n.dart';
import '../../theme/galley.dart';
import '../../ui/adaptive.dart';
import '../../ui/agent_glyph.dart';
import '../../ui/buttons.dart';
import '../../ui/page.dart';
import '../../ui/shelf.dart';
import '../../ui/station.dart';
import '../../ui/status.dart';
import '../../ui/time.dart';
import '../launch/new_session_sheet.dart';
import '../machines/pairing.dart';
import '../session/delete_session.dart';
import '../session/open_session.dart';

/// 指挥台：等你处理的会话 + 各灶台在做的事。
///
/// 等你的事在这里只露一行，点进对话里处理：审批和询问只在对话页的输入框上方答，看得到
/// 来龙去脉，也不会在几处摆出几种不一样的按钮。
class PassPage extends StatefulWidget {
  const PassPage({super.key, this.onShowAllSessions});

  /// 切到「会话」页（可按机器筛）。
  final void Function(String? runtimeId)? onShowAllSessions;

  @override
  State<PassPage> createState() => _PassPageState();
}

class _PassPageState extends State<PassPage> {
  final _scroll = ScrollController();
  final _stationKeys = <String, GlobalKey>{};
  String? _guide;

  @override
  void initState() {
    super.initState();
    _scroll.addListener(_updateGuide);
  }

  @override
  void dispose() {
    _scroll.dispose();
    super.dispose();
  }

  /// 导词：标题收起后，写出当前滚到哪台机器。
  void _updateGuide() {
    final fleet = AppScope.of(context).fleet.value;
    final barBottom =
        MediaQuery.paddingOf(context).top + kToolbarHeight + Space.sm;
    String? current;
    for (final runtime in fleet.runtimes) {
      final box =
          _stationKeys[runtime.id]?.currentContext?.findRenderObject()
              as RenderBox?;
      if (box == null || !box.attached) continue;
      if (box.localToGlobal(Offset.zero).dy <= barBottom) {
        current = runtime.name;
      }
    }
    if (current != _guide) setState(() => _guide = current);
  }

  @override
  Widget build(BuildContext context) {
    final l10n = L10n.of(context);
    final model = AppScope.of(context);
    return ListenableBuilder(
      listenable: Listenable.merge([model.fleet, model.pass, model.workspaces]),
      builder: (context, _) {
        final fleet = model.fleet.value;
        final pass = model.pass.value;
        if (fleet.runtimes.isEmpty) {
          return GalleyPage(
            title: l10n.passTitle,
            slivers: [
              SliverFillRemaining(
                hasScrollBody: false,
                child: Center(
                  child: EmptyNote(
                    icon: LucideIcons.qrCode,
                    title: l10n.passNoMachinesTitle,
                    body: l10n.passNoMachinesBody,
                    action: GalleyButton.solid(
                      label: l10n.passScanCode,
                      icon: LucideIcons.scanLine,
                      onPressed: () => startPairing(context),
                    ),
                  ),
                ),
              ),
            ],
          );
        }

        final stations = {for (final s in pass.stations) s.runtimeId: s};
        return SlidableAutoCloseBehavior(
          child: GalleyPage(
            title: l10n.passTitle,
            controller: _scroll,
            guide: _guide,
            onRefresh: () => model.backend.verifyConnections(),
            actions: [
              IconButton(
                tooltip: l10n.passNewSession,
                icon: const Icon(LucideIcons.plus),
                onPressed: () => showNewSessionSheet(context),
              ),
            ],
            slivers: [
              if (pass.tickets.isNotEmpty)
                SliverToBoxAdapter(
                  child: _WaitingSection(tickets: pass.tickets, fleet: fleet),
                ),
              for (final (index, runtime) in fleet.runtimes.indexed)
                SliverToBoxAdapter(
                  child: _StationSection(
                    key: _stationKeys.putIfAbsent(runtime.id, GlobalKey.new),
                    runtime: runtime,
                    station: stations[runtime.id],
                    first: index == 0 && pass.tickets.isEmpty,
                    onShowAll: () => widget.onShowAllSessions?.call(runtime.id),
                  ),
                ),
            ],
          ),
        );
      },
    );
  }
}

/// 等你处理的会话：先来的在前，跨机器排在一组。
class _WaitingSection extends StatelessWidget {
  const _WaitingSection({required this.tickets, required this.fleet});

  final List<PassTicket> tickets;
  final FleetView fleet;

  @override
  Widget build(BuildContext context) {
    final c = GalleyColors.of(context);
    final l10n = L10n.of(context);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        ShelfHeader(
          first: true,
          leading: Icon(
            LucideIcons.hand,
            size: Strokes.iconSmall,
            color: c.heatInk,
          ),
          title: l10n.passTicketsWaiting(tickets.length),
        ),
        Shelf(
          children: [
            for (final ticket in tickets)
              if (fleet.runtimes
                      .where((r) => r.id == ticket.runtimeId)
                      .firstOrNull
                  case final runtime?)
                _SessionLine(
                  runtime: runtime,
                  session: ticket.session,
                  waitingSince: DateTime.fromMillisecondsSinceEpoch(
                    ticket.waitingSince,
                  ),
                  showMachine: fleet.runtimes.length > 1,
                ),
          ],
        ),
      ],
    );
  }
}

class _StationSection extends StatelessWidget {
  const _StationSection({
    super.key,
    required this.runtime,
    required this.station,
    required this.first,
    required this.onShowAll,
  });

  final FleetRuntime runtime;
  final PassStation? station;
  final bool first;
  final VoidCallback onShowAll;

  @override
  Widget build(BuildContext context) {
    final c = GalleyColors.of(context);
    final t = GalleyText.of(context);
    final l10n = L10n.of(context);
    final color = c.station(runtime.record.accent);
    final s = station;

    String status = linkLabel(l10n, runtime.status);
    if (!runtime.online && s?.savedAtMs != null) {
      // 和设置里同一种说法（重连中 / 离线 / 被移除），再加上数据是几点的。
      status = l10n.machineStatusCached(
        cachedStatusLabel(l10n, runtime.status),
        formatClock(DateTime.fromMillisecondsSinceEpoch(s!.savedAtMs!)),
      );
    }

    final rows = <Widget>[
      for (final session in s?.running ?? const <SessionSummary>[])
        // 缓存里的「在做」只是上次看到的样子：不呼吸、不走表。
        _SessionLine(
          runtime: runtime,
          session: session,
          live: !(s?.cached ?? false),
          stale: s?.cached ?? false,
        ),
      for (final session in s?.done ?? const <SessionSummary>[])
        _SessionLine(runtime: runtime, session: session),
      for (final session in s?.recent ?? const <SessionSummary>[])
        _SessionLine(runtime: runtime, session: session, quiet: true),
    ];

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        ShelfHeader(
          first: first,
          leading: StationTape(color: color, height: Strokes.headerTape),
          title: runtime.name,
          trailing: Text(
            status,
            style: t.meta.copyWith(
              color: runtime.needsAttention ? c.danger : c.inkMuted,
            ),
          ),
        ),
        if (runtime.needsAttention)
          Padding(
            padding: const EdgeInsets.fromLTRB(
              Space.page,
              0,
              Space.page,
              Space.sm,
            ),
            child: Align(
              alignment: Alignment.centerLeft,
              child: GalleyButton.quiet(
                label: l10n.passRepair,
                icon: LucideIcons.scanLine,
                onPressed: () => startPairing(context),
              ),
            ),
          ),
        Opacity(
          opacity: runtime.online || rows.isEmpty ? 1 : 0.72,
          child: Shelf(
            children: [
              ...rows,
              ShelfRow(
                title: Text(
                  rows.isEmpty ? l10n.passStationIdle : l10n.passSeeAllSessions,
                ),
                titleStyle: t.callout.copyWith(
                  color: rows.isEmpty ? c.inkMuted : c.ink,
                ),
                trailing: Icon(
                  LucideIcons.chevronRight,
                  size: Strokes.iconSmall,
                  color: c.inkFaint,
                ),
                onTap: onShowAll,
              ),
            ],
          ),
        ),
      ],
    );
  }
}

class _SessionLine extends StatelessWidget {
  const _SessionLine({
    required this.runtime,
    required this.session,
    this.live = false,
    this.quiet = false,
    this.stale = false,
    this.waitingSince,
    this.showMachine = false,
  });

  final FleetRuntime runtime;
  final SessionSummary session;
  final bool live;
  final bool quiet;
  final bool stale;

  /// 在等你：副标题写在等什么，右边计等了多久。
  final DateTime? waitingSince;

  /// 不在机器分组下面（等你的那组跨机器）：副标题带上机器名。
  final bool showMachine;

  @override
  Widget build(BuildContext context) {
    final c = GalleyColors.of(context);
    final l10n = L10n.of(context);
    final host = DetailHost.of(context);
    final key = sessionKey(runtime.id, session.id);
    final updated = fromUnixSeconds(session.updatedAt);
    // 运行中计的是这一轮跑了多久，不是「上次有动静到现在」：后者每换一个阶段就归零。
    // 运行时太旧不报本轮开始时间时不计时，退回写最后活动时间。
    final turnStarted = fromUnixSeconds(session.turnStartedAt);
    final selected = host.selectedKey == key;
    final row = ColoredBox(
      color: selected ? c.control : Colors.transparent,
      child: ShelfRow(
        leading: StatusMark(
          mark: session.mark,
          label: phaseLabel(l10n, session.phase),
          stale: stale,
        ),
        title: Text(session.title),
        titleStyle: quiet ? GalleyText.of(context).callout : null,
        subtitle: Row(
          children: [
            AgentGlyph(
              agent: sessionGlyphAgent(session),
              terminal: session.isTerminal,
              color: c.inkMuted,
              size: Strokes.glyphSmall,
            ),
            const SizedBox(width: Space.xs),
            Flexible(
              child: Text(
                [
                  live || waitingSince != null
                      ? (session.detail ?? phaseLabel(l10n, session.phase))
                      // 智能体和自定义 Agent 写它们自己的名字，和会话页一致。
                      : AppScope.of(
                          context,
                        ).workspaces.agentLabel(l10n, runtime.id, session),
                  if (showMachine) runtime.name,
                  ?session.placeLabel,
                ].join(' · '),
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
            ),
          ],
        ),
        trailing: waitingSince != null
            ? ElapsedLabel(
                since: waitingSince!,
                style: GalleyText.of(
                  context,
                ).monoTime.copyWith(color: c.heatInk),
              )
            : live && turnStarted != null
            ? ElapsedLabel(
                since: turnStarted,
                style: GalleyText.of(context).monoTime.copyWith(color: c.ok),
              )
            : ListenableBuilder(
                listenable: Clock.instance,
                builder: (context, _) => Text(
                  formatAgo(l10n, updated, DateTime.now()) ?? '',
                  style: GalleyText.of(context).meta,
                ),
              ),
        onTap: () => openSession(context, runtime.id, session),
      ),
    );

    // 机器离线时这一行只是缓存，删不了，不给滑。
    if (!runtime.online) return row;
    void delete() => confirmDeleteSession(context, runtime, session);
    return Semantics(
      // 左滑是藏起来的手势，读屏滑不出按钮：删除另给一条读屏动作。
      customSemanticsActions: {
        CustomSemanticsAction(label: l10n.commonDelete): delete,
      },
      child: Slidable(
        key: ValueKey(key),
        groupTag: 'pass',
        endActionPane: ActionPane(
          motion: const DrawerMotion(),
          extentRatio: 0.28,
          // 不给一划到底就删：删除会结束进程，滑出按钮 → 点 → 确认，三步都留着。
          children: [
            SlidableAction(
              onPressed: (_) => delete(),
              backgroundColor: c.danger,
              foregroundColor: c.onSolid,
              icon: LucideIcons.trash2,
              label: l10n.commonDelete,
            ),
          ],
        ),
        child: row,
      ),
    );
  }
}
