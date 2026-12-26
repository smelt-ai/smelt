import 'package:flutter/foundation.dart';
import 'package:xterm/xterm.dart';

import 'bare_url.dart';

/// 长按选词用。xterm 默认把 `.:/-` 都当成分隔符，`https://example.com/a`
/// 只能选中中间一段，复制出来不是链接。CLI 里这些字符属于同一个 token。
final Set<int> cliWordSeparators = {0, ...' \t"\'`()[]{}<>|*+\\,;'.codeUnits};

/// 复制到剪贴板的纯文本。有选区时原样返回（用户选了什么就复制什么）；
/// 没选区时复制整段回滚，并丢掉末尾空白行。
String terminalClipboardText(Terminal terminal, BufferRange? selection) {
  final text = terminal.buffer.getText(selection);
  return selection == null ? text.trimRight() : text;
}

/// 只允许 HTTP(S) 交给手机浏览器。文件由会话所在的机器读取。
String? openableHttpUrl(String raw) {
  final text = raw.trim();
  final lower = text.toLowerCase();
  if (!lower.startsWith('http://') && !lower.startsWith('https://')) {
    return null;
  }
  if (text.contains(RegExp(r'\s'))) return null;
  final uri = Uri.tryParse(text);
  if (uri == null || uri.host.isEmpty) return null;
  final scheme = uri.scheme.toLowerCase();
  if (scheme != 'http' && scheme != 'https') return null;
  return text;
}

bool _isFileUri(String text) => text.toLowerCase().startsWith('file://');

final _pathBoundary = RegExp(r'''[\s"'\x60()\[\]{}<>|，。；！？、：“”‘’「」《》]''');
final _pathEnd = RegExp(r'[.,;:!?]+$');
final _windowsDrive = RegExp(r'^[a-zA-Z]:[/\\]');
final _fileName = RegExp(r'^[^./\\:][^/\\:]*\.[a-zA-Z][a-zA-Z0-9_+-]*$');
final _lineEnd = RegExp(r':\d+(?::\d+)?$');

/// 终端的裸文本需要像路径才交给文件解析器，否则普通词也会被补成相对路径。
String? terminalFileTarget(String raw) {
  final text = raw.trim().replaceFirst(_pathEnd, '');
  if (_isFileUri(text)) return text;
  if (_pathBoundary.hasMatch(text) || text.startsWith('-')) return null;
  final path = text.split('#').first.replaceFirst(_lineEnd, '');
  if (_windowsDrive.hasMatch(path)) return text;
  if (path.contains(':') || path.startsWith('~') || path.endsWith('/')) {
    return null;
  }
  if (path.contains('/') || path.contains('\\') || _fileName.hasMatch(path)) {
    return text;
  }
  return null;
}

class TerminalLinkHit {
  const TerminalLinkHit({
    required this.target,
    required this.start,
    required this.end,
  });

  final String target;

  /// 含。
  final CellOffset start;

  /// 不含。跟 xterm 选区的 extent 同一约定，可以直接拿去 `setSelection`。
  final CellOffset end;
}

/// 终端里可点的链接。
///
/// 两路来源，和桌面终端一致：先看 OSC 8（可见文字往往只是标题，真正的 URL
/// 在协议里），没有再按可见文本扫网址和文件路径。软换行会先拼回一整行再扫。
class TerminalLinkIndex {
  final List<_OscLink> _links = [];
  _PendingOsc? _pending;

  @visibleForTesting
  int get trackedLinkCount => _links.length;

  void clear() {
    for (final link in _links) {
      link.dispose();
    }
    _links.clear();
    _pending?.dispose();
    _pending = null;
  }

  /// `OSC 8 ; params ; URI ST`。空 URI 结束当前链接；新的非空 URI 先结束上一条。
  void onOsc(Terminal terminal, String code, List<String> args) {
    if (code != '8') return;
    // 只在点击时清理的话，持续输出超链接（`ls --hyperlink`）会让列表一直涨。
    // 滚出回滚上限的行会把锚点解除挂载，这里顺手收掉。
    _pruneDetached();
    final uri = args.length >= 2 ? args.sublist(1).join(';') : '';
    _end(terminal);
    if (uri.isEmpty) return;
    _pending = _PendingOsc(uri, terminal.buffer.createAnchorFromCursor());
  }

  String? targetAt(Terminal terminal, CellOffset cell) =>
      hitAt(terminal, cell)?.target;

