import { describe, expect, it } from 'vitest';
import { bytesToBase64, countWords, cursorLabel, imageMime, isRelativeAsset } from './text';

describe('countWords', () => {
  it('CJK 每字计 1', () => {
    expect(countWords('你好世界')).toBe(4);
  });

  it('拉丁连续串计 1 词', () => {
    expect(countWords('hello world')).toBe(2);
    expect(countWords('abc123 def')).toBe(2);
  });

  it('中英混合', () => {
    expect(countWords('你好 hello 世界')).toBe(5);
  });

  it('空文本为 0', () => {
    expect(countWords('')).toBe(0);
  });
});

describe('cursorLabel', () => {
  it('行:列', () => {
    expect(cursorLabel(3, 7)).toBe('3:7');
  });
});

describe('bytesToBase64', () => {
  it('已知向量', () => {
    expect(bytesToBase64(new Uint8Array([1, 2, 3]))).toBe('AQID');
  });

  it('空字节', () => {
    expect(bytesToBase64(new Uint8Array([]))).toBe('');
  });

  it('跨分块大数组', () => {
    const bytes = new Uint8Array(0x8000 + 5).fill(65);
    expect(bytesToBase64(bytes)).toBe(btoa('A'.repeat(0x8000 + 5)));
  });
});

describe('imageMime', () => {
  it('常见扩展', () => {
    expect(imageMime('x.jpg')).toBe('image/jpeg');
    expect(imageMime('x.PNG')).toBe('image/png');
    expect(imageMime('x.svg')).toBe('image/svg+xml');
    expect(imageMime('x.webp')).toBe('image/webp');
  });

  it('未知/无扩展回退 png', () => {
    expect(imageMime('x.unknown')).toBe('image/png');
    expect(imageMime('noext')).toBe('image/png');
  });
});

describe('isRelativeAsset', () => {
  it('库内相对路径命中', () => {
    expect(isRelativeAsset('assets/x.png')).toBe(true);
    expect(isRelativeAsset('sub/x.png')).toBe(true);
  });

  it('外链/绝对/data 未命中', () => {
    expect(isRelativeAsset('http://a/b.png')).toBe(false);
    expect(isRelativeAsset('https://a/b.png')).toBe(false);
    expect(isRelativeAsset('data:image/png;base64,AA')).toBe(false);
    expect(isRelativeAsset('asset://localhost/x.png')).toBe(false);
    expect(isRelativeAsset('//cdn/x.png')).toBe(false);
    expect(isRelativeAsset('/abs/x.png')).toBe(false);
    expect(isRelativeAsset('')).toBe(false);
  });
});