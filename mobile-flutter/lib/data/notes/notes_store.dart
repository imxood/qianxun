import 'dart:convert';

import 'package:shared_preferences/shared_preferences.dart';

import '../server/sync_client.dart';

/// 手机侧笔记的本地投影存储。
///
/// 三类状态,一个 SharedPreferences key(`qx.notes.v1`)持久化:
/// 1. **notes** — 服务端笔记行的本地缓存 + 未推送的本地编辑(`dirty`);
/// 2. **cursor** — `/api/sync/changes` 消费水位(增量拉取;清掉即冷启动全量);
/// 3. **outbox** — 待推送的笔记 id 队列(断网暂存,恢复后按序排空)。
///
/// 不变量(控制器依赖):
/// - `dirty == true` 的条目**跳过一切服务器行**——本地编辑是唯一真相,
///   与服务器的分歧由排空时的 409 冲突路径收敛(见 notes_controller)。
/// - outbox 只记 `{id, queuedAt}`,推送内容永远取条目当前状态——
///   避免队列与正文两处状态漂移。
class NotesStore {
  NotesStore();

  /// 测试可注入 mock(SharedPreferences.setMockInitialValues)。
  NotesStore.withPrefs(this._prefs) : _prefsReady = true;

  SharedPreferences? _prefs;
  bool _prefsReady = false;

  SharedPreferences _shared() {
    final p = _prefs;
    if (p == null) {
      throw StateError('NotesStore.load() 未完成');
    }
    return p;
  }

  static const String _key = 'qx.notes.v1';

  bool _loaded = false;
  int _cursor = 0;
  final Map<String, NoteEntry> _notes = {};
  final List<OutboxItem> _outbox = [];

  /// 显式登记的文件夹(含新建的空文件夹)。树本身仍由笔记 folder 纯聚合,
  /// 这里只补「还没有笔记的空文件夹」这一类,避免新建后立刻消失。
  final Set<String> _folders = {};

  bool get loaded => _loaded;
  int get cursor => _cursor;
  Map<String, NoteEntry> get notes => Map.unmodifiable(_notes);
  List<OutboxItem> get outbox => List.unmodifiable(_outbox);
  List<String> get folders => List<String>.unmodifiable(_folders.toList()..sort());
  NoteEntry? entry(String id) => _notes[id];

  /// 覆盖登记文件夹列表(新建/重命名后由控制器调用,去重去空)。
  Future<void> setFolders(Iterable<String> paths) async {
    _folders
      ..clear()
      ..addAll(paths.where((p) => p.isNotEmpty));
    await _persist();
  }

  /// 从磁盘装载。损坏/异构数据直接重置——笔记可以随时全量重拉,
  /// 缓存不值得抢救;唯一要保的是 outbox(丢=丢用户没推出去的编辑),
  /// 所以装载失败时 outbox 仍尝试单独捞回。
  Future<void> load() async {
    if (!_prefsReady) {
      _prefs = await SharedPreferences.getInstance();
      _prefsReady = true;
    }
    final raw = _shared().getString(_key);
    _loaded = true;
    if (raw == null) return;
    try {
      final decoded = jsonDecode(raw);
      if (decoded is! Map) return;
      final doc = decoded.cast<String, Object?>();
      _cursor = (doc['cursor'] as num?)?.toInt() ?? 0;
      final saved = doc['notes'];
      if (saved is Map) {
        for (final e in saved.entries) {
          if (e.value is Map) {
            final note =
                NoteEntry.fromJson((e.value as Map).cast<String, Object?>());
            _notes[e.key as String] = note;
          }
        }
      }
      final queue = doc['outbox'];
      if (queue is List) {
        for (final item in queue) {
          if (item is Map) {
            final m = item.cast<String, Object?>();
            final id = m['id'] as String?;
            final at = (m['queuedAt'] as num?)?.toInt() ?? 0;
            if (id != null && id.isNotEmpty) {
              _outbox.add(OutboxItem(id: id, queuedAt: at));
            }
          }
        }
      }
      final folders = doc['folders'];
      if (folders is List) {
        for (final f in folders) {
          if (f is String && f.isNotEmpty) _folders.add(f);
        }
      }
    } on FormatException {
      await _resetKeepingOutbox();
    }
  }

