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

/// 把一条纯真实文件路径转成可以交给内核的目标：只用在手里只有路径、没有行号和片段可拆
/// 的场合（改动详情里「打开文件」）。终端里带 `:行号`、`#L4` 的目标用 [terminalFileTarget]。
///
/// 内核把无协议头目标当 URI 目标：先在没解码的串上拆 `#` 片段和 `:行号`，再解开 `%XX`。
/// 整条路径按字面量编码（文件名里的 `%`、`#`、`:` 都编码），内核就拆不出片段和行号，
/// 解码一遍后正好还原成原路径。
String literalFileTarget(String path) => Uri.encodeComponent(path);

/// 把终端里点到的链接目标转成可以交给内核的目标。
///
/// 终端目标可能是 `path:行号` 或带 `#L4` 片段的文本，`#` 和 `:` 仍交给内核按 URI 规则拆；
/// 无协议头的目标里文件名本来就有的 `%` 转成 `%25`，免得被再解码一次。
///
/// `file://` 目标不能一律转义：它的 `%20` 是 URI 转义，内核解一遍才得到真实路径；再转义成
/// `%2520` 的话，内核解一遍后路径里留下的是字面的 `%20`，打不开，或者恰好有这个名字的
/// 文件时打开了错文件。
String terminalFileTarget(String target) {
  if (target.trim().toLowerCase().startsWith('file://')) return target;
  return target.replaceAll('%', '%25');
}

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
