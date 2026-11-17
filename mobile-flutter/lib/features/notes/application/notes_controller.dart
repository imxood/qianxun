import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../../core/poll_backoff.dart';
import '../../../core/qx_log.dart';
import '../../../data/notes/notes_store.dart';
import '../../../data/notes/sha256.dart';
import '../../../data/server/qx_server_config.dart';
import '../../../data/server/sync_client.dart';
import '../../server/application/server_fleet_controller.dart';
import 'folder_tree.dart';

/// 同步客户端 provider(与 fleet 的 QxServerClient 分开:凭据走 query,超时更宽)。
final syncClientProvider = Provider<SyncClient>((ref) {
  final client = SyncClient();
  ref.onDispose(client.dispose);
  return client;
});

/// 冲突副本标题后缀(与 [_resolveConflict] 的约定一致,UI 配对用)。
const String kConflictEditSuffix = '(本机修改)';
const String kConflictDeleteSuffix = '(本机删除未生效)';

/// 冲突合并的三选一(docs/34 §8.4)。
enum ConflictResolution {
  /// 原条目改为本机版本,副本删除(本机曾删除时=重新删除原条目)。
  keepLocal,

  /// 保留服务器版本(原条目已是),副本删除。
  keepServer,

  /// 副本剥掉后缀转正,两条都保留。
  keepBoth,
}

/// 冲突副本配对(标题约定见 [NotesController._resolveConflict])。
/// [original]=接受服务器版的原条目(可能已不存在→null);
/// [copy]=另存的本机版副本;[baseTitle]=剥掉后缀的原标题。
class NoteConflictPair {
  const NoteConflictPair({
    required this.copy,
    required this.baseTitle,
    required this.localDeleted,
    this.original,
  });

  final NoteEntry? original;
  final NoteEntry copy;
  final String baseTitle;

  /// 本机当时的意图是删除(副本后缀为「本机删除未生效」)。
  final bool localDeleted;
}

/// 笔记同步状态。
class NotesState {
  const NotesState({
    this.loading = false,
    this.syncing = false,
    this.error,
    this.lastSyncAt,
    this.boundServer = false,
  });

  /// 首次装载(全量拉取)中。
  final bool loading;

  /// 增量同步/排空中(列表角标)。
  final bool syncing;
  final String? error;
  final DateTime? lastSyncAt;

  /// 已绑定完整的服务端配置(笔记功能的前提)。
  final bool boundServer;

  NotesState copyWith({
    bool? loading,
    bool? syncing,
    String? error,
    bool clearError = false,
    DateTime? lastSyncAt,
    bool? boundServer,
  }) =>
      NotesState(
        loading: loading ?? this.loading,
        syncing: syncing ?? this.syncing,
        error: clearError ? null : (error ?? this.error),
        lastSyncAt: lastSyncAt ?? this.lastSyncAt,
        boundServer: boundServer ?? this.boundServer,
      );
}

/// 笔记同步引擎(端到端唯一入口,UI 只跟它说话)。
///
/// 循环:
/// - 本地编辑 → upsert(dirty) → 入队 → kickFlush;
/// - 定时/手动 [sync] → 排空 outbox → 拉增量(逐批到批次不满为止);
/// - 排空遇 409 → 冲突收敛(见 [_resolveConflict])。
///
/// 冲突策略(**绝不静默丢数据**,notes-analysis §10.4):
/// 1. 拉服务端现值,与本地基线([NoteEntry.syncedBody])比较;
/// 2. 服务端正文未动(只动了 meta)→ 以 current.rev 为新 baseRev 重推本地;
/// 3. 服务端正文已动 → 本地版本**另存为新笔记**(标题加「(本机修改)」,
///    baseRev=0 全新 id 不会撞 CAS),原条目接受服务器版本;
/// 4. 重推再遇 409 → 直接走 3(最多重试一次,防风暴)。
class NotesController extends StateNotifier<NotesState> {
  NotesController({
    required this.store,
    required this.serverStore,
    required this.client,
  }) : super(const NotesState());

  final NotesStore store;
  final QxServerStore serverStore;
  final SyncClient client;

  Timer? _poll;
  bool _bootstrapped = false;
  Completer<void>? _inflight;

  /// 连续同步失败次数（退避用，B2 与 fleet 统一）。
  int _failStreak = 0;

  /// 后台挂起（B2 生命周期）。
  bool _paused = false;

