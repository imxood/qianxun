import 'dart:async';
import 'dart:convert';

import '../../core/app_info.dart';
import 'dart:io';
import 'dart:typed_data';

import 'package:http/http.dart' as http;

import '../../core/qx_log.dart';

/// qx-server 同步数据面(R4)客户端。
///
/// 协议权威:`src-tauri/crates/qx-server/src/web.rs:125-139` 与
/// `.local/plan/notes-analysis.md` §10.2/§10.3。路由注意:
/// - 笔记 PUT 是 **`/api/notes/{id}`**(没有 /sync 前缀,web.rs:127);
/// - changes 与 blobs 挂在 `/api/sync/` 下;
/// - 鉴权统一走 query `?token=<deviceToken>`(sync_subject web.rs:448-466:
///   device_auth 接受 cookie 或 query;Bearer 路径会把设备写误记成实例,
///   所以设备凭据刻意不用 Bearer)。
class SyncRoutes {
  static const String changes = '/api/sync/changes';
  static const String notePutPrefix = '/api/notes/';
  static const String blobPrefix = '/api/sync/blobs/';

  /// 版本历史(B4):GET 列表 / POST 恢复(恢复=新 rev,走 CAS)。
  static String noteVersions(String id) => '/api/notes/$id/versions';
  static String noteVersionRestore(String id, int rev) =>
      '/api/notes/$id/versions/$rev/restore';
}

/// 服务端单条变更(`change_json`,web.rs:516-550)。
///
/// note 与 kv 共用行结构,客户端按 [isNote] 自滤——服务端 v1 没有
/// namespace 过滤(notes-analysis §10.5),kv 行照收但丢弃。
class SyncChange {
  const SyncChange({
    required this.cursor,
    required this.kind,
    required this.id,
    required this.rev,
    required this.deleted,
    required this.updatedAt,
    this.title = '',
    this.tags = const [],
    this.mtimeMs = 0,
    this.size = 0,
    this.contentHash = '',
    this.content,
    this.namespace = '',
    this.key = '',
    this.folder = '',
    this.pinned = false,
    this.purged = false,
  });

  final int cursor;
  final String kind;

  /// note 行 = 笔记 id;kv 行为空(键在 [key])。
  final String id;
  final int rev;
  final bool deleted;
  final int updatedAt;
  final String title;
  final List<String> tags;
  final int mtimeMs;
  final int size;
  final String contentHash;

  /// 正文内联(≤256KiB 且未删除);超限/墓碑为 null,走 blob。
  final String? content;
  final String namespace;
  final String key;

  /// B4 契约:文件夹路径(默认 '',旧服务端不下发时兼容)。
  final String folder;

  /// B4 契约:置顶(默认 false)。
  final bool pinned;

  /// B4 契约:硬删墓碑标记(server 定案字段 `purged`:deleted=true 且
  /// purged=true ⇒ 本地真删,⛔ 不当普通软删墓碑保留正文;软删 purged=false)。
  final bool purged;

  bool get isNote => kind == 'note';

  /// 正文是否外置(须 GET /api/sync/blobs/{contentHash})。
  bool get contentExternal =>
      !deleted && content == null && contentHash.isNotEmpty;

  factory SyncChange.fromJson(Map<String, Object?> json) {
    return SyncChange(
      cursor: (json['cursor'] as num?)?.toInt() ?? 0,
      kind: (json['kind'] as String?) ?? '',
      id: (json['id'] as String?) ?? '',
      rev: (json['rev'] as num?)?.toInt() ?? 0,
      deleted: json['deleted'] == true,
      updatedAt: (json['updatedAt'] as num?)?.toInt() ?? 0,
      title: (json['title'] as String?) ?? '',
      tags: parseTags(json['tags']),
      mtimeMs: (json['mtimeMs'] as num?)?.toInt() ?? 0,
      size: (json['size'] as num?)?.toInt() ?? 0,
      contentHash: (json['contentHash'] as String?) ?? '',
      content: json['content'] as String?,
      namespace: (json['namespace'] as String?) ?? '',
      key: (json['key'] as String?) ?? '',
      folder: (json['folder'] as String?) ?? '',
      pinned: json['pinned'] == true,
      purged: json['purged'] == true,
    );
  }

