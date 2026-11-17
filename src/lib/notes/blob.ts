/**
 * B4 契约②：qx-blob 图片引用（三端统一形式，⛔ 不改写为相对路径）。
 * 正文 `![alt](qx-blob:<sha256>)`；预览解析为 blob 字节 → data-URL。
 */

export const BLOB_PREFIX = 'qx-blob:';

/** 引用是否合法（qx-blob: + 64 位 hex）。 */
export function isBlobRef(src: string): boolean {
  return blobSha(src) !== null;
}

/** 提取引用中的 sha256（归一小写）；非法返回 null。 */
export function blobSha(src: string): string | null {
  if (!src.startsWith(BLOB_PREFIX)) return null;
  const sha = src.slice(BLOB_PREFIX.length).toLowerCase();
  return /^[0-9a-f]{64}$/.test(sha) ? sha : null;
}

export function blobRef(sha: string): string {
  return BLOB_PREFIX + sha;
}

/** 提取正文全部 blob 引用（去重保序；第 65 字符仍为 hex 则不认）。 */
export function extractBlobRefs(body: string): string[] {
  const out: string[] = [];
  const re = /qx-blob:([0-9a-fA-F]{64})(?![0-9a-fA-F])/g;
  let match: RegExpExecArray | null;
  while ((match = re.exec(body)) !== null) {
    const sha = (match[1] ?? '').toLowerCase();
    if (!out.includes(sha)) out.push(sha);
  }
  return out;
}

/** 魔数 → MIME（与服务端 ?image=1 门槛同集合）；未知回退二进制流。 */
export function imageMimeFromBytes(bytes: Uint8Array): string {
  if (bytes[0] === 0x89 && bytes[1] === 0x50 && bytes[2] === 0x4e && bytes[3] === 0x47) {
    return 'image/png';
  }
  if (bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff) return 'image/jpeg';
  if (bytes[0] === 0x47 && bytes[1] === 0x49 && bytes[2] === 0x46 && bytes[3] === 0x38) {
    return 'image/gif';
  }
  if (
    bytes.length >= 12 &&
    bytes[0] === 0x52 && bytes[1] === 0x49 && bytes[2] === 0x46 && bytes[3] === 0x46 &&
    bytes[8] === 0x57 && bytes[9] === 0x45 && bytes[10] === 0x42 && bytes[11] === 0x50
  ) {
    return 'image/webp';
  }
  return 'application/octet-stream';
}