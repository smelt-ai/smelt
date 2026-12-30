/// 终端里提到的路径在会话那台机器上是不是文件。
///
/// 点按要当场决定归链接还是归 TUI，等不了一次网络往返，所以文字一显示出来就先查好，
/// 点的时候只看这里记下的结果。
library;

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
  Future<bool> check(Iterable<String> paths) async {
    final now = DateTime.now();
    final toCheck = <String>{};
    for (final path in paths) {
      if (_asking.contains(path)) {
        _reask.add(path);
      } else if (!_recentlyMissing(path, now)) {
        toCheck.add(path);
      }
    }

    var changed = false;
    var batch = toCheck;
    while (batch.isNotEmpty) {
      _asking.addAll(batch);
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
        return changed;
      } finally {
        _asking.removeAll(batch);
      }

      // 在途期间又收到的核实要求，可能知道比本轮结果更新的事实，补查一轮再返回。
      final reask = batch.intersection(_reask);
      _reask.removeAll(reask);
      batch = reask;
    }
    return changed;
  }

  bool _recentlyMissing(String path, DateTime now) {
    final checked = _missing[path];
    return checked != null && now.difference(checked) < _recheckMissing;
  }
}