  /// tags 归一,兼容数组与 JSON 字符串两种形态(与 PC 端 remote_tags 同语义,
  /// src-tauri/src/sync/remote.rs:1118)。旧服务端把 tags 以 `to_string` 存库
  /// 后原样下发字符串;新服务端下发数组。数组形态跳过非串元素;字符串形态
  /// 须整体是字符串数组(混合元素/非法 JSON/非串非数组/缺省 → 空,不阻断同步)。
  static List<String> parseTags(Object? raw) {
    if (raw is List) {
      return [
        for (final t in raw)
          if (t is String) t,
      ];
    }
    if (raw is String) {
      try {
        final decoded = jsonDecode(raw);
        if (decoded is List && decoded.every((t) => t is String)) {
          return decoded.cast<String>();
        }
      } on FormatException {
        // 非法 JSON:容错为空。
      }
    }
    return const [];
  }
}

/// 宽松 JSON 解析:失败/非对象返回 null(响应体可能是 HTML 错误页)。
Map<String, Object?>? _tryDecodeJson(String raw) {
  try {
    final v = jsonDecode(raw);
    if (v is Map<String, Object?>) return v;
    if (v is Map) return v.cast<String, Object?>();
    return null;
  } on FormatException {
    return null;
  }
}

/// 解析 `GET /api/sync/changes` 响应体 `{cursor, changes:[…]}`。
///
/// 纯函数(可单测);形状不对抛 [FormatException]——那说明对面不是
/// qx-server 或版本不兼容。坏条目跳过,不炸整批。
/// 返回 `(nextCursor, changes)`。
(int, List<SyncChange>) parseChangesBody(String body) {
  final decoded = _tryDecodeJson(body);
  if (decoded == null) {
    throw const FormatException('changes 响应不是 JSON 对象');
  }
  final cursor = (decoded['cursor'] as num?)?.toInt();
  final items = decoded['changes'];
  if (cursor == null || items is! List) {
    throw const FormatException('changes 响应缺 cursor/changes');
  }
  final changes = <SyncChange>[];
  for (final item in items) {
    if (item is! Map) continue;
    final change = SyncChange.fromJson(item.cast<String, Object?>());
    if (change.kind.isNotEmpty) changes.add(change);
  }
  return (cursor, changes);
}

/// 服务端内联正文阈值(SYNC_INLINE_MAX=256KiB,web.rs:30 附近常量)。
///
/// ⚠ BUG-1(notes-analyst 2/2 复现):向 PUT /api/notes/{id} 发
/// >256KiB 的 body 会**卡死整个 qx-server**,只能 restart。
/// 客户端铁律:正文超过这个阈值时,必须先
/// `PUT /api/sync/blobs/{sha256}`(见 [SyncClient.putBlob]),
/// 再发带 [NotePut.contentHash] 的小 body(content 留空)。
const int kNoteInlineMaxBytes = 256 * 1024;

/// `PUT /api/notes/{id}` 请求体(web.rs:566-575,字段名 `body` 不是 content)。
///
/// 二选一不变量:[body] 内联(≤[kNoteInlineMaxBytes])**或**
/// [contentHash] 非空指向已上传的 blob——绝不两者同时,也绝不
/// 发 >256KiB 的 body(BUG-1)。
class NotePut {
  const NotePut({
    required this.id,
    required this.baseRev,
    required this.title,
    this.body,
    this.contentHash = '',
    this.tags = const [],
    this.deleted = false,
    required this.mtimeMs,
    this.folder = '',
    this.pinned = false,
  });

  final String id;
  final int baseRev;
  final String title;
  final List<String> tags;

  /// 内联正文;外置(contentHash 非空)时为 null。
  final String? body;

  /// 外置正文指纹(hex;非空 ⇒ [body] 为 null)。
  final String contentHash;
  final bool deleted;
  final int mtimeMs;

  /// B4 契约:文件夹路径与置顶,推送恒透传(旧服务端忽略未知字段)。
  final String folder;
  final bool pinned;

  Map<String, Object?> toJson() => {
        'baseRev': baseRev,
        'title': title,
        'tags': tags,
        if (contentHash.isNotEmpty) 'contentHash': contentHash else
          'body': body ?? '',
        'deleted': deleted,
        'mtimeMs': mtimeMs,
        'folder': folder,
        'pinned': pinned,
      };
}

/// `PUT /api/notes/{id}` 的 CAS 冲突信息(409,web.rs:618-629)。
class ConflictCurrent {
  const ConflictCurrent({
    required this.rev,
    required this.updatedAt,
    required this.contentHash,
  });