  /// 惰性单次引导。**不在构造器里直接跑**:构造器 + [ready] 各触发一次
  /// 会并发跑两遍 _bootstrap,第二遍的 store.load() 会把第一遍刚拉下来
  /// 的行冲掉(竞态,单测抓到的真 bug)。
  late final Future<void> _ready = _bootstrap();

  /// 装载+首次同步完成(测试与需要确定性时序的调用方用)。
  Future<void> get ready => _ready;

  /// 触发惰性引导。provider 创建时调用——`late final` 无人触碰就永远
  /// 不启动,而 UI 从不 await [ready](真机 TC-06 抓到:笔记页因此永远
  /// 显示「还没有连接服务器」)。幂等:`late final` 保证只跑一次。
  void warmup() {
    unawaited(_ready);
  }

  /// UI 监听:本地投影(含 dirty 条目;排序 B4:pinned 优先 →
  /// 本地在编辑的 → 其余按 updatedAt 倒序)。
  List<NoteEntry> visibleNotes() {
    final list = store.notes.values
        .where((n) => !n.deleted)
        .toList()
      ..sort(compareNotesForList);
    return list;
  }

  Future<void> _bootstrap() async {
    await store.load();
    _bootstrapped = true;
    final config = await serverStore.load();
    if (config == null) {
      // 没绑服务器:不轮询,UI 显示引导态。
      state = state.copyWith(loading: false, boundServer: false);
      return;
    }
    state = state.copyWith(loading: true, boundServer: true);
    await sync();
    state = state.copyWith(loading: false);
    _schedulePoll();
  }

  /// 安排下一次同步轮询（B2：与 fleet 统一 [pollBackoff]，
  /// 成功 30s，失败 30→60→120→240s 封顶）。
  void _schedulePoll() {
    _poll?.cancel();
    if (_paused || !state.boundServer) return;
    _poll = Timer(pollBackoff(_failStreak), () async {
      if (!mounted || _paused) return;
      await sync();
      if (mounted) _schedulePoll();
    });
  }

  /// 进后台：停轮询（B2）。
  void pausePolling() {
    _paused = true;
    _poll?.cancel();
    _poll = null;
  }

  /// 回前台：立刻同步一次并恢复轮询（B2）。
  void resumePolling() {
    if (!_paused) return;
    _paused = false;
    if (!state.boundServer) return;
    unawaited(sync());
    _schedulePoll();
  }

  Future<QxServerConfig?> _config() async {
    final config = await serverStore.load();
    return config != null && config.isComplete ? config : null;
  }

  /// 手动/定时同步:先排空本地待推,再拉增量。并发调用合并成一次。
  Future<void> sync() {
    if (!_bootstrapped) {
      // 引导未完成(含 provider 刚创建、warmup 刚触发):先等引导,
      // 引导自身会跑首轮 sync,这里再补一次以覆盖调用方的最新意图。
      return _ready.then((_) => _bootstrapped ? sync() : Future<void>.value());
    }
    final existing = _inflight;
    if (existing != null) return existing.future;
    final completer = Completer<void>();
    _inflight = completer;
    _doSync().whenComplete(() {
      _inflight = null;
      completer.complete();
    });
    return completer.future;
  }

  Future<void> _doSync() async {
    final config = await _config();
    if (config == null) return;
    state = state.copyWith(syncing: true, clearError: true);
    try {
      await _flushOutbox(config);
      await _pull(config);
      if (state.error == null) {
        _failStreak = 0;
        state = state.copyWith(syncing: false, lastSyncAt: DateTime.now());
      } else {
        // _pull 的失败分支只设 error 不抛异常，这里同样计失败退避。
        _failStreak += 1;
      }
    } catch (e) {
      _failStreak += 1;
      qxlog.error('notes', 'sync failed: $e');
      state = state.copyWith(syncing: false, error: '同步失败:$e');
    }
  }

  // ── 拉取 ────────────────────────────────────────────────────────

  static const int _batchLimit = 200;

