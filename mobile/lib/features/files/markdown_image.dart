/// Markdown 里的图片：网上的直接加载，其余当成对话所在那台机器上的文件，取到手机缓存后
/// 就地显示。显示不了的留下名字，点了进预览。
library;

import 'dart:async';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_svg/flutter_svg.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:markdown/markdown.dart' as md;

import '../../data/backend.dart';
import '../../data/stores.dart';
import '../../l10n/gen/l10n.dart';
import '../../theme/galley.dart';
import 'file_links.dart';
import 'file_preview_page.dart';

/// 没点就自动下载的上限，和运行时肯收的对话图片一样大。更大的点开再看。
const _autoLoadBytes = 20 * 1024 * 1024;

const _maxHeight = 480.0;

typedef _FileKey = (Backend, String runtimeId, String path);

/// 正在下的。同一个文件同时下两份会写到同一个 `.part` 里。
final _inflight = <_FileKey, Future<String?>>{};

/// 上次下到了哪。列表滚回来时先画它，免得高度塌掉再撑开；文件变没变照样会重新核对。
final _lastLocal = <_FileKey, String>{};

/// 下到手机上的路径；太大不自动下时是 null。
Future<String?> _fetch(_FileKey key) => _inflight[key] ??= () async {
  try {
    final (backend, runtimeId, path) = key;
    var download = await backend.beginDownload(runtimeId, path);
    if (!download.done && download.size > _autoLoadBytes) return null;
    while (!download.done) {
      download = await backend.continueDownload(runtimeId, download);
    }
    return _lastLocal[key] = download.localPath;
  } finally {
    unawaited(_inflight.remove(key));
  }
}();

/// 手机内核按对话所在那台机器的规则解析图片目标（`smelt_model::file_link`）。
/// 少打一条斜杠的 Windows 盘符 `file://E:/a.png` 在 Dart 的 [Uri] 里会变成主机 `e` 加
/// 空端口，冒号丢掉，和真正的单字符共享主机 `file://x/share/a.png` 分不出来，所以要在
/// 解析成 [Uri] 之前把盘符写法补成 `file:///E:/a.png`；内核两种都认。
class MarkdownImageSyntax extends md.ImageSyntax {
  @override
  md.Element createNode(
    String destination,
    String? title, {
    required List<md.Node> Function() getChildren,
  }) {
    final node = super.createNode(destination, title, getChildren: getChildren);
    final src = node.attributes['src'];
    if (src != null) node.attributes['src'] = _tripleSlashDrive(src);
    return node;
  }
}

final _shortDriveUri = RegExp(r'^file://([A-Za-z]):/', caseSensitive: false);

String _tripleSlashDrive(String src) {
  final m = _shortDriveUri.matchAsPrefix(src);
  return m == null ? src : 'file:///${src.substring(7)}';
}

class MarkdownImage extends StatelessWidget {
  const MarkdownImage({super.key, required this.uri, this.alt});

  final Uri uri;
  final String? alt;

  @override
  Widget build(BuildContext context) {
    final label = alt?.trim() ?? '';
    switch (uri.scheme) {
      case 'http' || 'https':
        return _Bounded(
          child: Image.network(
            uri.toString(),
            errorBuilder: (_, _, _) => _ImageName(
              name: label.isEmpty ? uri.toString() : label,
              onTap: () => openMarkdownLink(context, uri.toString()),
            ),
          ),
        );
      case 'data':
        final data = uri.data;
        if (data == null) return _ImageName(name: label);
        return _Bounded(
          child: Image.memory(
            data.contentAsBytes(),
            errorBuilder: (_, _, _) => _ImageName(name: label),
          ),
        );
    }
    // 目标原样交给内核解码：文件名里的 `%23`、`%3A` 得先拆完片段和行号再解。
    final target = uri.toString();
    final scope = FileLinkScope.maybeOf(context);
    final path = scope == null
        ? null
        : resolveScopedFile(context, target)?.path;
    if (scope == null || path == null) {
      return _ImageName(
        name: label.isEmpty ? _fileName(_displayTarget(target)) : label,
      );
    }
    return _RemoteImage(
      key: ValueKey((scope.runtimeId, path)),
      runtimeId: scope.runtimeId,
      path: path,
      name: label.isEmpty ? _fileName(path) : label,
    );
  }
}

/// 显示不了的图片留下的名字只是一眼看的：把 URI 目标里的 `%XX` 还原成人看的样子，
/// 解不出的原样留着。真正打开用的路径仍走未解码的目标。
String _displayTarget(String target) {
  try {
    return Uri.decodeComponent(target);
  } catch (_) {
    return target;
  }
}