  final int rev;
  final int updatedAt;
  final String contentHash;
}

/// 拉取结果。
sealed class ChangesResult {
  const ChangesResult();
}

final class ChangesOk extends ChangesResult {
  const ChangesOk(this.cursor, this.changes);
  final int cursor;
  final List<SyncChange> changes;
}

final class SyncAuthFailed extends ChangesResult {
  const SyncAuthFailed(this.message);
  final String message;
}

final class SyncUnreachable extends ChangesResult {
  const SyncUnreachable(this.message);
  final String message;
}

final class SyncBadReply extends ChangesResult {
  const SyncBadReply(this.message);
  final String message;
}

/// 笔记写入结果(CAS)。
sealed class NotePutResult {
  const NotePutResult();
}

final class NotePutOk extends NotePutResult {
  const NotePutOk({required this.rev, required this.updatedAt});
  final int rev;
  final int updatedAt;
}

final class NotePutConflict extends NotePutResult {
  const NotePutConflict(this.current);
  final ConflictCurrent current;
}

/// 服务器明确拒绝(401/403 凭据、400 形状非法等)。**不是冲突**,本地数据保留。
final class NotePutRejected extends NotePutResult {
  const NotePutRejected(this.message);
  final String message;
}

final class NotePutUnreachable extends NotePutResult {
  const NotePutUnreachable(this.message);
  final String message;
}

/// blob 拉取结果。
sealed class BlobResult {
  const BlobResult();
}

final class BlobOk extends BlobResult {
  const BlobOk(this.bytes);
  final Uint8List bytes;
}

/// 404:服务端没有这个指纹(≤256KiB 的笔记不镜像 blob)。
final class BlobMissing extends BlobResult {
  const BlobMissing();
}

final class BlobUnreachable extends BlobResult {
  const BlobUnreachable(this.message);
  final String message;
}

/// blob 上传结果(BUG-1 大正文通道)。
sealed class BlobPutResult {
  const BlobPutResult();
}

final class BlobPutOk extends BlobPutResult {
  const BlobPutOk();
}

final class BlobPutRejected extends BlobPutResult {
  const BlobPutRejected(this.message);
  final String message;
}

final class BlobPutUnreachable extends BlobPutResult {
  const BlobPutUnreachable(this.message);
  final String message;
}

/// 笔记历史快照(B4,server note_versions 表)。正文可能不下发(只给指纹)。
class NoteVersion {
  const NoteVersion({
    required this.rev,
    this.title = '',
    this.tags = const [],
    this.folder = '',
    this.createdAt = 0,
    this.contentHash = '',
    this.body,
  });

  final int rev;
  final String title;
  final List<String> tags;
  final String folder;

  /// 快照时间(epoch ms;服务端 createdAt 是 **Unix 秒**,这里 ×1000
  /// 统一成毫秒,与笔记 updatedAt 同口径)。
  final int createdAt;
  final String contentHash;
  final String? body;

  factory NoteVersion.fromJson(Map<String, Object?> json) => NoteVersion(
        rev: (json['rev'] as num?)?.toInt() ?? 0,
        title: (json['title'] as String?) ?? '',
        tags: SyncChange.parseTags(json['tags']),
        folder: (json['folder'] as String?) ?? '',
        createdAt: (((json['createdAt'] ?? json['created_at']) as num?)
                    ?.toInt() ??
                0) *
            1000,
        contentHash: (json['contentHash'] as String?) ?? '',
        body: json['body'] as String? ?? json['content'] as String?,
      );
}

/// 解析 `GET /api/notes/{id}/versions` 响应体。纯函数(可单测)。
/// 兼容 `{versions:[…]}` 与顶层数组两种形态;坏条目跳过。
List<NoteVersion> parseVersionsBody(String body) {
  final Object? decoded;
  try {
    decoded = jsonDecode(body);
  } on FormatException {
    throw const FormatException('versions 响应不是 JSON');
  }
  final Object? items;
  if (decoded is Map) {
    items = decoded['versions'];
  } else {
    items = decoded;
  }
  if (items is! List) {
    throw const FormatException('versions 响应缺 versions 数组');
  }
  final out = <NoteVersion>[];
  for (final item in items) {
    if (item is! Map) continue;
    final v = NoteVersion.fromJson(item.cast<String, Object?>());
    if (v.rev > 0) out.add(v);
  }
  return out;
}

