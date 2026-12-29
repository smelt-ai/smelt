/// 对话和 Markdown 预览里的文件链接：点了在 App 里打开预览，不交给系统浏览器。
///
/// 链接是不是文件、绝对路径和行号怎么算，由内核按桌面同一套规则解析
/// （`smelt_model::file_link`）。这里只决定解析的基准：哪台机器、相对哪个目录。
library;

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:url_launcher/url_launcher.dart';

import '../../data/models.dart';
import '../../data/stores.dart';
import 'file_preview_page.dart';

/// 往下给 Markdown 的链接解析基准。没有它的地方，链接照旧交给系统打开。
class FileLinkScope extends InheritedWidget {
  const FileLinkScope({
    super.key,
    required this.runtimeId,
    required this.cwd,
    required super.child,
  });

  final String runtimeId;

  /// 相对路径按它补全；null 时只认绝对路径。
  final String? cwd;

  static FileLinkScope? maybeOf(BuildContext context) =>
      context.dependOnInheritedWidgetOfExactType<FileLinkScope>();

  @override
  bool updateShouldNotify(FileLinkScope old) =>
      old.runtimeId != runtimeId || old.cwd != cwd;
}

/// `target` 指向那台机器上的哪个文件；不是文件、或外面没有 [FileLinkScope] 返回 null。
FileLinkTarget? resolveScopedFile(BuildContext context, String target) {
  final scope = FileLinkScope.maybeOf(context);
  if (scope == null) return null;
  return AppScope.of(
    context,
  ).backend.resolveFileLink(scope.runtimeId, cwd: scope.cwd, target: target);
}

/// 把真实文件路径转成可以交给内核的目标。
///
/// 内核把无协议头目标当 URI 目标：先在没解码的串上拆 `#` 片段和 `:行号`，再解开 `%XX`。
/// 真实路径里本来就有的 `%` 要先转成 `%25`，解码一遍后才还原成原路径。
String literalFileTarget(String path) => path.replaceAll('%', '%25');

/// `target` 是那台机器上的文件就推一页预览，返回 true。
bool openFileLink(BuildContext context, String target) {
  final link = resolveScopedFile(context, target);
  if (link == null) return false;
  openFilePreview(
    context,
    runtimeId: FileLinkScope.maybeOf(context)!.runtimeId,
    path: link.path,
    line: link.line,
  );
  return true;
}

/// Markdown 链接被点了：是那台机器上的文件就在 App 里预览，否则交给系统。
///
/// href 原样交给内核：它先在没解码的字符串上拆 `#` 片段和 `:行号` 再解码路径，这里提前
/// 解码会把文件名里的 `%23`、`%3A` 拆成片段和行号。
void openMarkdownLink(BuildContext context, String? href) {
  if (href == null || openFileLink(context, href)) return;
  final uri = Uri.tryParse(href);
  if (uri != null) {
    unawaited(launchUrl(uri, mode: LaunchMode.externalApplication));
  }
}
