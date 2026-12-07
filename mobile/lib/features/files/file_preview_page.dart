/// 一个文件的预览：代码 / 文本带行号和高亮，Markdown 可在渲染和源码间切换，图片直接看，
/// 二进制和过大的文件只给说明。第一版只读。
library;

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_svg/flutter_svg.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

import '../../data/models.dart';
import '../../data/stores.dart';
import '../../l10n/gen/l10n.dart';
import '../../theme/galley.dart';
import '../../ui/buttons.dart';
import '../../ui/page.dart';
import '../conversation/conversation_markdown.dart';
import 'code_view.dart';
import 'file_links.dart';
import 'project_files_page.dart';

/// 推一页预览。对话里的链接、diff 文件头、文件页都从这里进。
///
/// `routeName` 让预览算进某个浏览流程（文件浏览里打开的，「关闭」时一起退掉）。
void openFilePreview(
  BuildContext context, {
  required String runtimeId,
  required String path,
  int? line,
  String? routeName,
}) => unawaited(
  Navigator.of(context).push<void>(
    MaterialPageRoute(
      settings: RouteSettings(name: routeName),
      builder: (_) =>
          FilePreviewPage(runtimeId: runtimeId, path: path, line: line),
    ),
  ),
);

class FilePreviewPage extends StatefulWidget {
  const FilePreviewPage({
    super.key,
    required this.runtimeId,
    required this.path,
    this.line,
  });

  final String runtimeId;

  /// 那台机器上的绝对路径。
  final String path;

  /// 打开时跳到这一行（1 基）。
  final int? line;

  @override
  State<FilePreviewPage> createState() => _FilePreviewPageState();
}

class _FilePreviewPageState extends State<FilePreviewPage> {
  OpenedFile? _file;
  String? _error;

  /// 代码默认不换行（缩进对得齐）；纯文字类文件默认换行。
  late bool _wrap = _prose(widget.path);

  /// Markdown 默认看渲染后的；带行号打开时看源码，才跳得到那一行。
  late bool _rendered = _markdown(widget.path) && widget.line == null;
  Future<String>? _fullText;

  @override
  void initState() {
    super.initState();
    unawaited(_open());
  }

  Future<void> _open() async {
    if (_error != null) setState(() => _error = null);
    // 视频、PDF 这类 App 里看不了，不读内容，直接给「下载并打开」。
    if (systemViewerFirst(widget.path)) {
      setState(() => _file = const OpenedBinary());
      return;
    }
    try {
      final file = await AppScope.of(
        context,
      ).backend.openFile(widget.runtimeId, widget.path);
      if (!mounted) {
        _release(file);
        return;
      }
      setState(() => _file = file);
    } catch (error) {
      if (mounted) setState(() => _error = describeError(error));
    }
  }

  @override
  void dispose() {
    _release(_file);
    super.dispose();
  }

  /// 文本在内核里，离开时释放。
  static void _release(OpenedFile? file) => switch (file) {
    OpenedText(:final text) => text.dispose(),
    OpenedTooLarge(head: final head?) => head.dispose(),
    _ => null,
  };

  String get _name {
    final cut = widget.path.lastIndexOf(RegExp(r'[/\\]'));
    return cut < 0 ? widget.path : widget.path.substring(cut + 1);
  }

  String get _dir {
    final cut = widget.path.lastIndexOf(RegExp(r'[/\\]'));
    return cut <= 0 ? widget.path : widget.path.substring(0, cut);
  }

  void _copyPath() {
    unawaited(Clipboard.setData(ClipboardData(text: widget.path)));
    ScaffoldMessenger.of(
      context,
    ).showSnackBar(SnackBar(content: Text(L10n.of(context).filesPathCopied)));
  }

  Future<void> _openInSystem() => showModalBottomSheet<void>(
    context: context,
    useSafeArea: true,
    builder: (sheet) => _SystemOpen(
      runtimeId: widget.runtimeId,
      path: widget.path,
      icon: LucideIcons.squareArrowOutUpRight,
      title: _name,
      body: '',
      layout: _NoteLayout.sheet,
      onOpened: () => Navigator.of(sheet).pop(),
    ),
  );