  TerminalLinkHit? hitAt(Terminal terminal, CellOffset cell) {
    _pruneDetached();
    for (final link in _links.reversed) {
      if (!_onBuffer(terminal, link.start) || !_onBuffer(terminal, link.end)) {
        continue;
      }
      final start = link.start.offset;
      final end = link.end.offset;
      if (!_contains(cell, start, end)) continue;
      final hit = _oscHit(terminal, link.uri, start, end, cell);
      if (hit != null) return hit;
    }

    final pending = _pending;
    if (pending != null && _onBuffer(terminal, pending.start)) {
      final end = CellOffset(
        terminal.buffer.cursorX,
        terminal.buffer.absoluteCursorY,
      );
      if (_contains(cell, pending.start.offset, end)) {
        final hit = _oscHit(
          terminal,
          pending.uri,
          pending.start.offset,
          end,
          cell,
        );
        if (hit != null) return hit;
      }
    }

    return _visibleLinkAtCell(terminal, cell);
  }

  void _end(Terminal terminal) {
    final pending = _pending;
    _pending = null;
    if (pending == null) return;
    final end = terminal.buffer.createAnchorFromCursor();
    if (!_onBuffer(terminal, pending.start) ||
        !_onBuffer(terminal, end) ||
        !end.offset.isAfter(pending.start.offset)) {
      pending.dispose();
      end.dispose();
      return;
    }
    _links.add(_OscLink(pending.uri, pending.start, end));
  }

  void _pruneDetached() {
    _links.removeWhere((link) {
      final dead = !link.start.attached || !link.end.attached;
      if (dead) link.dispose();
      return dead;
    });
    if (_pending != null && !_pending!.start.attached) {
      _pending!.dispose();
      _pending = null;
    }
  }

  bool _onBuffer(Terminal terminal, CellAnchor anchor) {
    if (!anchor.attached) return false;
    final lines = terminal.buffer.lines;
    final y = anchor.y;
    if (y < 0 || y >= lines.length) return false;
    return identical(anchor.line, lines[y]);
  }
}

class _PendingOsc {
  _PendingOsc(this.uri, this.start);

  final String uri;
  final CellAnchor start;

  void dispose() => start.dispose();
}

class _OscLink {
  _OscLink(this.uri, this.start, this.end);

  final String uri;
  final CellAnchor start;
  final CellAnchor end;

  void dispose() {
    start.dispose();
    end.dispose();
  }
}

/// 程序把正文里的裸网址标成 OSC 8 时，结尾是它猜的：Claude Code 会把紧跟着的「。」
/// 乃至后半句一起标进去。可见文字就是地址本身、又夹着非 ASCII 字符的，按 [bareUrlEnd]
/// 重定结尾；带标题的链接由程序明确给出范围，不动。
TerminalLinkHit? _oscHit(
  Terminal terminal,
  String uri,
  CellOffset start,
  CellOffset end,
  CellOffset cell,
) {
  if (_isFileUri(uri)) {
    return TerminalLinkHit(target: uri, start: start, end: end);
  }
  final url = openableHttpUrl(uri);
  if (url == null) return null;
  if (url.runes.any((c) => c > 0x7f)) {
    final glyphs = _glyphsIn(terminal.buffer, start.y, end.y)
        .where(
          (glyph) =>
              glyph.cp != 0x20 &&
              _contains(CellOffset(glyph.startCol, glyph.row), start, end),
        )
        .toList();
    if (String.fromCharCodes(glyphs.map((glyph) => glyph.cp)) == url) {
      return _urlHit(glyphs, 0, _urlEnd(glyphs, 0)!, cell);
    }
  }
  return TerminalLinkHit(target: url, start: start, end: end);
}

