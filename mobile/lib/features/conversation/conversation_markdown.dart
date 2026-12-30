import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_markdown_plus/flutter_markdown_plus.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:markdown/markdown.dart' as md;

import '../../l10n/gen/l10n.dart';
import '../files/file_links.dart';
import '../files/markdown_image.dart';

import '../../theme/galley.dart';
import '../../utils/bare_url.dart';

/// 助手正文：markdown，不套气泡。代码块等宽、搁板底、细边框、顶栏带语言标与一键复制。
class ConversationMarkdown extends StatelessWidget {
  const ConversationMarkdown({
    super.key,
    required this.data,
    this.muted = false,
  });

  final String data;

  /// 思考块：整段降一档颜色。
  final bool muted;

  @override
  Widget build(BuildContext context) {
    final c = GalleyColors.of(context);
    final t = GalleyText.of(context);
    final ink = muted ? c.inkMuted : c.ink;
    final body = t.body.copyWith(color: ink);
    // 行内代码在钢底正文里成一小块搁板；代码块由 `_CodeBlockBuilder` 单独渲染，不叠加底色。
    final inlineCode = t.code.copyWith(
      color: ink,
      backgroundColor: c.shelf,
      fontSize: (t.body.fontSize ?? 16) * 0.88,
    );
    final blockCode = inlineCode.copyWith(backgroundColor: Colors.transparent);
    return MarkdownBody(
      data: data,
      selectable: true,
      builders: {'pre': _CodeBlockBuilder(codeStyle: blockCode)},
      inlineSyntaxes: [_BareUrlSyntax(), MarkdownImageSyntax()],
      // 外面有 [FileLinkScope] 时，指向那台机器上文件的链接在 App 里预览。
      onTapLink: (_, href, _) => openMarkdownLink(context, href),
      imageBuilder: (uri, _, alt) => MarkdownImage(uri: uri, alt: alt),
      styleSheet: MarkdownStyleSheet.fromTheme(Theme.of(context)).copyWith(
        p: body,
        a: body.copyWith(
          color: c.link,
          decoration: TextDecoration.underline,
          decorationColor: c.link,
        ),
        strong: body.copyWith(fontWeight: FontWeight.w600),
        em: body.copyWith(fontStyle: FontStyle.italic),
        del: body.copyWith(decoration: TextDecoration.lineThrough),
        h1: t.title.copyWith(color: ink),
        h2: t.title.copyWith(color: ink),
        h3: t.headline.copyWith(color: ink),
        h4: t.bodyStrong.copyWith(color: ink),
        h5: t.bodyStrong.copyWith(color: ink),
        h6: t.bodyStrong.copyWith(color: ink),
        h1Padding: const EdgeInsets.only(top: Space.sm),
        h2Padding: const EdgeInsets.only(top: Space.sm),
        h3Padding: const EdgeInsets.only(top: Space.xs),
        code: inlineCode,
        codeblockPadding: const EdgeInsets.all(Space.md),
        codeblockDecoration: BoxDecoration(
          color: c.shelf,
          border: Border.all(color: c.hairline, width: Strokes.hairline),
          borderRadius: const BorderRadius.all(Radii.control),
        ),
        blockquote: body.copyWith(color: c.inkMuted),
        blockquotePadding: const EdgeInsets.symmetric(
          horizontal: Space.md,
          vertical: Space.sm,
        ),
        blockquoteDecoration: BoxDecoration(
          color: c.control,
          borderRadius: const BorderRadius.all(Radii.chip),
        ),
        listBullet: body,
        listIndent: Space.xxl,
        blockSpacing: Space.md,
        tableHead: t.label.copyWith(color: ink),
        tableBody: t.meta.copyWith(color: ink),
        tableBorder: TableBorder.all(
          color: c.hairline,
          width: Strokes.hairline,
        ),
        tableCellsPadding: const EdgeInsets.symmetric(
          horizontal: Space.sm,
          vertical: Space.xs,
        ),
        horizontalRuleDecoration: BoxDecoration(
          border: Border(top: BorderSide(color: c.hairline)),
        ),
        checkbox: body,
      ),
    );
  }
}