  Future<void> _pull(QxServerConfig config) async {
    var cursor = store.cursor;
    var guard = 0;
    while (guard++ < 50) {
      final result = await client.fetchChanges(
        config.server,
        config.deviceToken,
        cursor: cursor,
        limit: _batchLimit,
      );
      switch (result) {
        case ChangesOk():
          var dirty = false;
          // 逐行落库;外置正文的条目登记待拉(blob 拉取放循环外,批量省往返)。
          final external = <String>[];
          for (final row in result.changes) {
            if (!row.isNote) continue; // kv 行自滤(notes-analysis §10.5)
            if (row.deleted && row.purged) {
              // B4 硬删墓碑:本地真删(⛔ 不当普通软删墓碑保留正文),
              // 队列里的残留一并清掉,避免向已不存在的键推送。
              final queued = store.outbox.where((o) => o.id == row.id).toList();
              for (final o in queued) {
                await store.dequeue(o.id, queuedAt: o.queuedAt);
              }
              await store.remove(row.id);
              dirty = true;
              continue;
            }
            final applied = await store.applyServerRow(row);
            if (applied) {
              dirty = true;
              if (row.contentExternal) external.add(row.id);
            }
          }
          for (final id in external) {
            await _fetchExternalBody(config, id);
          }
          await store.advanceCursor(result.cursor);
          cursor = result.cursor;
          if (dirty) state = state.copyWith(); // 通知 UI
          if (result.changes.length < _batchLimit) return; // 批次不满=追平
        case SyncAuthFailed(:final message):
          state = state.copyWith(syncing: false, error: message);
          return;
        case SyncUnreachable(:final message):
          // 离线队列场景:静默保留 outbox,错误冒泡一次。
          state = state.copyWith(syncing: false, error: message);
          return;
        case SyncBadReply(:final message):
          state = state.copyWith(syncing: false, error: message);
          return;
      }
    }
  }

  /// 外置正文拉回 + sha256 校验。失败不炸同步——正文保持外置,下次重试。
  Future<void> _fetchExternalBody(QxServerConfig config, String id) async {
    final entry = store.entry(id);
    if (entry == null || !entry.bodyExternal) return;
    final hash = entry.contentHash.toLowerCase();
    if (hash.isEmpty || hash.length != 64) return;
    final result = await client.fetchBlob(config.server, config.deviceToken, hash);
    switch (result) {
      case BlobOk(:final bytes):
        final actual = sha256Hex(bytes);
        if (actual != hash) {
          qxlog.error('notes', 'blob hash mismatch for $id: $actual != $hash');
          return;
        }
        await store.fillExternalBody(
          id,
          // allowMalformed:坏字节换 U+FFFD,不让一条损坏正文炸掉列表。
          body: utf8.decode(bytes, allowMalformed: true),
          contentHash: hash,
        );
        state = state.copyWith(); // 通知 UI
      case BlobMissing():
        qxlog.error('notes', 'blob missing for $id ($hash)');
      case BlobUnreachable(:final message):
        qxlog.error('notes', 'blob fetch failed for $id: $message');
    }
  }

  // ── 本地操作(UI 入口)─────────────────────────────────────────

  /// 新建笔记:本地立即可见 → 入队 → 立即尝试推送。
  Future<NoteEntry> createNote({String title = '', String body = ''}) async {
    final id = newNoteId();
    final now = DateTime.now().millisecondsSinceEpoch;
    final entry = NoteEntry(
      id: id,
      title: title,
      tags: const [],
      body: body,
      rev: 0,
      deleted: false,
      updatedAt: now,
      mtimeMs: now,
      dirty: true,
    );
    await store.upsert(entry);
    await _kick(id, now);
    return entry;
  }

  /// 编辑(标题/正文/标签)。本地立即生效并入队;推送节奏交给
  /// UI 的防抖([flushIdle])与退出兜底([sync])。
  ///
  /// 外置正文先拉回再改——否则只改标题会把「正文在服务器」的标记
  /// 和本地半截状态搅在一起。
  Future<void> editNote(
    String id, {
    String? title,
    String? body,
    List<String>? tags,
    String? folder,
    bool? pinned,
  }) async {
    var entry = store.entry(id);
    if (entry == null) return;
    final config = await _config();
    if (config != null && entry.bodyExternal) {
      await _fetchExternalBody(config, id);
      entry = store.entry(id);
      if (entry == null) return;
    }
    final now = DateTime.now().millisecondsSinceEpoch;
    await store.upsert(entry.copyWith(
      title: title,
      body: body,
      tags: tags,
      folder: folder,
      pinned: pinned,
      // 本地正文成为唯一真相:不再是「正文在 blob」。
      bodyExternal: body == null ? entry.bodyExternal : false,
      updatedAt: now,
      mtimeMs: now,
      dirty: true,
    ));
    await store.enqueue(id, queuedAt: now);
    state = state.copyWith(); // 通知 UI
  }

  /// 删除:本地墓碑 → 入队。服务器接受前本地仍存在(dirty+deleted),
  /// 列表不显示但 409 收敛需要它。
  Future<void> deleteNote(String id) async {
    final entry = store.entry(id);
    if (entry == null) return;
    final now = DateTime.now().millisecondsSinceEpoch;
    await store
        .upsert(entry.copyWith(deleted: true, updatedAt: now, dirty: true));
    await _kick(id, now);
  }

