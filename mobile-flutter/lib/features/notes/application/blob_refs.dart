/// 图片附件引用(B4 契约 2)。
///
/// 正文里统一写 `qx-blob:<sha256>`(⛔ 不改相对路径);图片字节走既有
/// 设备面 blob 通道 `GET/PUT /api/sync/blobs/{sha256}`(Lead 修订,
/// 与 BUG-1 大正文通道复用同一路由)。
library;

const String kBlobRefScheme = 'qx-blob';

/// sha256 hex 合法性(64 位,大小写都收)。
bool isValidSha256(String s) {
  if (s.length != 64) return false;
  for (final c in s.codeUnits) {
    final ok = (c >= 0x30 && c <= 0x39) ||
        (c >= 0x61 && c <= 0x66) ||
        (c >= 0x41 && c <= 0x46);
    if (!ok) return false;
  }
  return true;
}

/// 插入正文用的 markdown 图片引用。
String blobImageMarkdown(String sha256) => '![]($kBlobRefScheme:$sha256)';

/// 从预览 URI 提取 blob 指纹;非 qx-blob 或非法指纹返回 null。
String? blobShaFromUri(Uri uri) {
  if (uri.scheme != kBlobRefScheme) return null;
  // markdown 解析后 `qx-blob:<hash>` 的 hash 落在 path(无 // 权威段)。
  final raw = uri.path.isNotEmpty ? uri.path : uri.host;
  final hash = raw.toLowerCase();
  return isValidSha256(hash) ? hash : null;
}

final RegExp _blobRefRe = RegExp('qx-blob:([0-9a-fA-F]{64})');

/// 提取正文里全部 blob 引用(去重,保持出现顺序)。
List<String> parseBlobRefs(String markdown) {
  final seen = <String>{};
  final out = <String>[];
  for (final m in _blobRefRe.allMatches(markdown)) {
    final hash = m.group(1)!.toLowerCase();
    if (seen.add(hash)) out.add(hash);
  }
  return out;
}