/// 裸网址按 [bareUrlEnd] 断开再交给 GFM 的规则：GFM 只认空白为界，中文标点和后半句都会
/// 算进网址，紧跟在中文后面的网址又完全不认。
class _BareUrlSyntax extends md.AutolinkExtensionSyntax {
  static final _prefix = RegExp(r'https?://|www\.', caseSensitive: false);

  /// GFM 允许网址紧跟在这些字符后面；中文不在其中，另外放行。
  static const _before = '\n *_~(>';

  @override
  bool tryMatch(md.InlineParser parser, [int? startMatchPos]) {
    final source = parser.source;
    final start = startMatchPos ?? parser.pos;
    final prefix = _prefix.matchAsPrefix(source, start);
    if (prefix == null) return super.tryMatch(parser, startMatchPos);
    final before = start > 0 ? source[start - 1] : ' ';
    if (before.codeUnitAt(0) < 0x80 && !_before.contains(before)) {
      return false;
    }
    final end = bareUrlEnd(source.codeUnits, start, prefix.end);
    final match = pattern.matchAsPrefix(source.substring(start, end));
    if (match == null) return false;
    parser.writeText();
    // 已经在 `[…](…)` 的文字里，不能再套一层链接。
    if (source.startsWith('](', end)) {
      parser
        ..addNode(md.Text(match[0]!))
        ..consume(match.end);
      return true;
    }
    return onMatch(parser, match);
  }
}

class _CodeBlockBuilder extends MarkdownElementBuilder {
  _CodeBlockBuilder({required this.codeStyle});

  final TextStyle codeStyle;

  @override
  Widget? visitElementAfterWithContext(
    BuildContext context,
    md.Element element,
    TextStyle? preferredStyle,
    TextStyle? parentStyle,
  ) {
    final raw = element.textContent;
    // CommonMark 的围栏/缩进代码块固定在末尾补一个换行，展示与复制都剥掉这一行尾换行。
    final code = raw.endsWith('\n') ? raw.substring(0, raw.length - 1) : raw;
    return _MarkdownCodeBlock(
      code: code,
      language: _codeBlockLanguage(element),
      codeStyle: codeStyle,
    );
  }
}

String? _codeBlockLanguage(md.Element element) {
  final children = element.children;
  if (children == null || children.isEmpty) return null;
  final first = children.first;
  if (first is! md.Element || first.tag != 'code') return null;
  final cls = first.attributes['class'];
  if (cls == null || !cls.startsWith('language-')) return null;
  final lang = cls.substring('language-'.length).trim();
  return lang.isEmpty ? null : lang;
}

class _MarkdownCodeBlock extends StatefulWidget {
  const _MarkdownCodeBlock({
    required this.code,
    required this.language,
    required this.codeStyle,
  });

  final String code;
  final String? language;
  final TextStyle codeStyle;

  @override
  State<_MarkdownCodeBlock> createState() => _MarkdownCodeBlockState();
}

class _MarkdownCodeBlockState extends State<_MarkdownCodeBlock> {
  static const _copiedResetDelay = Duration(milliseconds: 1500);

  final _scrollController = ScrollController();
  Timer? _copiedTimer;
  bool _copied = false;