  /// 绑定/解绑设备(约定 tag `dev:<deviceId>`)。
  Future<void> setDeviceTag(String id, String? deviceId) async {
    final entry = store.entry(id);
    if (entry == null) return;
    final tags = entry.tags.where((t) => !t.startsWith('dev:')).toList();
    if (deviceId != null && deviceId.isNotEmpty) tags.add('dev:$deviceId');
    await editNote(id, tags: tags);
  }

  // ── B4:置顶 / 文件夹 / 图片 / 版本历史 ─────────────────────────

  /// 置顶/取消置顶(长按菜单)。走既有 editNote → outbox CAS 推送。
  Future<void> setPinned(String id, bool pinned) =>
      editNote(id, pinned: pinned);

  /// 移动到文件夹(''=根目录)。folder 归一化后走 editNote 推送。
  Future<void> moveNoteToFolder(String id, String folder) =>
      editNote(id, folder: normalizeFolderPath(folder));

  /// 新建文件夹:登记到 store(空文件夹也要在树里可见)。
  /// 有笔记落入后由 folder 聚合自然接管。返回归一化路径(''=非法)。
  Future<String> createFolder(String rawPath) async {
    final path = normalizeFolderPath(rawPath);
    if (path.isEmpty) return '';
    if (!store.folders.contains(path)) {
      await store.setFolders([...store.folders, path]);
      state = state.copyWith(); // 通知 UI
    }
    return path;
  }

  /// 重命名文件夹:本批笔记 folder 前缀 remap 后逐条推送,
  /// 显式登记的空文件夹同步改名。返回是否执行(非法/同名→false)。
  Future<bool> renameFolder(String from, String to) async {
    final src = normalizeFolderPath(from);
    final dst = normalizeFolderPath(to);
    if (src.isEmpty || dst.isEmpty || src == dst) return false;
    for (final n in store.notes.values) {
      if (n.deleted) continue;
      final moved = remapFolderPrefix(n.folder, src, dst);
      if (moved != n.folder) {
        await editNote(n.id, folder: moved);
      }
    }
    final folders = store.folders
        .map((f) => remapFolderPrefix(f, src, dst))
        .toSet()
        .toList();
    await store.setFolders(folders);
    await flushIdle();
    return true;
  }

  /// 图片上传(B4 契约 2):raw bytes → `PUT /api/sync/blobs/{sha}?image=1`
  /// (server 以 image 旗标 opt-in 魔数校验)。成功返回 sha256(小写),
  /// 失败返回 null 并把一句原因写进 state.error。离线/未配对拒绝。
  Future<String?> uploadImage(Uint8List bytes) async {
    final config = await _config();
    if (config == null) {
      state = state.copyWith(error: '未连接服务器,无法上传图片。');
      return null;
    }
    final hash = sha256Hex(bytes);
    final result = await client.putBlob(
        config.server, config.deviceToken, hash, bytes,
        image: true);
    switch (result) {
      case BlobPutOk():
        return hash;
      case BlobPutRejected(:final message):
        state = state.copyWith(error: '图片上传失败:$message');
        return null;
      case BlobPutUnreachable(:final message):
        state = state.copyWith(error: '图片上传失败,$message。');
        return null;
    }
  }

  /// 版本历史列表(B4 契约 3)。离线/未配对 → VersionsRejected(一句原因)。
  Future<VersionsResult> fetchVersions(String noteId) async {
    final config = await _config();
    if (config == null) {
      return const VersionsRejected('未连接服务器,无法查看版本历史。');
    }
    return client.fetchVersions(config.server, config.deviceToken, noteId);
  }

  /// 恢复历史版本:服务端以快照生成**新 rev**,走既有 CAS/冲突流程。
  /// 先排空本地待推(避免本地旧编辑覆盖恢复结果),恢复成功后再拉一次
  /// 增量让三端 rev 收敛。返回是否成功。
  Future<bool> restoreVersion(String noteId, int rev) async {
    final config = await _config();
    if (config == null) {
      state = state.copyWith(error: '未连接服务器,无法恢复版本。');
      return false;
    }
    await sync();
    final result = await client.restoreVersion(
        config.server, config.deviceToken, noteId, rev);
    switch (result) {
      case NotePutOk():
        await sync();
        state = state.copyWith(); // 通知 UI
        return true;
      case NotePutConflict():
        await sync();
        state = state.copyWith(error: '恢复遇冲突,已同步最新状态,请重试。');
        return false;
      case NotePutRejected(:final message):
        state = state.copyWith(error: '恢复失败:$message');
        return false;
      case NotePutUnreachable(:final message):
        state = state.copyWith(error: '恢复失败,$message。');
        return false;
    }
  }

