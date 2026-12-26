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

/// 带协议头的目标。`a.md:10` 冒号后面是行号，不算。
final _scheme = RegExp(r'^[a-zA-Z][\w+.-]+:(?!\d+(?::\d+)?(?:#|$))');

/// OSC 8 的目标指向文件：`file://`，或没有协议头的路径。Claude Code 渲染
/// `[说明](docs/a.md)` 时屏幕上只有「说明」，目标照原文放在 OSC 8 里。
bool _isOscFile(String uri) => _isFileUri(uri) || !_scheme.hasMatch(uri);

final _pathStops = {...'"\'`<>|{}'.runes, ...fullwidthStops};
final _pathEnd = RegExp(r'[.,;:!?]+$');
final _windowsDrive = RegExp(r'^[a-zA-Z]:[/\\]');
final _lineEnd = RegExp(r':\d+(?::\d+)?$');
final _pathLike = RegExp(r'[/\\]|\.\p{L}', unicode: true);
final _letter = RegExp(r'\p{L}', unicode: true);

/// 逻辑行超过这么多格就不找路径：压成一行的产物里没有要点的文件，扫一遍却很贵。
const _maxPathLineCells = 4000;

/// `grep -n` 把命中的正文直接接在行号后面：`src/main.rs:42:fn main() {`。
final _grepPrefix = RegExp(
  r'^((?:[a-zA-Z]:[/\\])?[^:]+:\d+(?::\d+(?=:|$))?)(?::|$)',
);

final _diffHeader = RegExp(r'^\s*(?:diff --git |--- |\+\+\+ |Binary files )');

/// git 加的前缀：默认 `a/` `b/`，`diff.mnemonicPrefix` 用 `c/` `i/` `o/` `w/`。
final _diffPrefix = RegExp(r'^[abciow]/');

/// [raw] 可能是文件路径就返回要交给解析器的文本。只排除明显不是的；`and/or` 这样的也算
/// 候选，是不是真有这个文件由会话那台机器说了算。
String? terminalFileCandidate(String raw) {
  final text = raw.trim().replaceFirst(_pathEnd, '');
  if (_isFileUri(text)) return text;
  final cps = text.runes.toList();
  if (cps.isEmpty || _pathSpan(cps, 0) != (0, cps.length)) return null;
  if (text.startsWith('-') || text.endsWith('/')) return null;

  final path = text.split('#').first.replaceFirst(_lineEnd, '');
  final rest = _windowsDrive.hasMatch(path) ? path.substring(2) : path;
  if (rest.contains(':') ||
      !_letter.hasMatch(rest) ||
      !_pathLike.hasMatch(rest)) {
    return null;
  }
  return text;
}

/// [at] 所在的路径 token，`[start, end)`；落在边界上返回 null。
///
/// 括号默认是边界（`Read(src/a.rs)`、`src/a.ts(10,5)`），只有占着一段路径开头的成对
/// 括号才是目录名（`app/[id]/page.tsx`）。
(int, int)? _pathSpan(List<int> cps, int at) {
  if (_isPathStop(cps[at])) return null;
  var first = at;
  var last = at + 1;
  while (first > 0 && !_isPathStop(cps[first - 1])) {
    first--;
  }
  while (last < cps.length && !_isPathStop(cps[last])) {
    last++;
  }

  var start = first;
  var i = first;
  while (i < last) {
    if (!_isBracket(cps[i])) {
      i++;
      continue;
    }
    final close = _closingBracket(cps, i, last);
    final opensSegment =
        close != null &&
        (i > start
            ? _isSeparator(cps[i - 1])
            : close + 1 < last && _isSeparator(cps[close + 1]));
    if (opensSegment) {
      i = close + 1;
      continue;
    }
    if (at == i) return null;
    if (at < i) break;
    i++;
    start = i;
  }
  // 紧跟在右括号后面的是半截路径，`/page.tsx` 会被当成根目录下的文件。
  if (start > 0 && const {0x29, 0x5d, 0x7d}.contains(cps[start - 1])) {
    return null;
  }
  return (start, i);
}

bool _isPathStop(int cp) =>
    cp <= 0x20 ||
    cp == 0x7f ||
    cp == 0xa0 ||
    cp == 0x3000 ||
    _pathStops.contains(cp);

bool _isSeparator(int cp) => cp == 0x2f || cp == 0x5c;

bool _isBracket(int cp) => cp == 0x28 || cp == 0x29 || cp == 0x5b || cp == 0x5d;