  @override
  Widget build(BuildContext context) {
    final l10n = L10n.of(context);
    final c = GalleyColors.of(context);
    final t = GalleyText.of(context);
    final text = switch (_file) {
      OpenedText(:final text) => text,
      OpenedTooLarge(:final head) => head,
      _ => null,
    };
    final markdown = _file is OpenedText && _markdown(widget.path);
    return Scaffold(
      backgroundColor: c.ground,
      appBar: AppBar(
        title: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(_name, maxLines: 1, overflow: TextOverflow.ellipsis),
            Text(
              text == null
                  ? _dir
                  : [
                      ?text.language,
                      l10n.filesLines(text.lineCount),
                    ].join(' · '),
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: t.caption.copyWith(color: c.inkMuted),
            ),
          ],
        ),
        actions: [
          if (markdown)
            IconButton(
              tooltip: _rendered ? l10n.filesShowSource : l10n.filesShowPreview,
              icon: Icon(_rendered ? LucideIcons.code : LucideIcons.bookOpen),
              onPressed: () => setState(() => _rendered = !_rendered),
            ),
          if (text != null && !(markdown && _rendered))
            IconButton(
              tooltip: _wrap ? l10n.filesNoWrap : l10n.filesWrap,
              icon: Icon(
                _wrap ? LucideIcons.arrowRightToLine : LucideIcons.wrapText,
              ),
              onPressed: () => setState(() => _wrap = !_wrap),
            ),
          // App 里看得了的文件（图片、文本）也能交给系统：存相册、分享、用别的应用打开。
          // 只显示开头的大文本在正文上面那一行里下载，这里不重复。
          if (_file case OpenedText() || OpenedImage())
            IconButton(
              tooltip: l10n.filesOpenInSystem,
              icon: const Icon(LucideIcons.squareArrowOutUpRight),
              onPressed: _openInSystem,
            ),
          IconButton(
            tooltip: l10n.filesCopyPath,
            icon: const Icon(LucideIcons.copy),
            onPressed: _copyPath,
          ),
          // 从文件浏览里打开的预览，也能一键退出整个浏览。
          if (ModalRoute.of(context)?.settings.name == projectFilesRoute)
            IconButton(
              tooltip: MaterialLocalizations.of(context).closeButtonTooltip,
              icon: const Icon(LucideIcons.x),
              onPressed: () => closeProjectFiles(context),
            ),
          const SizedBox(width: Space.xs),
        ],
      ),
      body: _body(context, l10n, text, markdown),
    );
  }

  Widget _body(
    BuildContext context,
    L10n l10n,
    TextSource? text,
    bool markdown,
  ) {
    final c = GalleyColors.of(context);
    final t = GalleyText.of(context);
    final error = _error;
    if (error != null) {
      return _CenteredNote(
        child: EmptyNote(
          icon: LucideIcons.fileX,
          title: l10n.filesOpenFailed,
          body: error,
          action: GalleyButton.solid(label: l10n.commonRetry, onPressed: _open),
        ),
      );
    }
    return switch (_file) {
      null => const Center(child: CircularProgressIndicator.adaptive()),
      OpenedText() when markdown && _rendered => FutureBuilder<String>(
        future: _fullText ??= text!.fullText(),
        builder: (context, snapshot) {
          final data = snapshot.data;
          if (data == null) {
            return const Center(child: CircularProgressIndicator.adaptive());
          }
          return FileLinkScope(
            runtimeId: widget.runtimeId,
            cwd: _dir,
            child: SingleChildScrollView(
              padding: EdgeInsets.fromLTRB(
                Space.page,
                Space.lg,
                Space.page,
                MediaQuery.paddingOf(context).bottom + Space.xxl,
              ),
              child: ConversationMarkdown(data: data),
            ),
          );
        },
      ),
      OpenedText(:final text) => Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (!text.highlighted && text.language != null)
            Padding(
              padding: const EdgeInsets.symmetric(
                horizontal: Space.page,
                vertical: Space.xs,
              ),
              child: Text(
                l10n.filesPlain,
                style: t.caption.copyWith(color: c.inkMuted),
              ),
            ),
          Expanded(
            child: CodeView(text: text, wrap: _wrap, initialLine: widget.line),
          ),
        ],
      ),
      OpenedImage(:final bytes, :final svg) => InteractiveViewer(
        maxScale: 8,
        child: Center(
          child: svg
              ? SvgPicture.memory(bytes)
              : Image.memory(
                  bytes,
                  errorBuilder: (_, _, _) => EmptyNote(
                    icon: LucideIcons.imageOff,
                    title: l10n.filesBinary,
                    body: l10n.filesBinaryBody,
                  ),
                ),
        ),
      ),
      OpenedBinary() when systemViewerFirst(widget.path) => _SystemOpen(
        runtimeId: widget.runtimeId,
        path: widget.path,
        icon: LucideIcons.fileVideo,
        title: l10n.filesSystemOnly,
        body: l10n.filesSystemOnlyBody,
      ),
      OpenedBinary() => _SystemOpen(
        runtimeId: widget.runtimeId,
        path: widget.path,
        icon: LucideIcons.fileQuestionMark,
        title: l10n.filesBinary,
        body: l10n.filesBinaryBody,
      ),
      // 太大的文本：看开头，整个文件下载后交给系统。
      OpenedTooLarge(:final size, head: final head?) => Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          _SystemOpen(
            runtimeId: widget.runtimeId,
            path: widget.path,
            icon: LucideIcons.fileWarning,
            title: l10n.filesPartial(formatBytes(size)),
            body: '',
            layout: _NoteLayout.banner,
          ),
          Expanded(
            child: CodeView(text: head, wrap: _wrap, initialLine: widget.line),
          ),
        ],
      ),
      OpenedTooLarge(:final size, :final limit) => _SystemOpen(
        runtimeId: widget.runtimeId,
        path: widget.path,
        icon: LucideIcons.fileWarning,
        title: l10n.filesTooLarge,
        body: l10n.filesTooLargeBody(formatBytes(size), formatBytes(limit)),
      ),
    };
  }
}