/// 版本历史拉取结果。
sealed class VersionsResult {
  const VersionsResult();
}

final class VersionsOk extends VersionsResult {
  const VersionsOk(this.versions);
  final List<NoteVersion> versions;
}

/// 明确拒绝(凭据/旧服务端无此端点等),离线/未配对也归此类(一句原因)。
final class VersionsRejected extends VersionsResult {
  const VersionsRejected(this.message);
  final String message;
}

final class VersionsUnreachable extends VersionsResult {
  const VersionsUnreachable(this.message);
  final String message;
}

/// 硬删结果(`DELETE /api/notes/{id}?hard=1`)。
sealed class NoteDeleteResult {
  const NoteDeleteResult();
}

final class NoteDeleteOk extends NoteDeleteResult {
  const NoteDeleteOk();
}

final class NoteDeleteRejected extends NoteDeleteResult {
  const NoteDeleteRejected(this.message);
  final String message;
}

final class NoteDeleteUnreachable extends NoteDeleteResult {
  const NoteDeleteUnreachable(this.message);
  final String message;
}

/// qx-server 同步 HTTP 客户端。
///
/// 只含 changes / note PUT / blob GET 三条路由,与
/// [QxServerClient](配对/fleet)分开:凭据语义不同(设备 token 走 query,
/// 不需要 cookie jar),超时也更宽(一次拉 200 条笔记正文,公网链路慢)。
class SyncClient {
  SyncClient({http.Client? client}) : _client = client ?? http.Client();

  final http.Client _client;

  static const Duration _timeout = Duration(seconds: 15);

  void dispose() => _client.close();

  Map<String, String> get _headers => {
        'Accept': 'application/json',
        'User-Agent': QxAppInfo.userAgent,
      };

  Uri _uri(String server, String path, String token,
      [Map<String, String>? query]) {
    final base = Uri.parse(server);
    return base.replace(
      path: '${base.path}$path',
      queryParameters: {...?query, 'token': token},
    );
  }

  /// 增量拉取。`cursor` 传上次消费值(首次 0);`limit` 服务端 clamp 1-500。
  Future<ChangesResult> fetchChanges(
    String server,
    String token, {
    int cursor = 0,
    int limit = 200,
  }) async {
    final uri = _uri(server, SyncRoutes.changes, token, {
      'cursor': '$cursor',
      'limit': '$limit',
    });
    qxlog.debug('sync', 'GET $uri');
    try {
      final res = await _client.get(uri, headers: _headers).timeout(_timeout);
      if (res.statusCode >= 200 && res.statusCode < 300) {
        try {
          final (next, changes) = parseChangesBody(res.body);
          return ChangesOk(next, changes);
        } on FormatException catch (e) {
          return SyncBadReply('服务器响应不认识:${e.message}');
        }
      }
      if (res.statusCode == 401 || res.statusCode == 403) {
        return const SyncAuthFailed('凭据无效,请重新配对');
      }
      return SyncUnreachable(_statusText(res.statusCode, res.body));
    } on TimeoutException {
      return const SyncUnreachable('连接服务器超时');
    } on SocketException {
      return const SyncUnreachable('无法连接服务器');
    } on http.ClientException {
      return const SyncUnreachable('网络错误');
    }
  }

  /// CAS 写笔记。200 `{rev,updatedAt}` / 409 `{error:"conflict",current:…}` /
  /// 401/403/400 rejected。
  ///
  /// ⚠ 调用方(NotesController)必须保证外置正文已先 [putBlob] 上传,
  /// 且 [NotePut] 满足「内联 body ≤[kNoteInlineMaxBytes] 或 contentHash 外置」
  /// 二选一——这里只做传输,不做大小防御(>256KiB body 会卡死服务端,
  /// BUG-1,notes-analyst 2/2 复现)。
  Future<NotePutResult> putNote(
    String server,
    String token,
    NotePut note,
  ) async {
    final uri = _uri(server, '${SyncRoutes.notePutPrefix}${note.id}', token);
    qxlog.debug('sync', 'PUT /api/notes/${note.id}');
    try {
      final res = await _client
          .put(uri,
              headers: {..._headers, 'Content-Type': 'application/json'},
              // 必须 jsonEncode——Map body 会撞 Request.bodyFields=(见
              // qx_server_client.dart _post 的教训)。
              body: jsonEncode(note.toJson()))
          .timeout(_timeout);
      return _notePutResult(res);
    } on TimeoutException {
      return const NotePutUnreachable('连接服务器超时');
    } on SocketException {
      return const NotePutUnreachable('无法连接服务器');
    } on http.ClientException {
      return const NotePutUnreachable('网络错误');
    }
  }