  // ── 回收站与冲突合并(UI 入口)──────────────────────────────────

  /// 回收站投影:本地墓碑(含本机删除与远端拉回的删除),updatedAt 倒序。
  List<NoteEntry> trashNotes() {
    final list = store.notes.values.where((n) => n.deleted).toList()
      ..sort((a, b) => b.updatedAt.compareTo(a.updatedAt));
    return list;
  }

  /// 冲突副本配对:按标题后缀剥尾,匹配同标题的存活原条目。
  /// 纯本地计算不联网;原条目不存在时 original=null(副本仍可单独保留)。
  List<NoteConflictPair> conflictPairs() {
    final live = visibleNotes();
    final pairs = <NoteConflictPair>[];
    for (final n in live) {
      final String base;
      final bool localDeleted;
      if (n.title.endsWith(kConflictEditSuffix)) {
        base = n.title.substring(
            0, n.title.length - kConflictEditSuffix.length);
        localDeleted = false;
      } else if (n.title.endsWith(kConflictDeleteSuffix)) {
        base = n.title.substring(
            0, n.title.length - kConflictDeleteSuffix.length);
        localDeleted = true;
      } else {
        continue;
      }
      NoteEntry? original;
      for (final cand in live) {
        if (cand.id == n.id || cand.title != base) continue;
        if (original == null || cand.updatedAt > original.updatedAt) {
          original = cand;
        }
      }
      pairs.add(NoteConflictPair(
        copy: n,
        original: original,
        baseTitle: base,
        localDeleted: localDeleted,
      ));
    }
    return pairs;
  }

  /// 冲突合并三选一。全走既有 dirty/outbox CAS 通道,不新造存储语义;
  /// 推送失败时改动保留在本地,等下次 sync 重试,不丢数据。
  Future<void> resolveConflict(
    NoteConflictPair pair,
    ConflictResolution resolution,
  ) async {
    var copy = store.entry(pair.copy.id);
    if (copy == null || copy.deleted) return;
    // 外置副本正文先拉回——否则 keepLocal 会用空正文覆盖原条目。
    final config = await _config();
    if (config != null && copy.bodyExternal) {
      await _fetchExternalBody(config, copy.id);
      copy = store.entry(pair.copy.id);
      if (copy == null || copy.deleted) return;
    }
    switch (resolution) {
      case ConflictResolution.keepBoth:
        // 副本转正:剥掉后缀,两条笔记都保留。
        await editNote(copy.id, title: pair.baseTitle);
        await flushIdle();
      case ConflictResolution.keepServer:
        // 原条目已是服务器版:丢弃副本即可。
        await deleteNote(copy.id);
        await flushIdle();
      case ConflictResolution.keepLocal:
        final original = pair.original == null
            ? null
            : store.entry(pair.original!.id);
        if (original == null || original.deleted) {
          // 原条目不在了:副本直接转正(不覆盖任何人)。
          await editNote(copy.id, title: pair.baseTitle);
        } else if (copy.bodyExternal && copy.body.isEmpty) {
          state = state.copyWith(error: '副本正文尚未拉回,请稍后重试。');
          return;
        } else if (pair.localDeleted) {
          // 本机当时的意图是删除:重新删原条目,副本完成使命。
          await deleteNote(original.id);
          await deleteNote(copy.id);
        } else {
          await editNote(original.id,
              title: pair.baseTitle, body: copy.body, tags: copy.tags);
          await deleteNote(copy.id);
        }
        await flushIdle();
    }
  }

  /// 恢复墓碑:deleted=false 重新入队推送(CAS baseRev=墓碑 rev)。
  /// 本机发起的删除本地仍保有正文,恢复即完整恢复。服务器墓碑也保留正文
  /// (db.rs note_put deleted 分支),但 sync 对 deleted 行恒不下发正文——
  /// 远端拉回的墓碑本机没有正文,推空正文会抹掉服务器保留的正文,拒绝恢复。
  Future<void> restoreNote(String id) async {
    var entry = store.entry(id);
    if (entry == null || !entry.deleted) return;
    // 外置正文的墓碑:本机留存有 contentHash,先拉回再恢复。
    if (entry.bodyExternal &&
        entry.body.isEmpty &&
        entry.contentHash.isNotEmpty) {
      final config = await _config();
      if (config != null) {
        await _fetchExternalBody(config, id);
        entry = store.entry(id);
        if (entry == null || !entry.deleted) return;
      }
    }
    if (entry.body.isEmpty) {
      state = state.copyWith(error: '正文不在本机,请在电脑端恢复。');
      return;
    }
    final now = DateTime.now().millisecondsSinceEpoch;
    await store.upsert(entry.copyWith(
      deleted: false,
      updatedAt: now,
      mtimeMs: now,
      dirty: true,
    ));
    await _kick(id, now);
  }

