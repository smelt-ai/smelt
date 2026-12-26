/// 正文里不带标记的网址到哪里为止。终端和对话正文共用。
library;

/// 网址和文件路径遇到这些字符一定结束，和桌面 `links.rs` 的 `FULLWIDTH_STOPS` 同一份。
final fullwidthStops = '、。｡､，．：；！？‘’“”〈〉《》「」『』【】〔〕（）［］｛｝｢｣｀～…'.runes.toSet();

final _trailing = ".,;:!?'".runes.toSet();

final _blocked = '<>"`|^{}'.runes.toSet();

/// 中日韩文字和全角字符从这里开始。
const _firstCjk = 0x2e80;

/// [text] 里从 [start] 起的网址到哪个码点为止（不含），[host] 是域名的起点。
///
/// 中文句子里网址后面不加空格，不断开会把后半句算进去：全角标点一律断开，汉字只在路径
/// 开始之前断开（`/wiki/中文` 是网址的一部分）。右括号只有在网址里有对应的左括号时才算
/// 网址的一部分。
int bareUrlEnd(List<int> text, int start, int host) {
  var parens = 0;
  var brackets = 0;
  var inPath = false;
  var end = host;
  scan:
  while (end < text.length) {
    switch (text[end]) {
      case 0x2f: // /
        inPath = true;
      case 0x28: // (
        parens++;
      case 0x5b: // [
        brackets++;
      case 0x29: // )
        if (parens == 0) break scan;
        parens--;
      case 0x5d: // ]
        if (brackets == 0) break scan;
        brackets--;
      case final c
          when c <= 0x20 ||
              c == 0x7f ||
              _blocked.contains(c) ||
              fullwidthStops.contains(c) ||
              (!inPath && c >= _firstCjk):
        break scan;
    }
    end++;
  }
  while (end > start && _trailing.contains(text[end - 1])) {
    end--;
  }
  return end;
}
