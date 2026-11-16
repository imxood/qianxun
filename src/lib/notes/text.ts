/** 笔记域纯工具：字数统计 / 光标标签 / 图片字节转 data URL（无 DOM 依赖，可单测）。 */

/** 字数：CJK 每字计 1，拉丁字母数字连续串计 1 词。 */
export function countWords(text: string): number {
  const cjk = (text.match(/[\u4e00-\u9fff\u3400-\u4dbf]/g) ?? []).length;
  const latin = (text.match(/[A-Za-z0-9]+/g) ?? []).length;
  return cjk + latin;
}

/** 状态条光标位置标签。 */
export function cursorLabel(line: number, col: number): string {
  return `${line}:${col}`;
}

/** 字节 → base64（分块避免 String.fromCharCode 参数上限）。 */
export function bytesToBase64(bytes: Uint8Array): string {
  let binary = '';
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return btoa(binary);
}

/** 资源路径 → MIME（预览 data URL 用）；未知扩展回退 png。 */
export function imageMime(path: string): string {
  const ext = (path.split('.').pop() ?? '').toLowerCase();
  const map: Record<string, string> = {
    png: 'png',
    jpg: 'jpeg',
    jpeg: 'jpeg',
    gif: 'gif',
    webp: 'webp',
    svg: 'svg+xml',
    bmp: 'bmp',
    avif: 'avif',
  };
  return `image/${map[ext] ?? 'png'}`;
}

/** 是否为库内相对资源路径（需经 IPC 取字节转 data URL）；绝对/外链/data 等未命中。 */
export function isRelativeAsset(src: string): boolean {
  if (src.length === 0) return false;
  if (/^(https?:|data:|asset:|blob:|\/\/)/i.test(src)) return false;
  return !src.startsWith('/');
}