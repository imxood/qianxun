import { describe, expect, it } from 'vitest';
import {
  applyAction,
  continueList,
  imageMarkdown,
  indentLines,
  insertCodeBlock,
  insertLink,
  setHeading,
  toggleBullet,
  toggleOrdered,
  toggleQuote,
  toggleTask,
  wrapSelection,
} from './markdownCommands';

describe('wrapSelection', () => {
  it('空选区插入标记对并把光标置中', () => {
    const edit = wrapSelection('abc', 1, 1, '**');
    expect(edit).toEqual({ from: 1, to: 1, insert: '****', selFrom: 3, selTo: 3 });
  });

  it('包裹选区并保留选中文字', () => {
    const edit = wrapSelection('abc', 0, 3, '**');
    expect(edit.insert).toBe('**abc**');
    expect(edit.selFrom).toBe(2);
    expect(edit.selTo).toBe(5);
  });

  it('选区自身已包裹则解包', () => {
    const edit = wrapSelection('**abc**', 0, 7, '**');
    expect(edit.insert).toBe('abc');
    expect(edit.from).toBe(0);
    expect(edit.to).toBe(7);
  });

  it('选区两侧外侧已包裹则连同外侧解包', () => {
    const edit = wrapSelection('**abc**', 2, 5, '**');
    expect(edit).toEqual({ from: 0, to: 7, insert: 'abc', selFrom: 0, selTo: 3 });
  });
});

describe('行级开关', () => {
  it('引用加与撤', () => {
    expect(toggleQuote('a\nb', 0, 3).insert).toBe('> a\n> b');
    expect(toggleQuote('> a\n> b', 0, 7).insert).toBe('a\nb');
  });

  it('无序列表加与撤', () => {
    expect(toggleBullet('a\nb', 0, 3).insert).toBe('- a\n- b');
    expect(toggleBullet('- a\n- b', 0, 7).insert).toBe('a\nb');
  });

  it('有序列表逐行编号', () => {
    expect(toggleOrdered('a\nb\nc', 0, 5).insert).toBe('1. a\n2. b\n3. c');
    expect(toggleOrdered('1. a\n2. b', 0, 9).insert).toBe('a\nb');
  });

  it('任务列表加与撤', () => {
    expect(toggleTask('a', 0, 1).insert).toBe('- [ ] a');
    expect(toggleTask('- [x] a', 0, 7).insert).toBe('a');
  });

  it('保留缩进', () => {
    expect(toggleBullet('  a', 0, 3).insert).toBe('  - a');
  });

  it('标题设定与同级取消', () => {
    expect(setHeading('a', 0, 1, 2).insert).toBe('## a');
    expect(setHeading('# a', 0, 3, 2).insert).toBe('## a');
    expect(setHeading('## a', 0, 4, 2).insert).toBe('a');
  });
});

describe('indentLines', () => {
  it('Tab 加两空格，Shift+Tab 减两空格', () => {
    expect(indentLines('a\nb', 0, 3, 1).insert).toBe('  a\n  b');
    expect(indentLines('  a\n  b', 0, 7, -1).insert).toBe('a\nb');
  });

  it('反缩进兼容单空格与 Tab', () => {
    expect(indentLines(' a', 0, 2, -1).insert).toBe('a');
    expect(indentLines('\ta', 0, 2, -1).insert).toBe('a');
  });
});

describe('insertLink / insertCodeBlock', () => {
  it('链接选区作文字，光标落 url', () => {
    const edit = insertLink('abc', 0, 3);
    expect(edit.insert).toBe('[abc](url)');
    expect(edit.selFrom).toBe(6);
    expect(edit.selTo).toBe(9);
  });

  it('空选区链接用占位文字', () => {
    expect(insertLink('', 0, 0).insert).toBe('[链接](url)');
  });

  it('代码块围栏包裹，光标落块内', () => {
    const edit = insertCodeBlock('x', 0, 1);
    expect(edit.insert).toBe('```\nx\n```');
    expect(edit.selFrom).toBe(4);
    expect(edit.selTo).toBe(5);
  });
});

describe('continueList', () => {
  it('无序项续行补 -', () => {
    const edit = continueList('- item', 6);
    expect(edit).toEqual({ from: 6, to: 6, insert: '\n- ', selFrom: 9, selTo: 9 });
  });

  it('有序项续行编号递增', () => {
    expect(continueList('1. item', 7)?.insert).toBe('\n2. ');
    expect(continueList('9. item', 7)?.insert).toBe('\n10. ');
  });

  it('任务项续行重置勾选', () => {
    expect(continueList('- [x] done', 10)?.insert).toBe('\n- [ ] ');
  });

  it('保留缩进', () => {
    expect(continueList('  - nested', 10)?.insert).toBe('\n  - ');
  });

  it('空项回车退出列表并反缩进', () => {
    const edit = continueList('  - ', 4);
    expect(edit).toEqual({ from: 0, to: 4, insert: '', selFrom: 0, selTo: 0 });
  });

  it('非列表行返回 null', () => {
    expect(continueList('plain text', 5)).toBeNull();
  });
});

describe('applyAction / imageMarkdown', () => {
  it('派发到对应变换', () => {
    expect(applyAction('abc', 0, 3, { kind: 'bold' })?.insert).toBe('**abc**');
    expect(applyAction('a', 0, 1, { kind: 'heading', level: 1 })?.insert).toBe('# a');
    expect(applyAction('a', 0, 1, { kind: 'quote' })?.insert).toBe('> a');
    expect(applyAction('abc', 0, 3, { kind: 'link' })?.insert).toBe('[abc](url)');
  });

  it('图片片段', () => {
    expect(imageMarkdown('assets/x.png')).toBe('![](assets/x.png)');
    expect(imageMarkdown('assets/x.png', '截图')).toBe('![截图](assets/x.png)');
  });
});