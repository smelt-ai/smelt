import 'package:flutter_test/flutter_test.dart';
import 'package:smelt_mobile/utils/terminal_links.dart';
import 'package:xterm/xterm.dart';

void main() {
  test(
    'visible http(s) links are hittable and trailing punctuation is not',
    () {
      final terminal = _terminal();
      terminal.write('see https://example.com/notes. and http://a.b/x,');

      expect(
        _index(terminal).targetAt(terminal, const CellOffset(4, 0)),
        'https://example.com/notes',
      );
      expect(
        _index(terminal).targetAt(terminal, const CellOffset(0, 0)),
        isNull,
      );
      expect(
        _index(terminal).targetAt(
          terminal,
          const CellOffset('see https://example.com/notes. and '.length, 0),
        ),
        'http://a.b/x',
      );
    },
  );

  test('a link split by soft wrap is still the full url', () {
    final terminal = _terminal(cols: 10);
    terminal.write('https://example.com/a');
    final index = _index(terminal);

    expect(
      index.targetAt(terminal, const CellOffset(0, 0)),
      'https://example.com/a',
    );
    expect(
      index.targetAt(terminal, const CellOffset(0, 1)),
      'https://example.com/a',
    );
    expect(
      terminalClipboardText(terminal, null),
      contains('https://example.com/a'),
    );
  });

  test('wide characters before a url do not shift the hit', () {
    final terminal = _terminal();
    terminal.write('中文 https://example.com/a');
    final index = _index(terminal);

    expect(index.targetAt(terminal, const CellOffset(0, 0)), isNull);
    final line = terminal.buffer.lines[0];
    var col = 0;
    while (col < terminal.viewWidth &&
        line.getCodePoint(col) != 'h'.codeUnitAt(0)) {
      var span = line.getWidth(col);
      if (span <= 0) span = 1;
      col += span;
    }
    expect(col, greaterThan(2));
    expect(
      index.targetAt(terminal, CellOffset(col, 0)),
      'https://example.com/a',
    );
  });

  test('osc 8 opens the hidden uri, not the visible label', () {
    final index = TerminalLinkIndex();
    final terminal = _terminal(index: index);
    terminal.write('\x1b]8;;https://example.com/docs\x07docs\x1b]8;;\x07 tail');

    expect(
      index.targetAt(terminal, const CellOffset(0, 0)),
      'https://example.com/docs',
    );
    expect(
      index.targetAt(terminal, const CellOffset(3, 0)),
      'https://example.com/docs',
    );
    expect(index.targetAt(terminal, const CellOffset(5, 0)), isNull);
  });

  test('a url ends where the sentence resumes', () {
    for (final (line, expected) in [
      (
        '请看 https://a.b/c，然后（见 https://a.b/d）。',
        ['https://a.b/c', 'https://a.b/d'],
      ),
      ('「https://a.b/c」！', ['https://a.b/c']),
      ('(https://a.b/c)后面', ['https://a.b/c']),
      ('(https://a.b/Foo_(bar)).', ['https://a.b/Foo_(bar)']),
      ('https://a.b/wiki/中文 x', ['https://a.b/wiki/中文']),
      ('打开https://a.b看看', ['https://a.b']),
    ]) {
      final terminal = _terminal();
      terminal.write(line);
      expect(_targets(_index(terminal), terminal), expected, reason: line);
    }
  });

  test('an autolinked osc 8 stops at fullwidth punctuation', () {
    final index = TerminalLinkIndex();
    final terminal = _terminal(index: index);
    const uri = 'https://a.b/c，或https://a.b/d。';
    terminal.write('\x1b]8;;$uri\x07$uri\x1b]8;;\x07');

    expect(_targets(index, terminal), ['https://a.b/c', 'https://a.b/d']);
  });

  test('a titled osc 8 keeps fullwidth punctuation in its uri', () {
    final index = TerminalLinkIndex();
    final terminal = _terminal(index: index);
    const uri = 'https://a.b/wiki/你好，李焕英';
    terminal.write('\x1b]8;;$uri\x07电影条目\x1b]8;;\x07');

    expect(_targets(index, terminal), [uri]);
  });

  test('osc 8 file links preserve the hidden target and encoded path', () {
    final index = TerminalLinkIndex();
    final terminal = _terminal(index: index);
    const target = 'file:///tmp/my%20report.md#L3';
    terminal.write('\x1b]8;;$target\x07report\x1b]8;;\x07');

    expect(index.targetAt(terminal, const CellOffset(0, 0)), target);
  });

  test('osc 8 carries markdown link targets as written', () {
    // Claude Code 渲染 `[说明](docs/a.md)` 时只显示「说明」，目标原样放进 OSC 8。
    for (final target in [
      'docs/a.md',
      'docs/a.md#L10',
      'a.md:10',
      '../my docs/a.md',
      '/tmp/a.md',
      r'C:\work\a.md',
    ]) {
      final index = TerminalLinkIndex();
      final terminal = _terminal(index: index);
      terminal.write('\x1b]8;id=1;$target\x07说明\x1b]8;;\x07');

      expect(
        index.targetAt(terminal, const CellOffset(0, 0)),
        target,
        reason: target,
      );
      expect(index.fileTargetsInRows(terminal, 0, 0), {target});
    }
  });

  test('osc 8 with an unsupported scheme is not opened', () {
    final index = TerminalLinkIndex();
    final terminal = _terminal(index: index);
    for (final uri in ['javascript:foo', 'mailto:a@b.c', 'vscode://file/a']) {
      terminal.write('\r\x1b]8;;$uri\x07label\x1b]8;;\x07');
      expect(index.targetAt(terminal, const CellOffset(0, 0)), isNull);
      expect(index.fileTargetsInRows(terminal, 0, 0), isEmpty);
    }
  });

  test('a wrapped Windows path includes its line and column suffix', () {
    final terminal = _terminal(cols: 12);
    const path = r'C:\work\src\main.rs:42:5';
    terminal.write('($path),');
    final index = _index(terminal);

    expect(index.targetAt(terminal, const CellOffset(1, 0)), path);
    expect(index.targetAt(terminal, const CellOffset(0, 1)), path);
    expect(index.targetAt(terminal, const CellOffset(0, 0)), isNull);
    expect(index.targetAt(terminal, const CellOffset(1, 2)), isNull);
  });

  test('text that cannot be a path is not a candidate', () {
    for (final line in [
      '10/20',
      '1.2.3',
      '12:30',
      'word',
      'host:8080',
      '--flag=a/b.rs',
      'src/',
      'image:a/b',
    ]) {
      final terminal = _terminal();
      terminal.write(line);
      expect(_targets(_index(terminal), terminal), isEmpty, reason: line);
    }
  });

  test('file paths are found in the shapes tools print them', () {
    for (final (line, expected) in [
      ('README.md package.json', ['README.md', 'package.json']),
      ('/etc/hosts src/Makefile:3', ['/etc/hosts', 'src/Makefile:3']),
      ('./a.b/notes.txt, /etc/app/.env', ['./a.b/notes.txt', '/etc/app/.env']),
      ('Read(src/main.rs)', ['src/main.rs']),
      ('[docs](docs/a.md)', ['docs/a.md']),
      ('src/a.ts(10,5): error', ['src/a.ts']),
      ('app/[id]/page.tsx', ['app/[id]/page.tsx']),
      (
        '(app/(shop)/[[...slug]]/cart.tsx:3)',
        ['app/(shop)/[[...slug]]/cart.tsx:3'],
      ),
      ('[id]/page.tsx', ['[id]/page.tsx']),
      ('src/main.rs（入口）', ['src/main.rs']),
      ('【src/main.rs】…', ['src/main.rs']),
      ('src/main.rs:42:fn main() {', ['src/main.rs:42']),
      ('src/main.rs:42:5:let x', ['src/main.rs:42:5']),
      (r'C:\work\main.rs:42:fn', [r'C:\work\main.rs:42']),
    ]) {
      final terminal = _terminal();
      terminal.write(line);
      expect(_targets(_index(terminal), terminal), expected, reason: line);
    }
  });

  test('git diff headers try the path without the a/ b/ prefix first', () {
    for (final (line, column, expected) in [
      ('+++ b/src/main.rs', 6, ['src/main.rs', 'b/src/main.rs']),
      ('--- a/src/main.rs', 6, ['src/main.rs', 'a/src/main.rs']),
      ('diff --git a/a.rs b/b.rs', 20, ['b.rs', 'b/b.rs']),
      ('see b/src/main.rs', 6, ['b/src/main.rs']),
    ]) {
      final terminal = _terminal();
      terminal.write(line);
      expect(
        _index(terminal).hitAt(terminal, CellOffset(column, 0))?.targets,
        expected,
        reason: line,
      );
    }
  });

  test('visible rows yield every file target and no urls', () {
    final index = TerminalLinkIndex();
    final terminal = _terminal(cols: 20, index: index);
    terminal.write(
      'above.rs\r\n'
      'src/a/very/long/path.rs:7 https://a.b/c.rs\r\n'
      '\x1b]8;;file:///tmp/r.md\x07report\x1b]8;;\x07\r\n'
      'below.rs',
    );

    // 第 2 行是折行的后半截，整条路径照样认得出。
    expect(index.fileTargetsInRows(terminal, 2, 4), {
      'src/a/very/long/path.rs:7',
      'file:///tmp/r.md',
    });
  });

  test('cells skipped by a tab or cursor movement separate links', () {
    for (final (line, expected) in [
      ('main.rs\tlib.rs', ['main.rs', 'lib.rs']),
      ('src/a.rs\x1b[1;20Hsrc/b.rs', ['src/a.rs', 'src/b.rs']),
      ('https://a.b/c\tnext', ['https://a.b/c']),
    ]) {
      final terminal = _terminal();
      terminal.write(line);
      expect(_targets(_index(terminal), terminal), expected, reason: line);
    }
  });

  test('a wide character wrapped at the edge does not split a path', () {
    for (final cols in [8, 9]) {
      final terminal = _terminal(cols: cols);
      terminal.write('docs/中文说明/a.md');
      final index = _index(terminal);
      expect(
        index.targetAt(terminal, const CellOffset(0, 0)),
        'docs/中文说明/a.md',
        reason: '$cols',
      );
    }
  });

  test('a new snapshot drops links from the previous buffer', () {
    final index = TerminalLinkIndex();
    final first = _terminal(index: index);
    first.write('\x1b]8;;https://example.com/old\x07old\x1b]8;;\x07');
    expect(index.targetAt(first, const CellOffset(0, 0)), isNotNull);

    index.clear();
    final second = _terminal(index: index);
    second.write('plain');
    expect(index.targetAt(second, const CellOffset(0, 0)), isNull);
  });

  test('links scrolled out of the scrollback are released on new output', () {
    final index = TerminalLinkIndex();
    late final Terminal terminal;
    terminal = Terminal(
      maxLines: 30,
      onPrivateOSC: (code, args) => index.onOsc(terminal, code, args),
    );
    terminal.resize(40, 5);
    terminal.write('\x1b]8;;https://example.com/old\x07old\x1b]8;;\x07\r\n');
    expect(index.trackedLinkCount, 1);

    terminal.write(List.generate(80, (i) => 'line-$i\r\n').join());
    terminal.write('\x1b]8;;https://example.com/new\x07new\x1b]8;;\x07');
    expect(index.trackedLinkCount, 1);
  });

  test('long press word boundary keeps a url intact', () {
    final terminal = Terminal(wordSeparators: cliWordSeparators);
    terminal.resize(80, 5);
    terminal.write('https://example.com/a');

    final boundary = terminal.buffer.getWordBoundary(const CellOffset(8, 0));
    expect(boundary, isNotNull);
    expect(terminal.buffer.getText(boundary), 'https://example.com/a');
  });

  test('copy without a selection trims trailing blank lines', () {
    final terminal = _terminal();
    terminal.write('hello\r\n');

    final text = terminalClipboardText(terminal, null);
    expect(text, 'hello');
    expect(text, isNot(endsWith('\n')));
  });
}

Terminal _terminal({int cols = 80, TerminalLinkIndex? index}) {
  late final Terminal terminal;
  terminal = Terminal(
    onPrivateOSC: index == null
        ? null
        : (code, args) => index.onOsc(terminal, code, args),
  );
  terminal.resize(cols, 8);
  return terminal;
}

TerminalLinkIndex _index(Terminal terminal) {
  final index = TerminalLinkIndex();
  // 已经写进缓冲的文本没有 OSC 事件可回放；可见链接不依赖它。
  return index;
}

/// 逐格点过第一行，依次命中的链接目标。
List<String> _targets(TerminalLinkIndex index, Terminal terminal) {
  final hits = <int, String>{};
  for (var x = 0; x < terminal.viewWidth; x++) {
    final hit = index.hitAt(terminal, CellOffset(x, 0));
    if (hit != null) hits[hit.start.x] = hit.targets.first;
  }
  return hits.values.toList();
}

extension on TerminalLinkIndex {
  String? targetAt(Terminal terminal, CellOffset cell) =>
      hitAt(terminal, cell)?.targets.first;
}
