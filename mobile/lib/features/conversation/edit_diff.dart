/// 改动文件：工具行下的文件标签（文件名 +增 −删），点开整页看 diff。
///
/// 跟桌面一样，diff 不在工具输出里铺开，只在这里看：标签一眼看出改了哪些文件，整页能横向
/// 滚、换行、上色、切换文件，比挤在对话流里的小框好读。
library;

import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

import '../../data/models.dart';
import '../../data/stores.dart';
import '../../l10n/gen/l10n.dart';
import '../../theme/galley.dart';
import '../../theme/syntax.dart';
import '../files/code_view.dart';
import '../files/file_links.dart';
import 'conversation_logic.dart';

/// 一排改动文件标签。点哪个就从哪个文件开始看。
class EditedFileChips extends StatelessWidget {
  const EditedFileChips({super.key, required this.files});

  final List<EditedFile> files;

  @override
  Widget build(BuildContext context) {
    return Wrap(
      spacing: Space.xs,
      runSpacing: Space.xs,
      children: [
        for (final (i, file) in files.indexed)
          _FileChip(file: file, onTap: () => openEditDiff(context, files, i)),
      ],
    );
  }
}

class _FileChip extends StatelessWidget {
  const _FileChip({
    required this.file,
    required this.onTap,
    this.selected = false,
  });

  final EditedFile file;
  final VoidCallback onTap;
  final bool selected;

  @override
  Widget build(BuildContext context) {
    final c = GalleyColors.of(context);
    final t = GalleyText.of(context);
    final l10n = L10n.of(context);
    return Semantics(
      button: true,
      selected: selected,
      label: l10n.conversationEditedFile(file.name, file.added, file.removed),
      excludeSemantics: true,
      child: Material(
        color: selected ? c.shelfPressed : c.shelf,
        shape: RoundedRectangleBorder(
          side: BorderSide(
            color: selected ? c.inkFaint : c.hairline,
            width: Strokes.hairline,
          ),
          borderRadius: const BorderRadius.all(Radii.chip),
        ),
        child: InkWell(
          onTap: onTap,
          borderRadius: const BorderRadius.all(Radii.chip),
          child: Padding(
            padding: const EdgeInsets.symmetric(
              horizontal: Space.sm,
              vertical: Space.xs + Space.xxs,
            ),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                Icon(
                  LucideIcons.fileDiff,
                  size: Strokes.glyphSmall,
                  color: c.inkMuted,
                ),
                const SizedBox(width: Space.xs),
                ConstrainedBox(
                  constraints: const BoxConstraints(maxWidth: 200),
                  child: Text(
                    file.name,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: t.monoHead.copyWith(color: c.ink),
                  ),
                ),
                if (file.added > 0) ...[
                  const SizedBox(width: Space.xs),
                  Text(
                    '+${file.added}',
                    style: t.monoHead.copyWith(color: c.ok),
                  ),
                ],
                if (file.removed > 0) ...[
                  const SizedBox(width: Space.xs),
                  Text(
                    '-${file.removed}',
                    style: t.monoHead.copyWith(color: c.danger),
                  ),
                ],
              ],
            ),
          ),
        ),
      ),
    );
  }
}

/// 推一页 diff，从第 [initial] 个文件开始。对话里能解析文件链接时，页上也能打开文件。
void openEditDiff(BuildContext context, List<EditedFile> files, int initial) {
  final scope = FileLinkScope.maybeOf(context);
  unawaited(
    Navigator.of(context).push<void>(
      MaterialPageRoute(
        builder: (_) {
          final page = EditDiffPage(
            files: files,
            initial: initial,
            cwd: scope?.cwd,
          );
          return scope == null
              ? page
              : FileLinkScope(
                  runtimeId: scope.runtimeId,
                  cwd: scope.cwd,
                  child: page,
                );
        },
      ),
    ),
  );
}

class EditDiffPage extends StatefulWidget {
  const EditDiffPage({
    super.key,
    required this.files,
    required this.initial,
    this.cwd,
  });