  /// putNote / restoreVersion 共用的响应解析(200 {rev,updatedAt} /
  /// 409 {error:"conflict",current:…} / 其余 rejected)。
  NotePutResult _notePutResult(http.Response res) {
    final body = _tryDecodeJson(res.body);
    if (body == null) {
      return NotePutRejected(_statusText(res.statusCode, res.body));
    }
    final rev = (body['rev'] as num?)?.toInt();
    if (res.statusCode >= 200 && res.statusCode < 300 && rev != null) {
      return NotePutOk(
        rev: rev,
        updatedAt: (body['updatedAt'] as num?)?.toInt() ?? 0,
      );
    }
    // 409:current:{rev,updatedAt,contentHash}
    final current = body['current'];
    if (current is Map) {
      final c = current.cast<String, Object?>();
      final currentRev = (c['rev'] as num?)?.toInt();
      if (currentRev != null) {
        return NotePutConflict(ConflictCurrent(
          rev: currentRev,
          updatedAt: (c['updatedAt'] as num?)?.toInt() ?? 0,
          contentHash: (c['contentHash'] as String?) ?? '',
        ));
      }
    }
    return NotePutRejected(
        _errorText(body) ?? _statusText(res.statusCode, res.body));
  }

  /// 版本历史列表(B4)。404 = 旧服务端无此端点,给一句原因而非网络错误。
  Future<VersionsResult> fetchVersions(
      String server, String token, String noteId) async {
    final uri = _uri(server, SyncRoutes.noteVersions(noteId), token);
    qxlog.debug('sync', 'GET versions $noteId');
    try {
      final res = await _client.get(uri, headers: _headers).timeout(_timeout);
      if (res.statusCode >= 200 && res.statusCode < 300) {
        try {
          return VersionsOk(parseVersionsBody(res.body));
        } on FormatException catch (e) {
          return VersionsRejected('服务器响应不认识:${e.message}');
        }
      }
      if (res.statusCode == 401 || res.statusCode == 403) {
        return const VersionsRejected('凭据无效,请重新配对');
      }
      if (res.statusCode == 404) {
        return const VersionsRejected('服务器不支持版本历史');
      }
      return VersionsUnreachable(_statusText(res.statusCode, res.body));
    } on TimeoutException {
      return const VersionsUnreachable('连接服务器超时');
    } on SocketException {
      return const VersionsUnreachable('无法连接服务器');
    } on http.ClientException {
      return const VersionsUnreachable('网络错误');
    }
  }

  /// 恢复历史版本(B4):POST restore,服务端以该快照生成**新 rev**,
  /// 响应与 putNote 同形(200 {rev,updatedAt} / 409 CAS 冲突)。
  Future<NotePutResult> restoreVersion(
      String server, String token, String noteId, int rev) async {
    final uri =
        _uri(server, SyncRoutes.noteVersionRestore(noteId, rev), token);
    qxlog.debug('sync', 'POST restore $noteId rev $rev');
    try {
      final res = await _client
          .post(uri,
              headers: {..._headers, 'Content-Type': 'application/json'},
              body: '{}')
          .timeout(_timeout);
      return _notePutResult(res);
    } on TimeoutException {
      return const NotePutUnreachable('连接服务器超时');
    } on SocketException {
      return const NotePutUnreachable('无法连接服务器');
    } on http.ClientException {
      return const NotePutUnreachable('网络错误');
    }
  }