  /// 彻底删除(B4):调设备面 `DELETE /api/notes/{id}?hard=1` 真删,
  /// 成功后才本地移除——消除 B1「purge 仅本地、重拉带回墓碑」缺陷。
  /// 前提:墓碑已被服务器接受(dirty=false),否则先同步;离线/未配对
  /// 一律拒绝并给一句原因。返回是否真的移除。
  Future<bool> purgeNote(String id) async {
    var entry = store.entry(id);
    if (entry == null || !entry.deleted) return false;
    if (entry.dirty) {
      await sync();
      entry = store.entry(id);
      if (entry == null) return true;
      if (entry.dirty || !entry.deleted) {
        state = state.copyWith(error: '删除尚未同步,联网后再彻底删除。');
        return false;
      }
    }
    final config = await _config();
    if (config == null) {
      state = state.copyWith(error: '未连接服务器,无法彻底删除。');
      return false;
    }
    final result =
        await client.deleteNoteHard(config.server, config.deviceToken, id);
    switch (result) {
      case NoteDeleteOk():
        await store.remove(id);
        state = state.copyWith(); // 通知 UI
        return true;
      case NoteDeleteRejected(:final message):
        state = state.copyWith(error: '彻底删除失败:$message');
        return false;
      case NoteDeleteUnreachable(:final message):
        state = state.copyWith(error: '彻底删除失败,$message。');
        return false;
    }
  }

  /// UI 防抖回调(停止输入 1.5s)。
  Future<void> flushIdle() => sync();

  Future<void> _kick(String id, int queuedAt) async {
    await store.enqueue(id, queuedAt: queuedAt);
    state = state.copyWith(); // 通知 UI
    unawaited(sync());
  }

  // ── 排空 outbox ────────────────────────────────────────────────

  /// 推送一条笔记(含 BUG-1 防御):正文 UTF-8 超 [kNoteInlineMaxBytes]
  /// 时先 `PUT /api/sync/blobs/{sha256}` 上传,再发带 contentHash 的小
  /// body——**绝不向 PUT /api/notes/{id} 发 >256KiB body**(会卡死
  /// 整个 qx-server,notes-analyst 2/2 复现)。
  ///
  /// 返回 putNote 结果;blob 上传失败时原样转成对应失败结果。
  Future<NotePutResult> _putEntry(
    QxServerConfig config,
    NoteEntry entry, {
    required int baseRev,
    String? id,
    String? title,
    bool? deleted,
  }) async {
    final putId = id ?? entry.id;
    final putTitle = title ?? entry.title;
    final putDeleted = deleted ?? entry.deleted;
    var contentHash = '';
    String? inlineBody;
    if (!putDeleted) {
      final bytes = utf8.encode(entry.body);
      if (bytes.length > kNoteInlineMaxBytes) {
        final hash = sha256Hex(bytes);
        final up = await client.putBlob(
            config.server, config.deviceToken, hash, bytes);
        switch (up) {
          case BlobPutOk():
            contentHash = hash;
          case BlobPutRejected(:final message):
            return NotePutRejected('大笔记正文上传失败:$message');
          case BlobPutUnreachable(:final message):
            return NotePutUnreachable(message);
        }
      } else {
        inlineBody = entry.body;
      }
    }
    return client.putNote(
      config.server,
      config.deviceToken,
      NotePut(
        id: putId,
        baseRev: baseRev,
        title: putTitle,
        tags: entry.tags,
        body: inlineBody,
        contentHash: contentHash,
        deleted: putDeleted,
        mtimeMs: entry.mtimeMs,
        folder: entry.folder,
        pinned: entry.pinned,
      ),
    );
  }