  final List<EditedFile> files;
  final int initial;

  /// 路径在它下面时标题下写相对路径。
  final String? cwd;

  @override
  State<EditDiffPage> createState() => _EditDiffPageState();
}

class _EditDiffPageState extends State<EditDiffPage> {
  late int _index = widget.initial;
  bool _wrap = false;

  String _shown(String path) {
    final cwd = widget.cwd;
    if (cwd == null || cwd.isEmpty) return path;
    final base = cwd.endsWith('/') || cwd.endsWith(r'\') ? cwd : '$cwd/';
    return path.startsWith(base) ? path.substring(base.length) : path;
  }

  @override
  Widget build(BuildContext context) {
    final c = GalleyColors.of(context);
    final t = GalleyText.of(context);
    final l10n = L10n.of(context);
    final file = widget.files[_index];
    final linkable = FileLinkScope.maybeOf(context) != null;
    return Scaffold(
      backgroundColor: c.ground,
      appBar: AppBar(
        title: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(file.name, maxLines: 1, overflow: TextOverflow.ellipsis),
            Text(
              [
                _shown(file.path),
                if (file.newFile) l10n.conversationNewFile,
              ].join(' · '),
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: t.caption.copyWith(color: c.inkMuted),
            ),
          ],
        ),
        actions: [
          IconButton(
            tooltip: _wrap ? l10n.filesNoWrap : l10n.filesWrap,
            icon: Icon(
              _wrap ? LucideIcons.arrowRightToLine : LucideIcons.wrapText,
            ),
            onPressed: () => setState(() => _wrap = !_wrap),
          ),
          if (linkable)
            IconButton(
              tooltip: l10n.conversationOpenFile,
              icon: const Icon(LucideIcons.fileText),
              onPressed: () =>
                  openFileLink(context, literalFileTarget(file.path)),
            ),
        ],
      ),
      body: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (widget.files.length > 1)
            SizedBox(
              height: Space.touch,
              child: ListView(
                scrollDirection: Axis.horizontal,
                padding: const EdgeInsets.symmetric(
                  horizontal: Space.page,
                  vertical: Space.xs,
                ),
                children: [
                  for (final (i, f) in widget.files.indexed) ...[
                    if (i > 0) const SizedBox(width: Space.xs),
                    _FileChip(
                      file: f,
                      selected: i == _index,
                      onTap: () => setState(() => _index = i),
                    ),
                  ],
                ],
              ),
            ),
          // 不做左右滑换文件：不换行时正文要横向滚，两个手势会抢。
          Expanded(
            child: _FileDiff(key: ValueKey(file.path), file: file, wrap: _wrap),
          ),
        ],
      ),
    );
  }
}

/// diff 页的一行：哪一处修改的小标题，或那一处里的一行。
sealed class _Row {
  const _Row();
}

class _SectionRow extends _Row {
  const _SectionRow(this.index, this.total);
  final int index;
  final int total;
}

class _LineRow extends _Row {
  const _LineRow(this.diff, this.line);
  final int diff;
  final DiffHunkLine line;
}

/// 一个文件的所有改动，一处接一处。
class _FileDiff extends StatefulWidget {
  const _FileDiff({super.key, required this.file, required this.wrap});

  final EditedFile file;
  final bool wrap;

  @override
  State<_FileDiff> createState() => _FileDiffState();
}

class _FileDiffState extends State<_FileDiff> {
  late final List<_Row> _rows;
  late final int _maxChars;

  /// 每处修改的高亮，按 `DiffView.lines` 下标；没取到前画纯文本。
  late final List<List<List<TokenSpan>>?> _spans = List.filled(
    widget.file.diffs.length,
    null,
  );