/// App 里看不了、该直接交给系统的文件：按扩展名认，不先读内容。和桌面
/// `plugins/conversation/model.js` 的 `prefersQuickLook` 是同一份清单。
const _systemViewerExtensions = {
  'mp4', 'mov', 'm4v', 'avi', 'mkv', 'webm', 'mpg', 'mpeg', '3gp', //
  'mp3', 'wav', 'm4a', 'aac', 'flac', 'aiff', 'aif', 'ogg', //
  'pdf', //
  'doc', 'docx', 'xls', 'xlsx', 'ppt', 'pptx', 'key', 'pages', 'numbers', 'rtf',
  'heic', 'psd', 'tif', 'tiff',
};

bool systemViewerFirst(String path) {
  final cut = path.lastIndexOf(RegExp(r'[/\\]'));
  final name = cut < 0 ? path : path.substring(cut + 1);
  final dot = name.lastIndexOf('.');
  if (dot <= 0) return false;
  return _systemViewerExtensions.contains(
    name.substring(dot + 1).toLowerCase(),
  );
}

/// App 里看不了的文件：说明原因，给「下载并打开」。下到手机缓存（显示进度，可取消），
/// 下完交给系统：iOS 是 Quick Look 预览，Android 是能打开它的应用。
class _SystemOpen extends StatefulWidget {
  const _SystemOpen({
    required this.runtimeId,
    required this.path,
    required this.icon,
    required this.title,
    required this.body,
    this.layout = _NoteLayout.page,
    this.onOpened,
  });

  final String runtimeId;
  final String path;
  final IconData icon;
  final String title;
  final String body;

  final _NoteLayout layout;

  /// 交给系统打开了（底部面板据此收起）。
  final VoidCallback? onOpened;

  @override
  State<_SystemOpen> createState() => _SystemOpenState();
}

class _SystemOpenState extends State<_SystemOpen> {
  /// 先问一下大小、对一下缓存；按钮上写多大、下过的直接是「打开」。
  FileDownload? _download;
  bool _running = false;
  String? _error;

  /// 每次开始下载加一：取消后再点，上一轮还在路上的那段回来时认得出自己作废了。
  int _runSeq = 0;

  @override
  void initState() {
    super.initState();
    // 底部面板是用户点了「用系统打开」才弹的：直接开始，不再多点一下。
    unawaited(widget.layout == _NoteLayout.sheet ? _run() : _peek());
  }

  @override
  void dispose() {
    _runSeq++;
    super.dispose();
  }

  Future<void> _peek() async {
    try {
      final download = await AppScope.of(
        context,
      ).backend.beginDownload(widget.runtimeId, widget.path);
      if (mounted) setState(() => _download = download);
    } catch (error) {
      if (mounted) setState(() => _error = describeError(error));
    }
  }

  Future<void> _run() async {
    final backend = AppScope.of(context).backend;
    final seq = ++_runSeq;
    bool live() => mounted && seq == _runSeq;
    setState(() {
      _running = true;
      _error = null;
    });
    try {
      var download =
          _download ??
          await backend.beginDownload(widget.runtimeId, widget.path);
      while (!download.done) {
        if (!live()) return;
        setState(() => _download = download);
        download = await backend.continueDownload(widget.runtimeId, download);
      }
      if (!live()) return;
      setState(() {
        _download = download;
        _running = false;
      });
      final opened = await backend.openDownloaded(download.localPath);
      if (live() && !opened) {
        setState(() => _error = L10n.of(context).filesSystemOpenFailed);
      } else if (live()) {
        widget.onOpened?.call();
      }
    } catch (error) {
      if (live()) {
        setState(() {
          _running = false;
          _error = describeError(error);
        });
      }
    }
  }