  Future<void> _persist() async {
    if (!_prefsReady) {
      _prefs = await SharedPreferences.getInstance();
      _prefsReady = true;
    }
    final doc = <String, Object?>{
      'v': 1,
      'cursor': _cursor,
      'notes': {
        for (final e in _notes.entries) e.key: e.value.toJson(),
      },
      'outbox': [
        for (final o in _outbox) {'id': o.id, 'queuedAt': o.queuedAt},
      ],
      'folders': _folders.toList()..sort(),
    };
    await _shared().setString(_key, jsonEncode(doc));
  }

  /// 换绑服务器时清空一切(含 outbox——旧服务器的待推编辑对新服务器无意义,
  /// 保留反而会在新服务器上创建孤儿笔记)。
  Future<void> clearAll() async {
    _cursor = 0;
    _notes.clear();
    _outbox.clear();
    _folders.clear();
    if (_prefsReady) await _shared().remove(_key);
  }

  Future<void> _resetKeepingOutbox() async {
    final keep = List<OutboxItem>.of(_outbox);
    _cursor = 0;
    _notes.clear();
    _folders.clear();
    _outbox
      ..clear()
      ..addAll(keep);
    await _persist();
  }

  // ── notes ──────────────────────────────────────────────────────

  /// 本地新建/编辑。`entry.dirty` 由调用方给(本地编辑一律 true)。
  Future<void> upsert(NoteEntry entry) async {
    _notes[entry.id] = entry;
    await _persist();
  }

  /// 服务器行落库。返回是否真的更新(false=跳过:dirty 条目/旧 rev 重放)。
  ///
  /// `force: true` 跳过 dirty 守卫——**仅限冲突收敛在副本已保存后**调用
  /// (控制器保证此时本地修改已另存,原条目让位给服务器版);其余调用方
  /// 一律默认 false。
  ///
  /// 调用方负责把外置正文标记交给 blob 拉取([NoteEntry.bodyExternal])。
  Future<bool> applyServerRow(SyncChange row, {bool force = false}) async {
    if (!row.isNote || row.id.isEmpty) return false;
    final local = _notes[row.id];
    // 本地未推送的编辑是唯一真相:服务器行(含墓碑)一律不落,
    // 分歧交给排空 409 路径。
    if (!force && local != null && local.dirty) return false;
    if (local != null && row.rev <= local.rev) return false;
    final external = row.contentExternal;
    final serverBody = external ? '' : (row.content ?? '');
    _notes[row.id] = NoteEntry(
      id: row.id,
      title: row.title,
      tags: List<String>.of(row.tags),
      body: serverBody,
      rev: row.rev,
      deleted: row.deleted,
      updatedAt: row.updatedAt,
      mtimeMs: row.mtimeMs,
      contentHash: row.contentHash,
      bodyExternal: external,
      folder: row.folder,
      pinned: row.pinned,
      // 干净条目的基线必须**显式**存(不能依赖 getter 的 `?? body` 回落):
      // 用户随后一编辑,body 变了,而冲突比较要的正是「上次同步时的正文」。
      syncedBody: serverBody,
      dirty: false,
    );
    await _persist();
    return true;
  }

  /// 推送成功:清 dirty、更新 rev/时间戳、记录与服务器一致的正文基线。
  /// `contentHash` 非空时一并记录(外置推送成功后的指纹基线)。
  Future<void> markSynced(String id,
      {required int rev,
      required int updatedAt,
      required String body,
      String? contentHash}) async {
    final entry = _notes[id];
    if (entry == null) return;
    if (entry.deleted) {
      // 本地删除已被服务器接受:落成干净墓碑行,等下一次增量自然消失。
      _notes[id] = entry.copyWith(
        rev: rev,
        updatedAt: updatedAt,
        dirty: false,
      );
    } else {
      _notes[id] = entry.copyWith(
        rev: rev,
        updatedAt: updatedAt,
        body: body,
        syncedBody: body,
        contentHash: contentHash,
        dirty: false,
      );
    }
    await _persist();
  }