TerminalLinkHit? _visibleLinkAtCell(Terminal terminal, CellOffset cell) {
  final buffer = terminal.buffer;
  if (cell.y < 0 || cell.y >= buffer.lines.length) return null;

  final glyphs = _glyphsIn(
    buffer,
    _wrappedStart(buffer, cell.y),
    _wrappedEnd(buffer, cell.y),
  );
  var i = 0;
  while (i < glyphs.length) {
    final end = _urlEnd(glyphs, i);
    if (end == null) {
      i++;
      continue;
    }
    final hit = end - i >= 10 ? _urlHit(glyphs, i, end, cell) : null;
    if (hit != null) return hit;
    i = end;
  }
  final clicked = glyphs.indexWhere((glyph) => glyph.covers(cell));
  if (clicked < 0 || _isPathBoundary(glyphs[clicked])) return null;
  var start = clicked;
  var end = clicked + 1;
  while (start > 0 && !_isPathBoundary(glyphs[start - 1])) {
    start--;
  }
  while (end < glyphs.length && !_isPathBoundary(glyphs[end])) {
    end++;
  }
  while (end > start &&
      _pathEnd.hasMatch(String.fromCharCode(glyphs[end - 1].cp))) {
    end--;
  }
  if (clicked >= end) return null;
  final target = terminalFileTarget(
    String.fromCharCodes(glyphs.getRange(start, end).map((glyph) => glyph.cp)),
  );
  return target == null
      ? null
      : _linkHit(target, glyphs[start], glyphs[end - 1]);
}

bool _isPathBoundary(_Glyph glyph) =>
    _pathBoundary.hasMatch(String.fromCharCode(glyph.cp));

List<_Glyph> _glyphsIn(Buffer buffer, int first, int last) {
  final glyphs = <_Glyph>[];
  for (var row = first; row <= last; row++) {
    final line = buffer.lines[row];
    final limit = line.length < buffer.viewWidth
        ? line.length
        : buffer.viewWidth;
    var col = 0;
    while (col < limit) {
      final codePoint = line.getCodePoint(col);
      var span = line.getWidth(col);
      if (span <= 0) span = 1;
      if (col + span > limit) span = limit - col;
      if (codePoint != 0) {
        glyphs.add(_Glyph(row, col, col + span, codePoint));
      }
      col += span;
    }
  }
  return glyphs;
}

/// 从 [start] 起的网址到哪一格为止（不含）；那里不是网址返回 null。
int? _urlEnd(List<_Glyph> glyphs, int start) {
  for (final scheme in const ['https://', 'http://']) {
    if (_startsScheme(glyphs, start, scheme)) {
      return bareUrlEnd(
        [for (final glyph in glyphs) glyph.cp],
        start,
        start + scheme.length,
      );
    }
  }
  return null;
}

TerminalLinkHit? _urlHit(
  List<_Glyph> glyphs,
  int start,
  int end,
  CellOffset cell,
) {
  final range = glyphs.getRange(start, end);
  if (!range.any((glyph) => glyph.covers(cell))) return null;
  final url = openableHttpUrl(
    String.fromCharCodes(range.map((glyph) => glyph.cp)),
  );
  return url == null ? null : _linkHit(url, glyphs[start], glyphs[end - 1]);
}

TerminalLinkHit _linkHit(String target, _Glyph first, _Glyph last) =>
    TerminalLinkHit(
      target: target,
      start: CellOffset(first.startCol, first.row),
      end: CellOffset(last.endCol, last.row),
    );

bool _startsScheme(List<_Glyph> glyphs, int index, String scheme) {
  if (index + scheme.length > glyphs.length) return false;
  for (var i = 0; i < scheme.length; i++) {
    final codePoint = glyphs[index + i].cp;
    final folded = codePoint >= 0x41 && codePoint <= 0x5a
        ? codePoint + 0x20
        : codePoint;
    if (folded != scheme.codeUnitAt(i)) return false;
  }
  return true;
}

int _wrappedStart(Buffer buffer, int row) {
  var first = row;
  while (first > 0 && buffer.lines[first].isWrapped) {
    first--;
  }
  return first;
}

int _wrappedEnd(Buffer buffer, int row) {
  var last = row;
  while (last + 1 < buffer.lines.length && buffer.lines[last + 1].isWrapped) {
    last++;
  }
  return last;
}

bool _contains(CellOffset cell, CellOffset start, CellOffset end) {
  if (!end.isAfter(start)) return false;
  if (cell.y < start.y || cell.y > end.y) return false;
  if (start.y == end.y) {
    return cell.x >= start.x && cell.x < end.x;
  }
  if (cell.y == start.y) return cell.x >= start.x;
  if (cell.y == end.y) return cell.x < end.x;
  return true;
}

class _Glyph {
  const _Glyph(this.row, this.startCol, this.endCol, this.cp);

  final int row;
  final int startCol;
  final int endCol;
  final int cp;

  bool covers(CellOffset cell) =>
      row == cell.y && cell.x >= startCol && cell.x < endCol;
}
