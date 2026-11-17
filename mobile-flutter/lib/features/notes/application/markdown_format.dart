import 'package:flutter/services.dart';

import 'blob_refs.dart';

/// markdown 轻量格式插入(纯函数,可单测)。
///
/// 不接管键盘:只改 [TextEditingValue],输入法仍是手机默认键盘。
/// 所有操作都清空 composing 区(避免输入法组合态与插入的语法打架)。
abstract final class MarkdownFormat {
  /// 包裹选区(加粗 `**`、斜体 `*` 等)。无选区/选区无效时在光标处
  /// 插入成对标记,光标落中间,便于直接输入内容。
  static TextEditingValue wrap(
    TextEditingValue value,
    String left,
    String right,
  ) {
    final text = value.text;
    final start =
        value.selection.isValid ? value.selection.start : text.length;
    final end = value.selection.isValid ? value.selection.end : text.length;
    final selected = text.substring(start, end);
    final newText =
        text.substring(0, start) + left + selected + right + text.substring(end);
    return TextEditingValue(
      text: newText,
      selection: TextSelection.collapsed(
          offset: start + left.length + selected.length),
      composing: TextRange.empty,
    );
  }

  /// 行前缀切换(标题/列表):作用于选区覆盖的每一行。
  /// 每行都已有该前缀→移除(toggle off);否则逐行加上。
  /// [stripHashes]=true 时先剥掉已有的 `#` 标题前缀(标题级别互切)。
  /// 操作后光标落到首行末尾。
  static TextEditingValue linePrefix(
    TextEditingValue value,
    String prefix, {
    bool stripHashes = false,
  }) {
    final text = value.text;
    final start =
        value.selection.isValid ? value.selection.start : text.length;
    final end = value.selection.isValid ? value.selection.end : text.length;
    final lineStart = start == 0 ? 0 : text.lastIndexOf('\n', start - 1) + 1;
    var lineEnd = text.indexOf('\n', end);
    if (lineEnd == -1) lineEnd = text.length;
    final lines = text.substring(lineStart, lineEnd).split('\n');
    final allHave = lines.every((l) => l.startsWith(prefix));
    final newLines = [
      for (final l in lines)
        if (allHave)
          l.substring(prefix.length)
        else
          prefix +
              (stripHashes
                  ? l.replaceFirst(RegExp(r'^#{1,6}\s*'), '')
                  : l),
    ];
    final newBlock = newLines.join('\n');
    final newText =
        text.substring(0, lineStart) + newBlock + text.substring(lineEnd);
    return TextEditingValue(
      text: newText,
      selection: TextSelection.collapsed(offset: lineStart + newLines.first.length),
      composing: TextRange.empty,
    );
  }

  /// 链接:选区作为链接文字,光标落到 url 括号内;无选区插入空链接。
  static TextEditingValue link(TextEditingValue value) {
    final text = value.text;
    final start =
        value.selection.isValid ? value.selection.start : text.length;
    final end = value.selection.isValid ? value.selection.end : text.length;
    final selected = text.substring(start, end);
    final newText = '${text.substring(0, start)}[$selected]()${text.substring(end)}';
    return TextEditingValue(
      text: newText,
      selection:
          TextSelection.collapsed(offset: start + 1 + selected.length + 1),
      composing: TextRange.empty,
    );
  }

  /// 图片引用(B4):光标处插入独立一行的 `![](qx-blob:<sha>)`,
  /// 前后按需补换行,光标落到插入块之后。
  static TextEditingValue image(TextEditingValue value, String sha256) {
    final text = value.text;
    final start =
        value.selection.isValid ? value.selection.start : text.length;
    final end = value.selection.isValid ? value.selection.end : text.length;
    final before = text.substring(0, start);
    final after = text.substring(end);
    final lead = before.isEmpty || before.endsWith('\n') ? '' : '\n';
    final tail = after.startsWith('\n') || after.isEmpty ? '' : '\n';
    final block = '$lead${blobImageMarkdown(sha256)}\n$tail';
    final newText = before + block + after;
    return TextEditingValue(
      text: newText,
      selection: TextSelection.collapsed(offset: before.length + block.length),
      composing: TextRange.empty,
    );
  }
}