  Future<void> _flushOutbox(QxServerConfig config) async {
    var guard = 0;
    while (store.outbox.isNotEmpty && guard++ < 100) {
      final head = store.outbox.first;
      final entry = store.entry(head.id);
      if (entry == null) {
        // 指向已不存在的条目(不应发生):出队防卡死。
        await store.dequeue(head.id, queuedAt: head.queuedAt);
        continue;
      }
      final result = await _putEntry(
        config,
        entry,
        // dirty 条目的 rev=基线 rev(上次同步点)
        baseRev: entry.rev,
      );
      switch (result) {
        case NotePutOk(:final rev, :final updatedAt):
          // 外置推送成功时把指纹也记进基线(后续冲突比对不再二次上传)。
          final pushedExternal = !entry.deleted &&
              utf8.encode(entry.body).length > kNoteInlineMaxBytes;
          await store.markSynced(
            entry.id,
            rev: rev,
            updatedAt: updatedAt,
            body: entry.deleted ? '' : entry.body,
            contentHash: pushedExternal ? sha256Hex(utf8.encode(entry.body)) : null,
          );
          await store.dequeue(head.id, queuedAt: head.queuedAt);
          state = state.copyWith(); // 通知 UI
        case NotePutConflict(:final current):
          final resolved = await _resolveConflict(config, entry, current);
          if (resolved) {
            await store.dequeue(head.id, queuedAt: head.queuedAt);
          } else {
            return; // 收敛失败:保留队列,等下次 sync
          }
        case NotePutRejected(:final message):
          // 服务器明确拒绝(凭据失效/形状非法):不能出队也不能空转,
          // 冒泡给 UI,重新配对后手动同步再试。
          state = state.copyWith(syncing: false, error: '推送到服务器被拒:$message');
          return;
        case NotePutUnreachable(:final message):
          // 断网:保留 outbox 下次再试(核心离线场景)。
          state = state.copyWith(syncing: false, error: message);
          return;
      }
    }
  }

  /// 409 冲突收敛(策略见类注释)。返回 true=本地已收敛(出队),
  /// false=收敛失败(保留队列)。
  Future<bool> _resolveConflict(
    QxServerConfig config,
    NoteEntry local,
    ConflictCurrent current,
  ) async {
    // 1) 拉服务端现值:先从增量找,找不到就倒回全量再找一次。
    final serverRow = await _findServerRow(config, local.id);
    if (serverRow == null) {
      state = state.copyWith(
          error: '笔记「${local.title}」冲突,但拿不到服务器版本,已保留本地修改。');
      return false;
    }
    final ourBaseBody = local.syncedBody;
    // 服务端现值:内联取 content;外置行用 contentHash 与本地基线指纹比对
    // (外置没拉回时基线是空串,直接比文本会误判「服务端已改」)。
    var serverBody = serverRow.deleted ? '' : (serverRow.content ?? '');
    var serverExternalUnchanged = false;
    if (!serverRow.deleted &&
        serverRow.content == null &&
        serverRow.contentHash.isNotEmpty) {
      serverExternalUnchanged =
          sha256Hex(utf8.encode(ourBaseBody)) == serverRow.contentHash;
      serverBody = serverExternalUnchanged ? ourBaseBody : '(外置正文)';
    }
    // 外置正文没拉回来时,基线是空串≠服务端内联正文,会被判「服务端已改」——
    // 保守方向(宁复制不覆盖),但先试一下直接按 current.rev 重推,
    // 服务端只是改了 meta 时这条路就够。
    final serverTextChanged = serverBody != ourBaseBody;

    // 2) 服务端正文未动 → 以 current.rev 重推本地。
    if (!serverTextChanged) {
      final retryResult = await _putEntry(
        config,
        local,
        baseRev: current.rev,
      );
      if (retryResult is NotePutOk) {
        await store.markSynced(
          local.id,
          rev: retryResult.rev,
          updatedAt: retryResult.updatedAt,
          body: local.deleted ? '' : local.body,
        );
        return true;
      }
      // 重推仍冲突 → 落到分支 3(另存副本)。
    }

    // 3) 服务端正文已动 → 本地版本另存为新笔记(baseRev=0,全新 id)。
    //    本地正文为空(外置没拉回)时副本无意义,直接接受服务器版。
    final localBodyEmpty = local.bodyExternal && local.body.isEmpty;
    final suffix = local.deleted ? kConflictDeleteSuffix : kConflictEditSuffix;
    if (localBodyEmpty) {
      // 本地没有可保的正文(外置没拉回),直接采用服务器版。
      await store.applyServerRow(serverRow, force: true);
      state = state.copyWith(
          error: '笔记「${local.title}」两端都有改动,已采用服务器版本。');
      return true;
    }
    final dupId = newNoteId();
    final dupTitle = '${local.title.isEmpty ? '未命名' : local.title}$suffix';
    final dupResult = await _putEntry(
      config,
      local,
      baseRev: 0,
      id: dupId,
      title: dupTitle,
      deleted: false, // 副本永远是存活笔记(墓碑不复制)
    );
    if (dupResult is! NotePutOk) {
      state = state.copyWith(
          error: '笔记「${local.title}」冲突,且副本保存失败,本地修改已保留,请稍后重试。');
      return false;
    }
    // 原条目让位给服务器版本(本地修改已另存为副本,force 跳过 dirty 守卫);
    // 副本落库(即使本地想删也存成存活副本)。
    await store.applyServerRow(serverRow, force: true);
    await store.upsert(NoteEntry(
      id: dupId,
      title: dupTitle,
      tags: local.tags,
      body: local.body,
      rev: dupResult.rev,
      deleted: false,
      updatedAt: dupResult.updatedAt,
      mtimeMs: local.mtimeMs,
      folder: local.folder,
      pinned: local.pinned,
      dirty: false,
    ));
    state = state.copyWith(
        error: '笔记「${local.title}」两端都有改动,你的版本已保存为新笔记。');
    return true;
  }