  /// 硬删(B4):`DELETE /api/notes/{id}?hard=1`,服务端真删+孤儿 blob 清理。
  /// 404 视为成功(幂等:已不存在)。消除 B1「purge 仅本地、重拉带回墓碑」。
  Future<NoteDeleteResult> deleteNoteHard(
      String server, String token, String noteId) async {
    final uri = _uri(
        server, '${SyncRoutes.notePutPrefix}$noteId', token, {'hard': '1'});
    qxlog.debug('sync', 'DELETE hard $noteId');
    try {
      final res =
          await _client.delete(uri, headers: _headers).timeout(_timeout);
      if ((res.statusCode >= 200 && res.statusCode < 300) ||
          res.statusCode == 404) {
        return const NoteDeleteOk();
      }
      if (res.statusCode == 401 || res.statusCode == 403) {
        return const NoteDeleteRejected('凭据无效,请重新配对');
      }
      final body = _tryDecodeJson(res.body);
      return NoteDeleteRejected(
          (body == null ? null : _errorText(body)) ??
              _statusText(res.statusCode, res.body));
    } on TimeoutException {
      return const NoteDeleteUnreachable('连接服务器超时');
    } on SocketException {
      return const NoteDeleteUnreachable('无法连接服务器');
    } on http.ClientException {
      return const NoteDeleteUnreachable('网络错误');
    }
  }

  /// 取外置正文。返回 bytes,由调用方校验 sha256 == contentHash。
  Future<BlobResult> fetchBlob(
      String server, String token, String sha256) async {
    // 大小写都当合法输入收(测试/旧数据可能给大写),但 URL 统一小写。
    final hash = sha256.toLowerCase();
    final ok = hash.length == 64 &&
        hash.codeUnits.every((c) =>
            (c >= 0x30 && c <= 0x39) ||
            (c >= 0x61 && c <= 0x66) ||
            (c >= 0x41 && c <= 0x46));
    if (!ok) {
      return const BlobUnreachable('blob 指纹非法');
    }
    final uri = _uri(server, '${SyncRoutes.blobPrefix}$hash', token);
    qxlog.debug('sync', 'GET blob $hash');
    try {
      final res = await _client.get(uri, headers: _headers).timeout(_timeout);
      if (res.statusCode == 200) return BlobOk(res.bodyBytes);
      if (res.statusCode == 404) return const BlobMissing();
      return BlobUnreachable(_statusText(res.statusCode, res.body));
    } on TimeoutException {
      return const BlobUnreachable('连接服务器超时');
    } on SocketException {
      return const BlobUnreachable('无法连接服务器');
    } on http.ClientException {
      return const BlobUnreachable('网络错误');
    }
  }

  /// 上传外置正文(BUG-1 的写通道):raw bytes、octet-stream、幂等
  /// (同指纹重复 PUT 返回同一 {ok:true})。指纹 hex 大写输入统一转小写。
  ///
  /// [image]=true 时带 `?image=1`(B4 图片附件通道:server 以此旗标
  /// opt-in 魔数校验 png/jpeg/gif/webp、拒 SVG;不带旗标是通用同步通道)。
  Future<BlobPutResult> putBlob(
    String server,
    String token,
    String sha256,
    Uint8List bytes, {
    bool image = false,
  }) async {
    final hash = sha256.toLowerCase();
    final ok = hash.length == 64 &&
        hash.codeUnits.every((c) =>
            (c >= 0x30 && c <= 0x39) ||
            (c >= 0x61 && c <= 0x66) ||
            (c >= 0x41 && c <= 0x46));
    if (!ok) {
      return const BlobPutRejected('blob 指纹非法');
    }
    final uri = _uri(server, '${SyncRoutes.blobPrefix}$hash', token,
        image ? {'image': '1'} : null);
    qxlog.debug('sync', 'PUT blob $hash (${bytes.length}B)');
    try {
      final res = await _client
          .put(uri,
              headers: const {
                'Content-Type': 'application/octet-stream',
              },
              body: bytes)
          .timeout(_timeout);
      if (res.statusCode >= 200 && res.statusCode < 300) {
        return const BlobPutOk();
      }
      if (res.statusCode == 401 || res.statusCode == 403) {
        return const BlobPutRejected('凭据无效,请重新配对');
      }
      return BlobPutRejected(_statusText(res.statusCode, res.body));
    } on TimeoutException {
      return const BlobPutUnreachable('连接服务器超时');
    } on SocketException {
      return const BlobPutUnreachable('无法连接服务器');
    } on http.ClientException {
      return const BlobPutUnreachable('网络错误');
    }
  }

  static String? _errorText(Map<String, Object?> json) {
    final error = json['error'];
    if (error is String && error.isNotEmpty) return error;
    final message = json['message'];
    if (message is String && message.isNotEmpty) return message;
    return null;
  }

  static String _statusText(int status, String body) {
    final clip = body.length > 120 ? '${body.substring(0, 120)}…' : body;
    return '服务器返回 $status:$clip';
  }
}