  /// 只显示开头的正文上面那一行：左边说明（下载时是进度），右边一个文字按钮。
  Widget _banner(
    BuildContext context,
    L10n l10n,
    GalleyColors c,
    GalleyText t,
    FileDownload? download,
  ) {
    final running = _running && download != null;
    final note = running
        ? l10n.filesFetchProgress(
            formatBytes(download.fetched),
            formatBytes(download.size),
          )
        : _error ?? widget.title;
    final label = running
        ? MaterialLocalizations.of(context).cancelButtonLabel
        : download == null
        ? l10n.filesFetchFailed
        : download.done
        ? l10n.filesOpenDownloaded
        : l10n.filesFetchOpen(formatBytes(download.size));
    return Container(
      decoration: BoxDecoration(
        border: Border(bottom: BorderSide(color: c.hairline)),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        mainAxisSize: MainAxisSize.min,
        children: [
          Padding(
            padding: const EdgeInsets.only(left: Space.page, right: Space.xs),
            child: Row(
              children: [
                Expanded(
                  child: Text(
                    note,
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                    style: t.caption.copyWith(color: c.inkMuted),
                  ),
                ),
                TextButton(
                  // 还在问大小时按不了。
                  onPressed: running
                      ? _cancel
                      : download == null && _error == null
                      ? null
                      : _run,
                  child: Text(label),
                ),
              ],
            ),
          ),
          if (running)
            LinearProgressIndicator(
              value: download.progress,
              minHeight: Space.xxs,
            ),
        ],
      ),
    );
  }

  void _cancel() => setState(() {
    _runSeq++;
    _running = false;
  });

  @override
  Widget build(BuildContext context) {
    final l10n = L10n.of(context);
    final c = GalleyColors.of(context);
    final t = GalleyText.of(context);
    final download = _download;
    if (widget.layout == _NoteLayout.banner) {
      return _banner(context, l10n, c, t, download);
    }
    final Widget action;
    if (_running && download != null) {
      action = SizedBox(
        width: 240,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            LinearProgressIndicator(
              value: download.progress,
              minHeight: Space.xxs,
            ),
            const SizedBox(height: Space.sm),
            Text(
              l10n.filesFetchProgress(
                formatBytes(download.fetched),
                formatBytes(download.size),
              ),
              style: t.caption.copyWith(color: c.inkMuted),
            ),
            const SizedBox(height: Space.sm),
            GalleyButton.quiet(
              label: MaterialLocalizations.of(context).cancelButtonLabel,
              onPressed: _cancel,
            ),
          ],
        ),
      );
    } else if (_running || (download == null && _error == null)) {
      action = const CircularProgressIndicator.adaptive();
    } else {
      action = Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          GalleyButton.solid(
            label: download?.done ?? false
                ? l10n.filesOpenDownloaded
                : download == null
                ? l10n.filesFetchFailed
                : l10n.filesFetchOpen(formatBytes(download.size)),
            onPressed: _run,
          ),
          if (_error case final error?) ...[
            const SizedBox(height: Space.sm),
            Text(
              error,
              textAlign: TextAlign.center,
              style: t.caption.copyWith(color: c.inkMuted),
            ),
          ],
        ],
      );
    }
    if (widget.layout == _NoteLayout.sheet) {
      return Padding(
        padding: const EdgeInsets.fromLTRB(
          Space.page,
          0,
          Space.page,
          Space.xxl,
        ),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            Text(
              widget.title,
              textAlign: TextAlign.center,
              style: t.body.copyWith(color: c.ink),
            ),
            const SizedBox(height: Space.lg),
            action,
          ],
        ),
      );
    }
    return _CenteredNote(
      child: EmptyNote(
        icon: widget.icon,
        title: widget.title,
        body: widget.body,
        action: action,
      ),
    );
  }
}

enum _NoteLayout {
  /// 占满正文的说明（看不了的文件）。
  page,

  /// 一行条幅，放在只显示开头的正文上面。
  banner,

  /// 顶栏「用系统打开」弹出的底部面板：一打开就开始下。
  sheet,
}

/// 整页的说明放在正文正中，限宽让说明折成几行短句；屏幕矮（横屏、分屏）时能滚。
class _CenteredNote extends StatelessWidget {
  const _CenteredNote({required this.child});

  final Widget child;

  @override
  Widget build(BuildContext context) => Center(
    child: SingleChildScrollView(
      child: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 360),
        child: child,
      ),
    ),
  );
}

/// 「12.3 MB」。只给人看大概，不区分 MiB / MB。
String formatBytes(int bytes) {
  const units = ['B', 'KB', 'MB', 'GB'];
  var value = bytes.toDouble();
  var unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  return unit == 0 ? '$bytes B' : '${value.toStringAsFixed(1)} ${units[unit]}';
}

bool _markdown(String path) {
  final lower = path.toLowerCase();
  return lower.endsWith('.md') || lower.endsWith('.markdown');
}

/// 纯文字类文件：默认换行。
bool _prose(String path) {
  final lower = path.toLowerCase();
  return _markdown(path) || lower.endsWith('.txt') || lower.endsWith('.rst');
}
