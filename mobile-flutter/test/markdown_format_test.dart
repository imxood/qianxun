import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:qianxun_mobile/features/notes/application/markdown_format.dart';

/// markdown 轻量格式插入(纯函数):包裹/行前缀/链接。
TextEditingValue v(String text, {int? base, int? extent}) => TextEditingValue(
      text: text,
      selection: base == null
          ? const TextSelection.collapsed(offset: -1)
          : TextSelection(baseOffset: base, extentOffset: extent ?? base),
    );

void main() {
  group('MarkdownFormat.wrap', () {
    test('包裹选区,光标落选区末尾(标记内侧)', () {
      final r = MarkdownFormat.wrap(v('hello', base: 0, extent: 5), '**', '**');
      expect(r.text, '**hello**');
      expect(r.selection.start, 7);
      expect(r.composing, TextRange.empty);
    });
    test('选区在中间', () {
      final r = MarkdownFormat.wrap(v('a bc d', base: 2, extent: 4), '*', '*');
      expect(r.text, 'a *bc* d');
      expect(r.selection.start, 5);
    });
    test('无选区(光标)插入成对标记,光标落中间', () {
      final r = MarkdownFormat.wrap(v('ab', base: 1), '**', '**');
      expect(r.text, 'a****b');
      expect(r.selection.start, 3);
    });
    test('选区无效时按文末处理', () {
      final r = MarkdownFormat.wrap(v('ab'), '*', '*');
      expect(r.text, 'ab**');
      expect(r.selection.start, 3);
    });
    test('倒序选区(base>extent)按规范化区间包裹', () {
      final r = MarkdownFormat.wrap(v('hello', base: 5, extent: 0), '**', '**');
      expect(r.text, '**hello**');
    });
  });

  group('MarkdownFormat.linePrefix', () {
    test('单行加列表前缀', () {
      final r = MarkdownFormat.linePrefix(v('item', base: 2), '- ');
      expect(r.text, '- item');
      expect(r.selection.start, 6);
    });
    test('再按一次移除前缀(toggle)', () {
      final r = MarkdownFormat.linePrefix(v('- item', base: 3), '- ');
      expect(r.text, 'item');
    });
    test('多行选区逐行加前缀', () {
      final r =
          MarkdownFormat.linePrefix(v('a\nb\nc', base: 0, extent: 3), '- ');
      expect(r.text, '- a\n- b\nc');
    });
    test('多行全部已有前缀→全部移除', () {
      final r =
          MarkdownFormat.linePrefix(v('- a\n- b', base: 0, extent: 7), '- ');
      expect(r.text, 'a\nb');
    });
    test('标题前缀剥掉已有 # 级别', () {
      final r = MarkdownFormat.linePrefix(v('# 标题', base: 3), '## ',
          stripHashes: true);
      expect(r.text, '## 标题');
    });
    test('光标在行中只作用当前行', () {
      final r = MarkdownFormat.linePrefix(v('a\nb', base: 2), '- ');
      expect(r.text, 'a\n- b');
    });
    test('选区无效时作用最后一行', () {
      final r = MarkdownFormat.linePrefix(v('a\nb'), '- ');
      expect(r.text, 'a\n- b');
    });
  });

  group('MarkdownFormat.link', () {
    test('选区作为链接文字,光标落 url 括号内', () {
      final r = MarkdownFormat.link(v('see docs', base: 4, extent: 8));
      expect(r.text, 'see [docs]()');
      expect(r.selection.start, 10);
    });
    test('无选区插入空链接', () {
      final r = MarkdownFormat.link(v('x', base: 1));
      expect(r.text, 'x[]()');
      expect(r.selection.start, 3);
    });
  });
}