  @override
  void didUpdateWidget(covariant _MarkdownCodeBlock oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.code != widget.code && _copied) {
      _copiedTimer?.cancel();
      _copied = false;
    }
  }

  @override
  void dispose() {
    _copiedTimer?.cancel();
    _scrollController.dispose();
    super.dispose();
  }

  void _copy() {
    final l10n = L10n.of(context);
    unawaited(Clipboard.setData(ClipboardData(text: widget.code)));
    HapticFeedback.selectionClick();
    _copiedTimer?.cancel();
    setState(() => _copied = true);
    _copiedTimer = Timer(_copiedResetDelay, () {
      if (mounted) setState(() => _copied = false);
    });
    ScaffoldMessenger.maybeOf(context)
      ?..clearSnackBars()
      ..showSnackBar(SnackBar(content: Text(l10n.commonCopied)));
  }

  @override
  Widget build(BuildContext context) {
    final c = GalleyColors.of(context);
    final t = GalleyText.of(context);
    final l10n = L10n.of(context);
    final language = widget.language;
    final hasHeader = language != null || widget.code.isNotEmpty;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: [
        if (hasHeader)
          DecoratedBox(
            decoration: BoxDecoration(
              border: Border(
                bottom: BorderSide(color: c.hairline, width: Strokes.hairline),
              ),
            ),
            child: Row(
              children: [
                if (language != null)
                  Expanded(
                    child: Padding(
                      padding: const EdgeInsets.only(left: Space.md),
                      child: Text(
                        language,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: t.monoHead.copyWith(color: c.inkMuted),
                      ),
                    ),
                  )
                else
                  const Spacer(),
                if (widget.code.isNotEmpty)
                  // 外层 Container 的 shelf 底色画在 Scaffold 的 Material 上面，
                  // 这里包一层透明 Material，按下态高亮才能落在代码框顶栏表面。
                  Material(
                    type: MaterialType.transparency,
                    child: Tooltip(
                      message: l10n.conversationCopyCode,
                      child: Semantics(
                        button: true,
                        label: _copied
                            ? l10n.commonCopied
                            : l10n.conversationCopyCode,
                        excludeSemantics: true,
                        child: InkWell(
                          onTap: _copy,
                          highlightColor: c.shelfPressed,
                          child: ConstrainedBox(
                            constraints: const BoxConstraints(
                              minWidth: Space.touch,
                              minHeight: Space.touch,
                            ),
                            child: Padding(
                              padding: const EdgeInsets.symmetric(
                                horizontal: Space.md,
                              ),
                              child: Row(
                                mainAxisSize: MainAxisSize.min,
                                children: [
                                  Icon(
                                    _copied
                                        ? LucideIcons.check
                                        : LucideIcons.copy,
                                    size: Strokes.iconSmall,
                                    color: _copied ? c.ok : c.inkMuted,
                                  ),
                                  const SizedBox(width: Space.xs),
                                  Text(
                                    _copied
                                        ? l10n.commonCopied
                                        : l10n.commonCopy,
                                    style: t.meta.copyWith(
                                      color: _copied ? c.ok : c.inkMuted,
                                    ),
                                  ),
                                ],
                              ),
                            ),
                          ),
                        ),
                      ),
                    ),
                  ),
              ],
            ),
          ),
        Scrollbar(
          controller: _scrollController,
          child: SingleChildScrollView(
            controller: _scrollController,
            scrollDirection: Axis.horizontal,
            padding: const EdgeInsets.all(Space.md),
            child: SelectableText(widget.code, style: widget.codeStyle),
          ),
        ),
      ],
    );
  }
}

/// 等宽输出块：工具文字输出、终端输出、后台任务的尾巴。搁板底、细边框、可横向滚动。
class MonoBlock extends StatelessWidget {
  const MonoBlock({super.key, required this.child, this.footer});

  final Widget child;
  final Widget? footer;

  @override
  Widget build(BuildContext context) {
    final c = GalleyColors.of(context);
    return DecoratedBox(
      decoration: BoxDecoration(
        color: c.shelf,
        border: Border.all(color: c.hairline, width: Strokes.hairline),
        borderRadius: const BorderRadius.all(Radii.control),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        mainAxisSize: MainAxisSize.min,
        children: [
          SingleChildScrollView(
            scrollDirection: Axis.horizontal,
            padding: const EdgeInsets.all(Space.md),
            child: child,
          ),
          ?footer,
        ],
      ),
    );
  }
}