int? _closingBracket(List<int> cps, int open, int end) {
  final close = switch (cps[open]) {
    0x28 => 0x29,
    0x5b => 0x5d,
    _ => null,
  };
  if (close == null) return null;
  var depth = 0;
  for (var i = open; i < end; i++) {
    if (cps[i] == cps[open]) depth++;
    if (cps[i] == close && --depth == 0) return i;
  }
  return null;
}

class TerminalLinkHit {
  const TerminalLinkHit({
    required this.targets,
    required this.start,
    required this.end,
  });

  /// 按可能性从高到低。网址只有一个；文件路径还没核实，存在的那个才算数。
  final List<String> targets;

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

  /// 选区落在哪条文件链接里。长按选词会在括号处断开，只看选中的文字会得到半截路径。
  List<String>? fileTargetsIn(Terminal terminal, BufferRange selection) {
    final range = selection.normalized;
    final hit = hitAt(terminal, range.begin);
    if (hit == null || range.end.isAfter(hit.end)) return null;
    return openableHttpUrl(hit.targets.first) == null ? hit.targets : null;
  }

  /// [first] 到 [last] 行（含）里所有待核实的文件目标。
  Set<String> fileTargetsInRows(Terminal terminal, int first, int last) {
    _pruneDetached();
    final targets = <String>{
      for (final link in _links)
        if (_isOscFile(link.uri) &&
            _onBuffer(terminal, link.start) &&
            _onBuffer(terminal, link.end) &&
            link.start.offset.y <= last &&
            link.end.offset.y >= first)
          link.uri,
    };
    final buffer = terminal.buffer;
    var row = first;
    while (row <= last && row < buffer.lines.length) {
      final lineEnd = _wrappedEnd(buffer, row);
      for (final hit in _fileHits(
        buffer,
        _wrappedStart(buffer, row),
        lineEnd,
      )) {
        targets.addAll(hit.targets);
      }
      row = lineEnd + 1;
    }
    return targets;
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
  if (_isOscFile(uri)) {
    return TerminalLinkHit(targets: [uri], start: start, end: end);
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
  return TerminalLinkHit(targets: [url], start: start, end: end);
}

TerminalLinkHit? _visibleLinkAtCell(Terminal terminal, CellOffset cell) {
  final buffer = terminal.buffer;
  if (cell.y < 0 || cell.y >= buffer.lines.length) return null;

  final first = _wrappedStart(buffer, cell.y);
  final last = _wrappedEnd(buffer, cell.y);
  final glyphs = _glyphsIn(buffer, first, last);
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
  for (final hit in _fileHits(buffer, first, last)) {
    if (_contains(cell, hit.start, hit.end)) return hit;
  }
  return null;
}

/// 一条逻辑行（[first] 到 [last] 行）里像文件路径的文字。
Iterable<TerminalLinkHit> _fileHits(Buffer buffer, int first, int last) sync* {
  if ((last - first + 1) * buffer.viewWidth > _maxPathLineCells) return;
  final glyphs = _glyphsIn(buffer, first, last);
  final cps = [for (final glyph in glyphs) glyph.cp];
  final inDiffHeader = _diffHeader.hasMatch(String.fromCharCodes(cps));
  var i = 0;
  while (i < cps.length) {
    final span = _pathSpan(cps, i);
    if (span == null) {
      i++;
      continue;
    }
    final (start, stop) = span;
    i = stop;
    var text = String.fromCharCodes(cps, start, stop);
    text = text.replaceFirst(_pathEnd, '');
    text = _grepPrefix.firstMatch(text)?[1] ?? text;
    final target = terminalFileCandidate(text);
    if (target == null) continue;
    yield _linkHit(
      [
        if (inDiffHeader && _diffPrefix.hasMatch(target)) target.substring(2),
        target,
      ],
      glyphs[start],
      glyphs[start + text.runes.length - 1],
    );
  }
}

/// 光标跳过、没写过的格子算空格，否则 Tab 或定位隔开的两段文字会连成一段。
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
      // 宽字符写在最后一列时，它的占位格落在下一行开头。
      final wideTail =
          codePoint == 0 &&
          col == 0 &&
          row > first &&
          buffer.lines[row - 1].getWidth(buffer.viewWidth - 1) == 2;
      if (!wideTail) {
        glyphs.add(
          _Glyph(row, col, col + span, codePoint == 0 ? 0x20 : codePoint),
        );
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
  return url == null ? null : _linkHit([url], glyphs[start], glyphs[end - 1]);
}

TerminalLinkHit _linkHit(List<String> targets, _Glyph first, _Glyph last) =>
    TerminalLinkHit(
      targets: targets,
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
