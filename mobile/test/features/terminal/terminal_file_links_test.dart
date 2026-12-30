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
  bool autoRespond = false;

  Future<List<String>> call(List<String> paths) {
    final query = _PendingQuery(
      List<String>.unmodifiable(paths),
      List<String>.unmodifiable(existing),
    );
    queries.add(query);
    if (autoRespond) respond(queries.length - 1);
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

    final results = await Future.wait([a, b]);
    expect(results, [isTrue, isFalse]);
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

    backend.autoRespond = true;
    backend.respond(1);
    expect(await first, isTrue);
    expect(links.isFile(path), isFalse);
    expect(links.isFile(other), isTrue);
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