  /// 在增量里找某笔记的服务端行;找不到→倒回 cursor 全量再找一次。
  ///
  /// ⚠ change_log 口径陷阱(sync-integration-test.md §8.4):重放行的
  /// `deleted` 是**行级历史标志**(该行写入时刻),不是键级现状——已删键的
  /// 历史 rev 行仍 deleted=false。所以同一键必须取 **cursor 最大的行**
  /// (last-wins,扫到日志末尾为止,不许首个匹配就返回)。
  Future<SyncChange?> _findServerRow(QxServerConfig config, String id) async {
    Future<SyncChange?> scan(int from) async {
      var c = from;
      var guard = 0;
      SyncChange? found;
      while (guard++ < 100) {
        final result = await client.fetchChanges(
          config.server,
          config.deviceToken,
          cursor: c,
          limit: _batchLimit,
        );
        // 中途失败就把已扫到的最优行带回(增量窗口内已 last-wins)。
        if (result is! ChangesOk) return found;
        for (final row in result.changes) {
          // 只更新不返回:后面的行 cursor 更大,才是键现状。
          if (row.isNote && row.id == id) found = row;
        }
        c = result.cursor;
        if (result.changes.length < _batchLimit) return found;
      }
      return found;
    }

    final found = await scan(store.cursor);
    if (found == null && store.cursor > 0) {
      await store.rewindCursor();
      return scan(0);
    }
    return found;
  }

  /// 换绑/清除服务器时调用:本地缓存与队列全部作废。
  Future<void> resetForServerChange() async {
    _poll?.cancel();
    _failStreak = 0;
    await store.clearAll();
    state = const NotesState();
    await _bootstrap();
  }

  /// UI 直接判断「有没有服务器」用(列表引导态/FAB)。
  bool get hasServer => state.boundServer;

  @override
  void dispose() {
    _poll?.cancel();
    super.dispose();
  }
}

/// 笔记同步控制器 provider。
final notesControllerProvider =
    StateNotifierProvider<NotesController, NotesState>((ref) {
  final controller = NotesController(
    store: ref.watch(notesStoreProvider),
    serverStore: ref.watch(serverStoreProvider),
    client: ref.watch(syncClientProvider),
  );
  // 必须在创建处触发引导:UI 从不 await ready,不 kick 则
  // 笔记页永远停在「还没有连接服务器」(真机 TC-06 实测)。
  controller.warmup();
  return controller;
});

/// NotesStore provider(与 ConnectionsStore 同风格:无参构造,内部懒加载 prefs)。
final notesStoreProvider = Provider<NotesStore>((ref) => NotesStore());

/// 列表投影 provider(监听控制器状态变化重算排序)。
final visibleNotesProvider = Provider<List<NoteEntry>>((ref) {
  ref.watch(notesControllerProvider);
  return ref.watch(notesControllerProvider.notifier).visibleNotes();
});

/// 服务器清除/换绑后让笔记重新绑定（B2）。
///
/// 笔记控制器是惰性的：用户没开过笔记页就不存在，跳过即可。
/// 用 [ProviderContainer] 而非 WidgetRef——配对弹层 pop 之后
/// WidgetRef 已卸载，container 仍是活的。
Future<void> resetNotesForServerChange(ProviderContainer container) async {
  if (!container.exists(notesControllerProvider)) return;
  await container.read(notesControllerProvider.notifier).resetForServerChange();
}