  /// blob 拉回后回填正文。
  Future<void> fillExternalBody(String id,
      {required String body, required String contentHash}) async {
    final entry = _notes[id];
    if (entry == null) return;
    _notes[id] = entry.copyWith(
      body: body,
      syncedBody: body,
      bodyExternal: false,
      contentHash: contentHash,
    );
    await _persist();
  }

  Future<void> remove(String id) async {
    if (_notes.remove(id) != null) await _persist();
  }

  // ── cursor / outbox ────────────────────────────────────────────

  Future<void> advanceCursor(int cursor) async {
    if (cursor <= _cursor) return;
    _cursor = cursor;
    await _persist();
  }

  /// 倒回 0:下次拉取变成全量(冲突解决找不到服务端行时的兜底)。
  Future<void> rewindCursor() async {
    _cursor = 0;
    await _persist();
  }

  Future<void> enqueue(String id, {required int queuedAt}) async {
    // 同一条笔记在队里只保留最新一次入队。
    _outbox.removeWhere((o) => o.id == id);
    _outbox.add(OutboxItem(id: id, queuedAt: queuedAt));
    await _persist();
  }

  /// 排空一步成功/终态后出队。仅当队首仍是这个 (id, queuedAt) 才移除——
  /// 期间用户又编辑过的话会在 flush 时重新入队(新 queuedAt),不能误删。
  Future<void> dequeue(String id, {required int queuedAt}) async {
    final head = _outbox.isEmpty ? null : _outbox.first;
    if (head != null && head.id == id && head.queuedAt == queuedAt) {
      _outbox.removeAt(0);
      await _persist();
    }
  }

  bool isQueued(String id) => _outbox.any((o) => o.id == id);
}

/// 待推送队列条目。
class OutboxItem {
  const OutboxItem({required this.id, required this.queuedAt});

  final String id;
  final int queuedAt;
}

/// 单条笔记的本地缓存行。
class NoteEntry {
  const NoteEntry({
    required this.id,
    required this.title,
    required this.tags,
    required this.body,
    required this.rev,
    required this.deleted,
    required this.updatedAt,
    required this.mtimeMs,
    this.contentHash = '',
    this.bodyExternal = false,
    this.dirty = false,
    this.folder = '',
    this.pinned = false,
    String? syncedBody,
  }) : _syncedBody = syncedBody;

  final String id;
  final String title;
  final List<String> tags;
  final String body;
  final int rev;

  /// 服务端墓碑标记(deleted=true)。
  final bool deleted;
  final int updatedAt;
  final int mtimeMs;

  /// 正文 sha256(服务端行携带;外置正文拉回后用于校验)。
  final String contentHash;

  /// 正文是否外置(content=null,须 GET /api/sync/blobs/{contentHash})。
  final bool bodyExternal;

  /// 有未推送的本地修改。true 时服务器行不落库。
  final bool dirty;

  /// B4 契约:文件夹路径(默认 ''=根目录;子文件夹用 '/' 分隔)。
  final String folder;

  /// B4 契约:置顶(列表 pinned 优先)。
  final bool pinned;

  /// 上次与服务器一致的正文。仅 `dirty` 时可能与 [body] 不同——
  /// 冲突三方比较用「syncedBody vs 服务端现值」判断服务器到底动没动正文。
  String get syncedBody => _syncedBody ?? body;
  final String? _syncedBody;

  /// 设备绑定标签(约定 `dev:<deviceId>`,UI 层读写)。
  String? get deviceTag {
    for (final t in tags) {
      if (t.startsWith('dev:')) return t;
    }
    return null;
  }