String _fileName(String path) => path.split(RegExp(r'[/\\]')).last;

class _RemoteImage extends StatefulWidget {
  const _RemoteImage({
    super.key,
    required this.runtimeId,
    required this.path,
    required this.name,
  });

  final String runtimeId;
  final String path;
  final String name;

  @override
  State<_RemoteImage> createState() => _RemoteImageState();
}

class _RemoteImageState extends State<_RemoteImage> {
  bool _started = false;
  bool _loading = true;
  String? _local;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    if (_started) return;
    _started = true;
    // 图片没经过用户点击就会去取：在 Windows 上碰一下 `\\host\share` 就会带着登录凭据
    // 去连那台主机。
    final share = widget.path.startsWith(r'\\') || widget.path.startsWith('//');
    if (share || systemViewerFirst(widget.path)) {
      _loading = false;
      return;
    }
    final key = (AppScope.of(context).backend, widget.runtimeId, widget.path);
    final last = _lastLocal[key];
    if (last != null && File(last).existsSync()) _local = last;
    unawaited(_load(key));
  }

  Future<void> _load(_FileKey key) async {
    String? local;
    try {
      local = await _fetch(key);
    } catch (_) {
      // 断线时留着上次取到的；从没取到过就显示名字，点开的预览页会说明原因。
      local = _local;
    }
    if (!mounted) return;
    setState(() {
      _local = local;
      _loading = false;
    });
  }

  void _open() =>
      openFilePreview(context, runtimeId: widget.runtimeId, path: widget.path);

  @override
  Widget build(BuildContext context) {
    final local = _local;
    final failed = _ImageName(name: widget.name, onTap: _open);
    if (local == null) return _loading ? const _Placeholder() : failed;
    final Widget image;
    if (widget.path.toLowerCase().endsWith('.svg')) {
      image = SvgPicture.file(
        File(local),
        placeholderBuilder: (_) => const _Placeholder(),
        errorBuilder: (_, _, _) => failed,
      );
    } else {
      final media = MediaQuery.of(context);
      image = Image(
        // 只解码到屏幕宽：几千像素的原图一张就是上百 MB 内存。
        image: ResizeImage(
          FileImage(File(local)),
          width: (media.size.width * media.devicePixelRatio).round(),
          policy: ResizeImagePolicy.fit,
        ),
        gaplessPlayback: true,
        frameBuilder: (_, child, frame, sync) =>
            sync || frame != null ? child : const _Placeholder(),
        errorBuilder: (_, _, _) => failed,
      );
    }
    return Semantics(
      button: true,
      image: true,
      label: widget.name,
      hint: L10n.of(context).conversationImageOpen,
      child: GestureDetector(
        onTap: _open,
        child: _Bounded(child: image),
      ),
    );
  }
}

class _Bounded extends StatelessWidget {
  const _Bounded({required this.child});

  final Widget child;

  @override
  Widget build(BuildContext context) => ConstrainedBox(
    constraints: const BoxConstraints(maxHeight: _maxHeight),
    child: ClipRRect(
      borderRadius: const BorderRadius.all(Radii.control),
      child: child,
    ),
  );
}

class _Placeholder extends StatelessWidget {
  const _Placeholder();

  @override
  Widget build(BuildContext context) {
    final c = GalleyColors.of(context);
    return Container(
      width: 160,
      height: 120,
      decoration: BoxDecoration(
        color: c.control,
        borderRadius: const BorderRadius.all(Radii.control),
      ),
      child: Icon(LucideIcons.image, size: Strokes.icon, color: c.inkFaint),
    );
  }
}

/// 显示不了的图片：图标加名字，有地方可去时能点。
class _ImageName extends StatelessWidget {
  const _ImageName({required this.name, this.onTap});

  final String name;
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) {
    final c = GalleyColors.of(context);
    final t = GalleyText.of(context);
    final color = onTap == null ? c.inkMuted : c.link;
    return GestureDetector(
      behavior: HitTestBehavior.opaque,
      onTap: onTap,
      child: ConstrainedBox(
        constraints: BoxConstraints(minHeight: onTap == null ? 0 : Space.touch),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            Icon(LucideIcons.imageOff, size: Strokes.iconSmall, color: color),
            const SizedBox(width: Space.xs),
            Flexible(
              child: Text(name, style: t.body.copyWith(color: color)),
            ),
          ],
        ),
      ),
    );
  }
}
