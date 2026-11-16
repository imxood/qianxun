import { describe, expect, it } from 'vitest';
import {
  displayTitle,
  formatTags,
  insertText,
  isConflictBody,
  parseTags,
  prefixLines,
  wrapSelection,
} from './notes';

describe('parseTags / formatTags', () => {
  it('中西文逗号与空白都能分隔，去空去重保序', () => {
    expect(parseTags('甲, 乙，丙 甲')).toEqual(['甲', '乙', '丙']);
    expect(parseTags('  a,,b ，c  ')).toEqual(['a', 'b', 'c']);
    expect(parseTags('')).toEqual([]);
    expect(parseTags(' ， , ')).toEqual([]);
  });

  it('与输入框回填互逆', () => {
    expect(formatTags(['甲', '乙'])).toBe('甲, 乙');
    expect(parseTags(formatTags(['甲', '乙']))).toEqual(['甲', '乙']);
  });
});

describe('displayTitle', () => {
  it('空标题显示占位，非空去首尾空白', () => {
    expect(displayTitle('')).toBe('无标题');
    expect(displayTitle('   ')).toBe('无标题');
    expect(displayTitle(' 周会纪要 ')).toBe('周会纪要');
  });
});

describe('wrapSelection', () => {
  it('包裹选中文字并保持选中（可继续套格式）', () => {
    const r = wrapSelection('abc', 1, 2, '**', '**', '粗体');
    expect(r.text).toBe('a**b**c');
    expect(r.text.slice(r.selStart, r.selEnd)).toBe('b');
  });

  it('无选中时插入占位并选中它', () => {
    const r = wrapSelection('ab', 1, 1, '**', '**', '粗体');
    expect(r.text).toBe('a**粗体**b');
    expect(r.text.slice(r.selStart, r.selEnd)).toBe('粗体');
  });

  it('链接包裹', () => {
    const r = wrapSelection('看这里', 0, 3, '[', '](https://example.com)', '链接');
    expect(r.text).toBe('[看这里](https://example.com)');
  });
});

describe('prefixLines', () => {
  it('选区扩到整行加前缀', () => {
    const r = prefixLines('one\ntwo\nthree', 5, 6, '- ');
    expect(r.text).toBe('one\n- two\nthree');
    expect(r.text.slice(r.selStart, r.selEnd)).toBe('- two');
  });

  it('多行一起加', () => {
    const r = prefixLines('a\nb', 0, 3, '- ');
    expect(r.text).toBe('- a\n- b');
  });

  it('全部已有前缀时去除（toggle）', () => {
    const r = prefixLines('- a\n- b', 0, 7, '- ');
    expect(r.text).toBe('a\nb');
  });

  it('部分有前缀时补齐而不是去除', () => {
    const r = prefixLines('- a\nb', 0, 5, '- ');
    expect(r.text).toBe('- - a\n- b');
  });

  it('标题前缀作用于光标所在行', () => {
    const r = prefixLines('hello', 2, 2, '## ');
    expect(r.text).toBe('## hello');
  });

  it('文末无换行也能处理', () => {
    const r = prefixLines('x', 1, 1, '- ');
    expect(r.text).toBe('- x');
  });
});

describe('insertText', () => {
  it('光标处插入，光标落在插入内容后', () => {
    const r = insertText('ab', 1, '![图片](/console/api/blobs/x)');
    expect(r.text).toBe('a![图片](/console/api/blobs/x)b');
    expect(r.selStart).toBe(r.selEnd);
    expect(r.text.slice(0, r.selStart).endsWith(')')).toBe(true);
  });
});

describe('isConflictBody', () => {
  it('只认 error=conflict 的对象', () => {
    expect(isConflictBody({ error: 'conflict', current: null })).toBe(true);
    expect(isConflictBody({ error: '笔记不存在' })).toBe(false);
    expect(isConflictBody(null)).toBe(false);
    expect(isConflictBody('conflict')).toBe(false);
    expect(isConflictBody(undefined)).toBe(false);
  });
});
