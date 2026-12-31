import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:smelt_mobile/features/terminal/terminal_file_links.dart';

class _PendingQuery {
  _PendingQuery(this.paths, this.snapshot);

  final List<String> paths;
  final List<String> snapshot;
  final completer = Completer<List<String>>();
}

class _ControlledExisting {
  final queries = <_PendingQuery>[];
  final existing = <String>{};

  Future<List<String>> call(List<String> paths) {
    final query = _PendingQuery(
      List<String>.unmodifiable(paths),
      List<String>.unmodifiable(existing),
    );
    queries.add(query);
    return query.completer.future;
  }

  void respond(int index) {
    final query = queries[index];
    query.completer.complete(
      query.paths.where(query.snapshot.contains).toList(),
    );
  }

  void throwError(int index) {
    queries[index].completer.completeError(StateError('offline'));
  }
}

void main() {
  const path = '/Users/demo/code/smelt/src/main.rs';
  const other = '/Users/demo/code/smelt/src/other.rs';

  test('核实请求在路上时文件被删，补问后不再认作文件', () async {
    var exists = true;
    var delay = Duration.zero;
    final links = TerminalFileLinks((paths) async {
      final found = exists ? paths.toList() : <String>[];
      await Future<void>.delayed(delay);
      return found;
    });

    expect(await links.check([path]), isTrue);
    expect(links.isFile(path), isTrue);

    delay = const Duration(milliseconds: 80);
    final a = links.check([path]);
    await Future<void>.delayed(const Duration(milliseconds: 20));
    exists = false;
    final b = links.check([path]);

    // 补查在后台：两个 check 都只等自己那批（a 那批的旧答复还是「在」）。
    expect(await Future.wait([a, b]), [isFalse, isFalse]);
    expect(links.isFile(path), isTrue);

    await Future<void>.delayed(const Duration(milliseconds: 200));
    expect(links.isFile(path), isFalse);

    exists = true;
    delay = Duration.zero;
    links.forgetMissing(path);
    expect(await links.check([path]), isTrue);
    expect(links.isFile(path), isTrue);
  });

  test('在路上的路径与新路径一起再查时，在路上的路径由在途批次补问', () async {
    final backend = _ControlledExisting();
    backend.existing.add(path);
    final links = TerminalFileLinks(backend.call);

    final setup = links.check([path]);
    backend.respond(0);
    expect(await setup, isTrue);
    expect(links.isFile(path), isTrue);

    final first = links.check([path]);
    backend.existing.add(other);
    final second = links.check([path, other]);

    backend.existing.remove(path);
    backend.respond(2);
    expect(await second, isTrue);
    expect(links.isFile(other), isTrue);

    // first 那批的旧答复还说着「在」；它一返回，在途期间被问过的 path 由后台补查。
    backend.respond(1);
    expect(await first, isFalse);
    expect(links.isFile(path), isTrue);
    expect(backend.queries, hasLength(4));
    expect(backend.queries.last.paths, [path]);

    backend.respond(3);
    await Future<void>.delayed(Duration.zero);
    expect(links.isFile(path), isFalse);
    expect(links.isFile(other), isTrue);
  });

  test('持续输出时 check 只等自己那批，补查在后台接着排', () async {
    final backend = _ControlledExisting();
    backend.existing.add(path);
    final links = TerminalFileLinks(backend.call);

    var firstDone = false;
    final first = links.check([path]).whenComplete(() => firstDone = true);
    for (var i = 0; i < 3; i++) {
      links.check([path]);
    }

    // 文件删了，旧答复还说着「在」。
    backend.existing.remove(path);
    backend.respond(0);
    await Future<void>.delayed(Duration.zero);

    expect(firstDone, isTrue, reason: '第一个 check 不该等后台补查');
    expect(await first, isTrue);
    expect(links.isFile(path), isTrue);
    expect(backend.queries, hasLength(2));

    // 补查在途时输出还在继续：再排下一轮。
    links.check([path]);
    backend.respond(1);
    await Future<void>.delayed(Duration.zero);
    expect(backend.queries, hasLength(3));

    backend.respond(2);
    await Future<void>.delayed(Duration.zero);
    expect(links.isFile(path), isFalse);
  });

  test('在途期间被问过的路径，本批答复不存在也照样补查', () async {
    final backend = _ControlledExisting();
    final links = TerminalFileLinks(backend.call);

    final first = links.check([path]);
    links.check([path]);
    // 文件在途期间建好了，本批的旧答复还是「没有」。
    backend.existing.add(path);
    backend.respond(0);

    expect(await first, isFalse);
    expect(links.isFile(path), isFalse);
    expect(backend.queries, hasLength(2));

    backend.respond(1);
    await Future<void>.delayed(Duration.zero);
    expect(links.isFile(path), isTrue);
  });

  test('核实抛错时不改记录、不反复重试，恢复后还能再查', () async {
    final backend = _ControlledExisting();
    backend.existing.add(path);
    final links = TerminalFileLinks(backend.call);

    final initial = links.check([path]);
    backend.respond(0);
    expect(await initial, isTrue);
    expect(links.isFile(path), isTrue);

    final a = links.check([path]);
    final b = links.check([path]);
    backend.throwError(1);

    expect(await a, isFalse);
    expect(await b, isFalse);
    expect(links.isFile(path), isTrue);

    backend.existing.remove(path);
    final c = links.check([path]);
    expect(backend.queries, hasLength(3));
    backend.respond(2);

    expect(await c, isTrue);
    expect(links.isFile(path), isFalse);
  });
}