  @override
  void initState() {
    super.initState();
    final diffs = widget.file.diffs;
    _rows = [
      for (final (i, diff) in diffs.indexed) ...[
        if (diffs.length > 1) _SectionRow(i + 1, diffs.length),
        for (final line in foldUnchanged(diff.lines)) _LineRow(i, line),
      ],
    ];
    _maxChars = diffs
        .expand((d) => d.lines)
        .fold(0, (m, l) => math.max(m, l.text.length));
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    if (_requested) return;
    _requested = true;
    final backend = AppScope.of(context).backend;
    for (final (i, diff) in widget.file.diffs.indexed) {
      unawaited(
        backend.highlightDiff(diff.path, diff.lines).then((spans) {
          if (mounted) setState(() => _spans[i] = spans);
        }, onError: (Object _) {}),
      );
    }
  }

  bool _requested = false;

  @override
  Widget build(BuildContext context) {
    final c = GalleyColors.of(context);
    final t = GalleyText.of(context);
    final syntax = SyntaxColors.of(context);
    final l10n = L10n.of(context);
    final scaler = MediaQuery.textScalerOf(context);
    final code = t.code.copyWith(color: c.ink);
    final charWidth = monoCharWidth(code, scaler);
    final gutter = charWidth * 2 + Space.md;

    Widget row(BuildContext context, int index) => switch (_rows[index]) {
      _SectionRow(:final index, :final total) => Padding(
        padding: EdgeInsets.fromLTRB(
          Space.md,
          index == 1 ? Space.xs : Space.lg,
          Space.md,
          Space.xs,
        ),
        child: Text(
          l10n.conversationEditSection(index, total),
          style: t.caption.copyWith(color: c.inkMuted),
        ),
      ),
      _LineRow(line: DiffSkipped(:final count)) => Padding(
        padding: const EdgeInsets.symmetric(
          horizontal: Space.md,
          vertical: Space.xxs,
        ),
        child: Text(
          l10n.conversationUnchangedLines(count),
          style: t.caption.copyWith(color: c.inkFaint),
        ),
      ),
      _LineRow(:final diff, line: DiffShown(:final line, :final index)) =>
        ColoredBox(
          color: switch (line.op) {
            DiffOp.insert => c.okWash,
            DiffOp.delete => c.dangerWash,
            DiffOp.equal => Colors.transparent,
          },
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              SizedBox(
                width: gutter,
                child: Text(
                  switch (line.op) {
                    DiffOp.insert => '+',
                    DiffOp.delete => '-',
                    DiffOp.equal => '',
                  },
                  textAlign: TextAlign.center,
                  style: code.copyWith(
                    color: line.op == DiffOp.insert ? c.ok : c.danger,
                  ),
                ),
              ),
              Expanded(
                child: Text.rich(
                  TextSpan(
                    style: code,
                    children: [
                      if (_spans[diff]?.elementAtOrNull(index)
                          case final spans?)
                        for (final span in spans)
                          TextSpan(
                            text: span.text,
                            style: syntaxStyle(span.kind, code, c, syntax),
                          )
                      else
                        TextSpan(text: line.text),
                      if (line.noNewline)
                        TextSpan(
                          text: '  ${l10n.conversationNoNewlineAtEnd}',
                          style: t.caption.copyWith(color: c.inkFaint),
                        ),
                    ],
                  ),
                  softWrap: widget.wrap,
                  maxLines: widget.wrap ? null : 1,
                  overflow: TextOverflow.clip,
                ),
              ),
            ],
          ),
        ),
    };

    final list = ListView.builder(
      padding: EdgeInsets.only(
        top: Space.sm,
        bottom: MediaQuery.paddingOf(context).bottom + Space.xxl,
      ),
      itemCount: _rows.length,
      itemBuilder: row,
    );
    final body = widget.wrap
        ? list
        : LayoutBuilder(
            builder: (context, constraints) => SingleChildScrollView(
              scrollDirection: Axis.horizontal,
              child: SizedBox(
                width: math.max(
                  constraints.maxWidth,
                  gutter + _maxChars * charWidth + Space.page,
                ),
                height: constraints.maxHeight,
                child: list,
              ),
            ),
          );
    return ColoredBox(
      color: c.shelf,
      child: SelectionArea(child: body),
    );
  }
}
