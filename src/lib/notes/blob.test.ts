import { describe, expect, it } from 'vitest';
import { blobRef, blobSha, extractBlobRefs, imageMimeFromBytes, isBlobRef } from './blob';

const SHA = 'a'.repeat(64);
const SHA2 = 'b'.repeat(64);

describe('blob 引用', () => {
  it('合法引用识别与 sha 提取（大小写归一）', () => {
    expect(isBlobRef(blobRef(SHA))).toBe(true);
    expect(blobSha(`qx-blob:${'A'.repeat(64)}`)).toBe(SHA);
    expect(blobSha(blobRef(SHA))).toBe(SHA);
  });

  it('非法引用拒绝', () => {
    expect(isBlobRef('assets/a.png')).toBe(false);
    expect(isBlobRef('https://x/a.png')).toBe(false);
    expect(isBlobRef('qx-blob:abc')).toBe(false);
    expect(isBlobRef(`qx-blob:${'c'.repeat(65)}`)).toBe(false);
    expect(isBlobRef(`qx-blob:${'z'.repeat(64)}`)).toBe(false);
  });

  it('正文提取：去重保序 + 边界（第 65 字符 hex 不认）', () => {
    const body = `![x](qx-blob:${SHA}) 文本 qx-blob:${SHA2} 再来 qx-blob:${SHA}\nqx-blob:${'d'.repeat(65)}`;
    expect(extractBlobRefs(body)).toEqual([SHA, SHA2]);
    expect(extractBlobRefs('没有引用')).toEqual([]);
  });
});

describe('imageMimeFromBytes', () => {
  it('魔数识别 png/jpeg/gif/webp', () => {
    expect(imageMimeFromBytes(Uint8Array.from([0x89, 0x50, 0x4e, 0x47]))).toBe('image/png');
    expect(imageMimeFromBytes(Uint8Array.from([0xff, 0xd8, 0xff]))).toBe('image/jpeg');
    expect(imageMimeFromBytes(Uint8Array.from([0x47, 0x49, 0x46, 0x38]))).toBe('image/gif');
    const webp = Uint8Array.from([0x52, 0x49, 0x46, 0x46, 0, 0, 0, 0, 0x57, 0x45, 0x42, 0x50]);
    expect(imageMimeFromBytes(webp)).toBe('image/webp');
  });
  it('未知回退二进制流', () => {
    expect(imageMimeFromBytes(Uint8Array.from([0x3c, 0x73, 0x76, 0x67]))).toBe(
      'application/octet-stream',
    );
  });
});