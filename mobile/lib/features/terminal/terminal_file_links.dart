/// 终端里提到的路径在会话那台机器上是不是文件。
///
/// 点按要当场决定归链接还是归 TUI，等不了一次网络往返，所以文字一显示出来就先查好，
/// 点的时候只看这里记下的结果。
library;

import 'dart:async';

class TerminalFileLinks {
  TerminalFileLinks(this._existing);

  /// 给一批绝对路径，返回其中是文件的。没问到就抛错。
  final Future<List<String>> Function(List<String> paths) _existing;

  /// 不存在的隔这么久可以再问：agent 常常先说要建哪个文件，再去建它。
  static const _recheckMissing = Duration(seconds: 10);
  static const _maxRemembered = 4096;

  final _files = <String>{};
  final _missing = <String, DateTime>{};
  final _asking = <String>{};
  final _reask = <String>{};

  bool isFile(String path) => _files.contains(path);

  /// 用户点了它却没认出来，下次 [check] 重新问。
  void forgetMissing(String path) => _missing.remove(path);

  /// 重新核实传入的路径（最近核实过不存在的除外）；文件核实结果有变化时返回 true。
  ///
  /// 只等自己这一批。输出不停、网络又慢时，在途期间又来问的路径一轮接一轮，
  /// 等它们全查完调用方就永远拿不到结果，所以补查放到后台。
  Future<bool> check(Iterable<String> paths) => _check(paths, force: false);

  Future<bool> _check(Iterable<String> paths, {required bool force}) async {
    final now = DateTime.now();
    final batch = <String>{};
    for (final path in paths) {
      if (_asking.contains(path)) {
        _reask.add(path);
      } else if (force || !_recentlyMissing(path, now)) {
        batch.add(path);
      }
    }
    if (batch.isEmpty) return false;

    _asking.addAll(batch);
    var changed = false;
    try {
      final found = (await _existing(batch.toList())).toSet();
      if (_files.length + _missing.length > _maxRemembered) {
        _files.clear();
        _missing.clear();
      }
      for (final path in found) {
        if (_files.add(path)) changed = true;
        _missing.remove(path);
      }
      final checked = DateTime.now();
      for (final path in batch.difference(found)) {
        if (_files.remove(path)) changed = true;
        _missing[path] = checked;
      }
    } catch (_) {
      // 没问到不等于不存在，什么都不记，下次有输出或滚动时再问。
      _reask.removeAll(batch);
      return false;
    } finally {
      _asking.removeAll(batch);
    }

    // 在途期间又收到的核实要求，可能知道比本批结果更新的事实：后台补查，不回头等。
    // 冷却挡不住它：调用方在途期间又明确问了一次。
    final reask = batch.intersection(_reask);
    if (reask.isNotEmpty) {
      _reask.removeAll(reask);
      unawaited(_check(reask, force: true));
    }
    return changed;
  }

  bool _recentlyMissing(String path, DateTime now) {
    final checked = _missing[path];
    return checked != null && now.difference(checked) < _recheckMissing;
  }
}