  NoteEntry copyWith({
    String? title,
    List<String>? tags,
    String? body,
    int? rev,
    bool? deleted,
    int? updatedAt,
    int? mtimeMs,
    String? contentHash,
    bool? bodyExternal,
    bool? dirty,
    String? folder,
    bool? pinned,
    String? syncedBody,
  }) =>
      NoteEntry(
        id: id,
        title: title ?? this.title,
        tags: tags ?? this.tags,
        body: body ?? this.body,
        rev: rev ?? this.rev,
        deleted: deleted ?? this.deleted,
        updatedAt: updatedAt ?? this.updatedAt,
        mtimeMs: mtimeMs ?? this.mtimeMs,
        contentHash: contentHash ?? this.contentHash,
        bodyExternal: bodyExternal ?? this.bodyExternal,
        dirty: dirty ?? this.dirty,
        folder: folder ?? this.folder,
        pinned: pinned ?? this.pinned,
        syncedBody: syncedBody ?? _syncedBody,
      );

  Map<String, Object?> toJson() {
    final json = <String, Object?>{
      'id': id,
      'title': title,
      'tags': tags,
      'body': body,
      'rev': rev,
      'deleted': deleted,
      'updatedAt': updatedAt,
      'mtimeMs': mtimeMs,
      'bodyExternal': bodyExternal,
      'dirty': dirty,
    };
    if (contentHash.isNotEmpty) json['contentHash'] = contentHash;
    // folder/pinned 只在非默认值时写出(旧存档兼容,fromJson 缺省回落)。
    if (folder.isNotEmpty) json['folder'] = folder;
    if (pinned) json['pinned'] = true;
    // syncedBody 只在与 body 不同时写出(省空间;恢复时默认= body)。
    if (dirty && _syncedBody != null && _syncedBody != body) {
      json['syncedBody'] = _syncedBody;
    }
    return json;
  }

  factory NoteEntry.fromJson(Map<String, Object?> json) {
    final tagsRaw = json['tags'];
    return NoteEntry(
      id: (json['id'] as String?) ?? '',
      title: (json['title'] as String?) ?? '',
      tags: [
        if (tagsRaw is List)
          for (final t in tagsRaw)
            if (t is String) t,
      ],
      body: (json['body'] as String?) ?? '',
      rev: (json['rev'] as num?)?.toInt() ?? 0,
      deleted: json['deleted'] == true,
      updatedAt: (json['updatedAt'] as num?)?.toInt() ?? 0,
      mtimeMs: (json['mtimeMs'] as num?)?.toInt() ?? 0,
      contentHash: (json['contentHash'] as String?) ?? '',
      bodyExternal: json['bodyExternal'] == true,
      dirty: json['dirty'] == true,
      folder: (json['folder'] as String?) ?? '',
      pinned: json['pinned'] == true,
      syncedBody: json['syncedBody'] as String?,
    );
  }

  /// 列表首行摘要:取正文第一段非空行,截 80 字符。
  String get summary {
    if (bodyExternal) return '(正文较长,点开加载)';
    for (final line in body.split('\n')) {
      final trimmed = line.trim();
      if (trimmed.isNotEmpty) {
        return trimmed.length > 80 ? '${trimmed.substring(0, 80)}…' : trimmed;
      }
    }
    return '(空)';
  }
}

/// 本地生成笔记 id。服务端只约束 ≤128 字符(web.rs note_put 400 校验),
/// 这里用 `[a-z0-9]` 集合保证对任何校验规则都安全。
String newNoteId({DateTime? now, int salt = 0}) {
  final t = (now ?? DateTime.now()).millisecondsSinceEpoch;
  final rand = (t ^ salt) & 0xFFFFFF;
  final saltPart = (salt & 0xFFFF).toRadixString(36).padLeft(3, '0');
  return 'n${t.toRadixString(36)}${rand.toRadixString(36).padLeft(4, '0')}$saltPart';
}
