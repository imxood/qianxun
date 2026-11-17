import { describe, expect, it } from 'vitest';
import {
  blobRef,
  buildFolderTree,
  displayTitle,
  formatTags,
  insertText,
  isConflictBody,
  moveFolder,
  normalizeFolder,
  parseTags,
  prefixLines,
  resolveBlobRefs,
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

describe('normalizeFolder', () => {
  it('去首尾空白与斜杠，折叠重复分隔', () => {
    expect(normalizeFolder(' /工作//项目/ ')).toBe('工作/项目');
    expect(normalizeFolder('工作/ 项目 ')).toBe('工作/项目');
    expect(normalizeFolder('///')).toBe('');
    expect(normalizeFolder('')).toBe('');
  });
});

describe('buildFolderTree', () => {
  it('按路径分层，补齐中间层，同级排序去重', () => {
    const tree = buildFolderTree(['工作/项目B', '生活', '工作/项目A', '工作', '工作/项目A']);
    expect(tree.map((n) => n.path)).toEqual(['工作', '生活']);
    const work = tree[0]!;
    expect(work.children.map((n) => n.path)).toEqual(['工作/项目A', '工作/项目B']);
    expect(work.children[0]?.children).toEqual([]);
  });

  it('空与根路径不入树', () => {
    expect(buildFolderTree(['', '  ', '/'])).toEqual([]);
  });
});

describe('moveFolder', () => {
  it('本文件夹与子文件夹换前缀', () => {
    expect(moveFolder('工作', '工作', '归档')).toBe('归档');
    expect(moveFolder('工作/项目', '工作', '归档')).toBe('归档/项目');
    expect(moveFolder('工作/项目/子', '工作', '归档')).toBe('归档/项目/子');
  });

  it('移到根（to 为空）', () => {
    expect(moveFolder('工作/项目', '工作', '')).toBe('项目');
    expect(moveFolder('工作', '工作', '')).toBe('');
  });

  it('无关路径原样；同前缀不同名不误伤', () => {
    expect(moveFolder('生活', '工作', '归档')).toBe('生活');
    expect(moveFolder('工作站', '工作', '归档')).toBe('工作站');
  });

  it('输入先归一', () => {
    expect(moveFolder('/工作/项目/', '/工作/', '/归档/')).toBe('归档/项目');
  });
});

describe('blobRef / resolveBlobRefs', () => {
  const sha = 'a'.repeat(64);

  it('存储口径 qx-blob:<sha256>', () => {
    expect(blobRef(sha)).toBe(`qx-blob:${sha}`);
  });

  it('预览前解析为 console blob URL，不改存储正文', () => {
    const body = `![图片](${blobRef(sha)})`;
    expect(resolveBlobRefs(body)).toBe(`![图片](/console/api/blobs/${sha})`);
    expect(body).toContain('qx-blob:');
  });

  it('非法引用原样保留（大写/短哈希/非 hex）', () => {
    expect(resolveBlobRefs(`qx-blob:${'A'.repeat(64)}`)).toBe(`qx-blob:${'A'.repeat(64)}`);
    expect(resolveBlobRefs('qx-blob:abc')).toBe('qx-blob:abc');
    expect(resolveBlobRefs('qx-blob:')).toBe('qx-blob:');
  });

  it('既有 http/站内 URL 不受影响', () => {
    const body = '![图](/console/api/blobs/x) ![外](https://example.com/a.png)';
    expect(resolveBlobRefs(body)).toBe(body);
  });
});
