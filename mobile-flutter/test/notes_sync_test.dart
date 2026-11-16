import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:qianxun_mobile/data/notes/notes_store.dart';
import 'package:qianxun_mobile/data/notes/sha256.dart';
import 'package:qianxun_mobile/data/server/qx_server_config.dart';
import 'package:qianxun_mobile/data/server/sync_client.dart';
import 'package:qianxun_mobile/features/notes/application/notes_controller.dart';
import 'package:shared_preferences/shared_preferences.dart';

const String server = 'https://srv.test';
const String token = '0123456789abcdef0123456789abcdef';

QxServerConfig testConfig() =>
    const QxServerConfig(server: server, deviceId: 'd-1', deviceToken: token);

Future<void> seedServerConfig() async {
  SharedPreferences.setMockInitialValues({
    'qx.server.v1': jsonEncode(testConfig().toJson()),
  });
}

/// 组装 changes 响应体。
String changesBody(List<Map<String, Object?>> rows, {int cursor = 100}) =>
    jsonEncode({'cursor': cursor, 'changes': rows});

/// 带 charset=utf-8 的响应。教训(round1-④/round2 复踩):package:http 的
/// `http.Response(body, code)` 无 charset 时按 latin1 解码,响应体里的
/// 中文(如 noteRow 的「标题」)直接抛 Contains invalid characters——
/// 凡是可能含中文的 mock 响应一律走这个helper。
http.Response jsonRes(String body, int status) => http.Response(
      body,
      status,
      headers: {'content-type': 'application/json; charset=utf-8'},
    );

Map<String, Object?> noteRow(
  String id, {
  int rev = 1,
  bool deleted = false,
  String title = '标题',
  String? content = '正文',
  String contentHash = '',
  int cursor = 1,
  int updatedAt = 1700000000000,
  int mtimeMs = 1700000000000,
}) =>
    {
      'cursor': cursor,
      'kind': 'note',
      'id': id,
      'rev': rev,
      'deleted': deleted,
      'updatedAt': updatedAt,
      'title': title,
      'tags': <String>[],
      'mtimeMs': mtimeMs,
      'size': content?.length ?? 0,
      'contentHash': contentHash,
      'content': content,
    };

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  // ── sha256 ─────────────────────────────────────────────────────

  group('sha256Hex(FIPS 180-4 向量)', () {
    test('空串', () {
      expect(
        sha256HexOfText(''),
        'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855',
      );
    });
    test('abc', () {
      expect(
        sha256HexOfText('abc'),
        'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad',
      );
    });
    test('448-bit 消息(跨块边界)', () {
      expect(
        sha256HexOfText('abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq'),
        '248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1',
      );
    });
    test('896-bit 消息', () {
      expect(
        sha256HexOfText(
            'abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu'),
        'cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1',
      );
    });
    test('二进制字节', () {
      final bytes = Uint8List.fromList(List<int>.generate(256, (i) => i));
      // 独立口径:python hashlib 预计算(.tmp/probe/sha256_vectors.py)。
      expect(
        sha256Hex(bytes),
        '40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880',
      );
    });
  });

  // ── parseChangesBody ───────────────────────────────────────────

  group('parseChangesBody', () {
    test('note 内联/kv 行/外置行/墓碑', () {
      final (cursor, rows) = parseChangesBody(changesBody([
        noteRow('n1', content: 'hello'),
        {
          'cursor': 2,
          'kind': 'kv',
          'namespace': 'ui',
          'key': 'k',
          'rev': 1,
          'updatedAt': 1,
        },
        noteRow('n2', content: null, contentHash: 'a' * 64),
        noteRow('n3', deleted: true, content: null),
      ]));
      expect(cursor, 100);
      expect(rows.length, 4);
      expect(rows[0].isNote, isTrue);
      expect(rows[0].content, 'hello');
      expect(rows[1].isNote, isFalse);
      expect(rows[2].contentExternal, isTrue);
      expect(rows[3].deleted, isTrue);
    });
    test('缺 cursor 抛 FormatException', () {
      expect(
        () => parseChangesBody(jsonEncode({'changes': []})),
        throwsFormatException,
      );
    });
    test('缺 changes 抛 FormatException', () {
      expect(
        () => parseChangesBody(jsonEncode({'cursor': 1})),
        throwsFormatException,
      );
    });
    test('坏条目跳过', () {
      final (cursor, rows) = parseChangesBody(
        jsonEncode({'cursor': 5, 'changes': [null, 42, {'kind': ''}]}),
      );
      expect(cursor, 5);
      expect(rows, isEmpty);
    });
  });

  // ── NotePut 字段名契约 ─────────────────────────────────────────

  test('NotePut.toJson 用 body 字段(非 content),camelCase', () {
    const put = NotePut(
      id: 'n1',
      baseRev: 3,
      title: 't',
      tags: ['a'],
      body: 'b',
      mtimeMs: 42,
    );
    final json = put.toJson();
    expect(json['baseRev'], 3);
    expect(json['body'], 'b');
    expect(json['mtimeMs'], 42);
    expect(json.containsKey('content'), isFalse);
  });

  // ── NotesStore ─────────────────────────────────────────────────

  group('NotesStore', () {
    late NotesStore store;

    setUp(() {
      SharedPreferences.setMockInitialValues({});
      store = NotesStore();
    });

    test('upsert + json roundtrip(含 dirty 的 syncedBody)', () async {
      await store.load();
      const entry = NoteEntry(
        id: 'n1',
        title: 't',
        tags: ['dev:d1'],
        body: 'local edit',
        rev: 2,
        deleted: false,
        updatedAt: 10,
        mtimeMs: 10,
        dirty: true,
        syncedBody: 'server text',
      );
      await store.upsert(entry);
      expect(store.entry('n1')!.deviceTag, 'dev:d1');

      final store2 = NotesStore();
      await store2.load();
      final restored = store2.entry('n1')!;
      expect(restored.body, 'local edit');
      expect(restored.syncedBody, 'server text');
      expect(restored.dirty, isTrue);
    });

    test('applyServerRow:dirty 跳过、旧 rev 跳过、内联覆盖', () async {
      await store.load();
      final now = DateTime.now().millisecondsSinceEpoch;
      await store.upsert(NoteEntry(
        id: 'dirty',
        title: 'x',
        tags: const [],
        body: 'local',
        rev: 1,
        deleted: false,
        updatedAt: now,
        mtimeMs: now,
        dirty: true,
      ));
      await store.upsert(NoteEntry(
        id: 'clean',
        title: 'x',
        tags: const [],
        body: 'old',
        rev: 5,
        deleted: false,
        updatedAt: now,
        mtimeMs: now,
      ));
      // dirty 不落
      expect(
        await store.applyServerRow(
            SyncChange.fromJson(noteRow('dirty', rev: 9, content: 'srv'))),
        isFalse,
      );
      // 旧 rev 不落
      expect(
        await store.applyServerRow(
            SyncChange.fromJson(noteRow('clean', rev: 4, content: 'srv'))),
        isFalse,
      );
      // 新 rev 覆盖
      expect(
        await store.applyServerRow(
            SyncChange.fromJson(noteRow('clean', rev: 6, content: 'srv'))),
        isTrue,
      );
      expect(store.entry('clean')!.body, 'srv');
      expect(store.entry('clean')!.syncedBody, 'srv');
      // kv 行不落
      expect(
        await store.applyServerRow(SyncChange.fromJson({
          'cursor': 3,
          'kind': 'kv',
          'namespace': 'ui',
          'key': 'k',
          'rev': 1,
          'updatedAt': 1,
        })),
        isFalse,
      );
    });

    test('cursor 前进/倒回 + enqueue/dequeue 防误删', () async {
      await store.load();
      await store.advanceCursor(10);
      expect(store.cursor, 10);
      await store.advanceCursor(8); // 不回退
      expect(store.cursor, 10);
      await store.rewindCursor();
      expect(store.cursor, 0);

      await store.enqueue('a', queuedAt: 1);
      await store.enqueue('a', queuedAt: 2); // 同 id 只留最新
      expect(store.outbox.length, 1);
      expect(store.outbox.first.queuedAt, 2);
      await store.dequeue('a', queuedAt: 999); // 不匹配不出队
      expect(store.outbox.length, 1);
      await store.dequeue('a', queuedAt: 2);
      expect(store.outbox, isEmpty);
    });

    test('clearAll 连 outbox 一起清', () async {
      await store.load();
      await store.enqueue('x', queuedAt: 1);
      await store.clearAll();
      expect(store.outbox, isEmpty);
      expect(store.notes, isEmpty);
      final store2 = NotesStore();
      await store2.load();
      expect(store2.cursor, 0);
      expect(store2.outbox, isEmpty);
    });
  });

  // ── SyncClient(MockClient)─────────────────────────────────────

  group('SyncClient', () {
    test('fetchChanges 200:路径+query 携 token/cursor/limit', () async {
      Uri? seen;
      final client = SyncClient(
        client: MockClient((req) async {
          seen = req.url;
          return http.Response(changesBody([]), 200);
        }),
      );
      final result = await client.fetchChanges(server, token,
          cursor: 7, limit: 50);
      expect(result, isA<ChangesOk>());
      expect(seen!.path, '/api/sync/changes');
      expect(seen!.queryParameters['token'], token);
      expect(seen!.queryParameters['cursor'], '7');
      expect(seen!.queryParameters['limit'], '50');
    });

    test('fetchChanges 401 → SyncAuthFailed;坏 JSON → SyncBadReply',
        () async {
      final client = SyncClient(
        client: MockClient((req) async {
          if (req.url.queryParameters['cursor'] == '401') {
            return http.Response('denied', 401);
          }
          return http.Response('<html>not json</html>', 200);
        }),
      );
      expect(
        await client.fetchChanges(server, token, cursor: 401),
        isA<SyncAuthFailed>(),
      );
      expect(
        await client.fetchChanges(server, token, cursor: 0),
        isA<SyncBadReply>(),
      );
    });

    test('putNote 200 → NotePutOk;409 → NotePutConflict;400 → Rejected',
        () async {
      final bodies = <Map<String, Object?>>[];
      final client = SyncClient(
        client: MockClient((req) async {
          bodies.add(jsonDecode(req.body) as Map<String, Object?>);
          expect(req.method, 'PUT');
          expect(req.headers['content-type'], contains('application/json'));
          if (req.url.path.endsWith('/n-conflict')) {
            return http.Response(
              jsonEncode({
                'error': 'conflict',
                'current': {'rev': 5, 'updatedAt': 99, 'contentHash': 'h'},
              }),
              409,
            );
          }
          if (req.url.path.endsWith('/n-bad')) {
            return http.Response(jsonEncode({'error': 'bad id'}), 400);
          }
          return http.Response(
            jsonEncode({'rev': 6, 'updatedAt': 1234}),
            200,
          );
        }),
      );
      final ok = await client.putNote(
        server,
        token,
        const NotePut(
          id: 'n-ok',
          baseRev: 5,
          title: 't',
          tags: [],
          body: 'b',
          mtimeMs: 1,
        ),
      );
      expect(ok, isA<NotePutOk>());
      expect((ok as NotePutOk).rev, 6);
      expect(bodies.first['baseRev'], 5);
      expect(bodies.first['body'], 'b');

      final conflict = await client.putNote(
        server,
        token,
        const NotePut(
          id: 'n-conflict',
          baseRev: 5,
          title: 't',
          tags: [],
          body: 'b',
          mtimeMs: 1,
        ),
      );
      expect(conflict, isA<NotePutConflict>());
      expect((conflict as NotePutConflict).current.rev, 5);

      final rejected = await client.putNote(
        server,
        token,
        const NotePut(
          id: 'n-bad',
          baseRev: 0,
          title: 't',
          tags: [],
          body: 'b',
          mtimeMs: 1,
        ),
      );
      expect(rejected, isA<NotePutRejected>());
      expect((rejected as NotePutRejected).message, 'bad id');
    });

    test('fetchBlob:非法指纹不发请求;200 返回 bytes;404 → Missing',
        () async {
      var requests = 0;
      const blobId = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
      final client = SyncClient(
        client: MockClient((req) async {
          requests++;
          expect(req.url.path, '/api/sync/blobs/$blobId');
          if (req.url.path.endsWith(blobId)) {
            return http.Response('hello', 200);
          }
          return http.Response('nope', 404);
        }),
      );
      expect(
        await client.fetchBlob(server, token, 'zz'),
        isA<BlobUnreachable>(),
      );
      expect(requests, 0);
      final ok =
          await client.fetchBlob(server, token, 'A' * 64); // 大写也收
      expect(ok, isA<BlobOk>());
      expect(requests, 1);
    });
  });

  // ── NotesController 端到端 ─────────────────────────────────────

  group('NotesController', () {
    test('新建→推送→服务端可见(markSynced)', () async {
      await seedServerConfig();
      final puts = <http.Request>[];
      final controller = NotesController(
        store: NotesStore(),
        serverStore: QxServerStore(),
        client: SyncClient(
          client: MockClient((req) async {
            if (req.url.path == '/api/sync/changes') {
              return http.Response(changesBody([]), 200);
            }
            puts.add(req);
            return http.Response(
              jsonEncode({'rev': 1, 'updatedAt': 111}),
              200,
            );
          }),
        ),
      );
      addTearDown(controller.dispose);
      await controller.ready;
      final entry = await controller.createNote(title: '购物', body: '牛奶');
      await controller.ready; // 排空 outbox(createNote 里 unawaited sync)
      // 给 unawaited(sync) 一点时间落地。
      for (var i = 0; i < 10 && puts.isEmpty; i++) {
        await Future<void>.delayed(const Duration(milliseconds: 5));
      }
      expect(puts, hasLength(1));
      expect(puts.first.url.path, '/api/notes/${entry.id}');
      final body = jsonDecode(puts.first.body) as Map<String, Object?>;
      expect(body['title'], '购物');
      expect(body['body'], '牛奶');
      expect(body['baseRev'], 0);
      final stored = controller.store.entry(entry.id)!;
      expect(stored.dirty, isFalse);
      expect(stored.rev, 1);
    });

    test('不 await ready 也能完成引导(真机 TC-06 抓到的 kick 缺失 bug)', () async {
      await seedServerConfig();
      var requests = 0;
      final controller = NotesController(
        store: NotesStore(),
        serverStore: QxServerStore(),
        client: SyncClient(
          client: MockClient((req) async {
            requests++;
            return jsonRes(changesBody([]), 200);
          }),
        ),
      );
      addTearDown(controller.dispose);
      // 关键差异:绝不触碰 ready,只走 UI 实际会走的路径(warmup+sync)。
      controller.warmup();
      await controller.sync();
      expect(controller.state.boundServer, isTrue);
      expect(requests, greaterThanOrEqualTo(1));
    });

    test('断网暂存→恢复后排空(离线队列)', () async {
      await seedServerConfig();
      var down = true;
      final controller = NotesController(
        store: NotesStore(),
        serverStore: QxServerStore(),
        client: SyncClient(
          client: MockClient((req) async {
            if (down) throw http.ClientException('network down');
            if (req.url.path == '/api/sync/changes') {
              return http.Response(changesBody([]), 200);
            }
            return http.Response(
              jsonEncode({'rev': 1, 'updatedAt': 1}),
              200,
            );
          }),
        ),
      );
      addTearDown(controller.dispose);
      await controller.ready;
      final entry = await controller.createNote(title: '离线笔记');
      await Future<void>.delayed(const Duration(milliseconds: 30));
      expect(controller.store.isQueued(entry.id), isTrue);
      expect(controller.store.entry(entry.id)!.dirty, isTrue);

      down = false;
      await controller.sync();
      expect(controller.store.isQueued(entry.id), isFalse);
      expect(controller.store.entry(entry.id)!.dirty, isFalse);
    });

    test('冲突:服务端正文未动→以 current.rev 重推成功', () async {
      await seedServerConfig();
      final puts = <http.Request>[]; // 按序记录 PUT /api/notes/*
      var pullCount = 0;
      final controller = NotesController(
        store: NotesStore(),
        serverStore: QxServerStore(),
        client: SyncClient(
          client: MockClient((req) async {
            if (req.url.path == '/api/sync/changes') {
              pullCount++;
              if (pullCount == 1) {
                // bootstrap 全量:空(基线由测试显式落)。
                return http.Response(changesBody([]), 200);
              }
              // 冲突收敛时的服务端行扫描:正文与本地基线一致,只动了 meta。
              return jsonRes(
                changesBody([noteRow('n1', rev: 6, content: '')]),
                200,
              );
            }
            puts.add(req);
            final body = jsonDecode(req.body) as Map<String, Object?>;
            final baseRev = (body['baseRev'] as num).toInt();
            // 服务端 current=rev6:基线 rev5 过期 → 409;以 6 重推 → 200。
            if (baseRev < 6) {
              return http.Response(
                jsonEncode({
                  'error': 'conflict',
                  'current': {'rev': 6, 'updatedAt': 9, 'contentHash': 'h'},
                }),
                409,
              );
            }
            return http.Response(
              jsonEncode({'rev': 7, 'updatedAt': 10}),
              200,
            );
          }),
        ),
      );
      addTearDown(controller.dispose);
      await controller.ready;
      // 本地条目基线 rev5(服务端已悄悄涨到 rev6)。
      await controller.store.applyServerRow(
          SyncChange.fromJson(noteRow('n1', rev: 5, content: '')));
      await controller.editNote('n1', body: 'local edit');
      await controller.sync();
      expect(puts.length, 2);
      final last = jsonDecode(puts.last.body) as Map<String, Object?>;
      expect(last['baseRev'], 6);
      expect(controller.store.entry('n1')!.rev, 7);
      expect(controller.store.entry('n1')!.dirty, isFalse);
      expect(controller.store.outbox, isEmpty);
    });

    test('冲突:服务端正文已动→本地另存副本,原条目接受服务端版', () async {
      await seedServerConfig();
      final puts = <http.Request>[];
      var pullCount = 0;
      final controller = NotesController(
        store: NotesStore(),
        serverStore: QxServerStore(),
        client: SyncClient(
          client: MockClient((req) async {
            if (req.url.path == '/api/sync/changes') {
              pullCount++;
              if (pullCount == 1) {
                return http.Response(changesBody([]), 200);
              }
              // 冲突扫描:服务端正文已被另一端改掉。
              return jsonRes(
                changesBody(
                    [noteRow('n1', rev: 6, content: 'server new text')]),
                200,
              );
            }
            puts.add(req);
            final body = jsonDecode(req.body) as Map<String, Object?>;
            final baseRev = (body['baseRev'] as num).toInt();
            // 副本 = 全新 id,baseRev=0 → 直接接受;基线过期 → 409。
            if (baseRev == 0) {
              return http.Response(
                jsonEncode({'rev': 1, 'updatedAt': 2}),
                200,
              );
            }
            return http.Response(
              jsonEncode({
                'error': 'conflict',
                'current': {'rev': 6, 'updatedAt': 9, 'contentHash': 'h'},
              }),
              409,
            );
          }),
        ),
      );
      addTearDown(controller.dispose);
      await controller.ready;
      await controller.store.applyServerRow(
          SyncChange.fromJson(noteRow('n1', rev: 5, content: 'base text')));
      await controller.editNote('n1', body: 'my local text');
      await controller.sync();

      // 两次 PUT:原条目(409)+ 副本(baseRev=0)。
      expect(puts.length, 2);
      final dupBody =
          jsonDecode(puts.last.body) as Map<String, Object?>;
      expect(dupBody['baseRev'], 0);
      expect(dupBody['body'], 'my local text');
      expect((dupBody['title'] as String), contains('(本机修改)'));
      // 原条目接受服务端版(rev6 > 本地基线 rev5),副本落库。
      expect(controller.store.entry('n1')!.body, 'server new text');
      expect(controller.store.entry('n1')!.rev, 6);
      expect(controller.store.outbox, isEmpty);
      final dupId = puts.last.url.pathSegments.last;
      expect(dupId, isNot('n1'));
      expect(controller.store.entry(dupId), isNotNull);
    });

    test('重放口径:pull 按序 last-wins,墓碑(末行)覆盖历史 alive 行', () async {
      // change_log 陷阱(sync-integration-test.md §8.4):已删键的历史 rev 行
      // 仍 deleted=false;_pull 逐行按 cursor 序应用,键现状=cursor 最大行。
      await seedServerConfig();
      final controller = NotesController(
        store: NotesStore(),
        serverStore: QxServerStore(),
        client: SyncClient(
          client: MockClient((req) async {
            return jsonRes(
              changesBody([
                noteRow('n1', rev: 1, content: 'v1', cursor: 1),
                noteRow('n1', rev: 2, content: 'v2', cursor: 2),
                noteRow('n1', rev: 3, deleted: true, content: null, cursor: 3),
              ]),
              200,
            );
          }),
        ),
      );
      addTearDown(controller.dispose);
      await controller.ready;
      final entry = controller.store.entry('n1')!;
      expect(entry.deleted, isTrue, reason: '键现状由末行(墓碑)决定');
      expect(entry.rev, 3);
      expect(entry.body, isEmpty);
      expect(controller.visibleNotes(), isEmpty);
    });

    test('冲突扫描 last-wins:历史 alive 行+末行墓碑→走副本分支,不复活', () async {
      // 陷阱锁死:首个匹配(rev5 alive,正文==基线)会误判「未动→重推→复活」;
      // last-wins 取末行(rev6 墓碑)→ 已动→副本+原条目删除。
      await seedServerConfig();
      final puts = <http.Request>[];
      var pullCount = 0;
      final controller = NotesController(
        store: NotesStore(),
        serverStore: QxServerStore(),
        client: SyncClient(
          client: MockClient((req) async {
            if (req.url.path == '/api/sync/changes') {
              pullCount++;
              if (pullCount == 1) {
                return http.Response(changesBody([]), 200);
              }
              // 冲突扫描窗口:历史行(正文==基线,alive)+ 末行墓碑。
              return jsonRes(
                changesBody([
                  noteRow('n1', rev: 5, content: 'base', cursor: 10),
                  noteRow('n1',
                      rev: 6, deleted: true, content: null, cursor: 11),
                ]),
                200,
              );
            }
            puts.add(req);
            final body = jsonDecode(req.body) as Map<String, Object?>;
            final baseRev = (body['baseRev'] as num).toInt();
            if (baseRev == 0) {
              // 副本(全新 id)直接接受。
              return http.Response(
                jsonEncode({'rev': 1, 'updatedAt': 2}),
                200,
              );
            }
            // 基线 rev5 过期(服务端已是 rev6 墓碑)→ 409。
            return http.Response(
              jsonEncode({
                'error': 'conflict',
                'current': {'rev': 6, 'updatedAt': 9, 'contentHash': ''},
              }),
              409,
            );
          }),
        ),
      );
      addTearDown(controller.dispose);
      await controller.ready;
      await controller.store.applyServerRow(
          SyncChange.fromJson(noteRow('n1', rev: 5, content: 'base')));
      await controller.editNote('n1', body: 'my local text');
      await controller.sync();

      // 两次 PUT:原条目 409 + 副本 baseRev=0;不应出现 baseRev=6 的「重推复活」。
      expect(puts.length, 2);
      expect(
        (jsonDecode(puts.first.body) as Map<String, Object?>)['baseRev'],
        5,
      );
      final dupBody = jsonDecode(puts.last.body) as Map<String, Object?>;
      expect(dupBody['baseRev'], 0);
      expect(dupBody['body'], 'my local text');
      expect((dupBody['title'] as String), contains('(本机修改)'));
      // 原条目让位给服务端墓碑(键现状=末行),不复活。
      final origin = controller.store.entry('n1')!;
      expect(origin.deleted, isTrue);
      expect(origin.rev, 6);
      // 副本落库为存活笔记,本地修改不丢。
      final dupId = puts.last.url.pathSegments.last;
      final dup = controller.store.entry(dupId)!;
      expect(dup.deleted, isFalse);
      expect(dup.body, 'my local text');
      expect(controller.store.outbox, isEmpty);
    });

    test('外置正文:changes 不带 content→拉 blob 校验 sha256', () async {
      await seedServerConfig();
      // 独立口径:python hashlib 预计算(.tmp/probe/sha256_vectors.py)。
      const blobText = 'hello blob';
      const hash =
          'e997afd18e5f6be004fc193aed2c90291e68ab2c7599a62538c935b7fca6ab0f';
      final controller = NotesController(
        store: NotesStore(),
        serverStore: QxServerStore(),
        client: SyncClient(
          client: MockClient((req) async {
            if (req.url.path.startsWith('/api/sync/blobs/')) {
              expect(req.url.path, '/api/sync/blobs/$hash');
              return http.Response(blobText, 200);
            }
            if (req.url.path == '/api/sync/changes') {
              return jsonRes(
                changesBody([
                  noteRow('n2', content: null, contentHash: hash),
                ]),
                200,
              );
            }
            return http.Response(
              jsonEncode({'rev': 1, 'updatedAt': 1}),
              200,
            );
          }),
        ),
      );
      addTearDown(controller.dispose);
      await controller.ready;
      // blob 拉回是异步的(在 sync 内 await,ready 已含)。
      final entry = controller.store.entry('n2')!;
      expect(entry.body, blobText);
      expect(entry.bodyExternal, isFalse);
    });

    test('kv 行被自滤,不进笔记列表', () async {
      await seedServerConfig();
      final controller = NotesController(
        store: NotesStore(),
        serverStore: QxServerStore(),
        client: SyncClient(
          client: MockClient((req) async {
            return jsonRes(
              changesBody([
                {
                  'cursor': 1,
                  'kind': 'kv',
                  'namespace': 'ui',
                  'key': 'layout',
                  'rev': 2,
                  'updatedAt': 1,
                },
                noteRow('n3', content: 'real'),
              ]),
              200,
            );
          }),
        ),
      );
      addTearDown(controller.dispose);
      await controller.ready;
      expect(controller.store.notes.keys, ['n3']);
    });

    test('大笔记(>256KiB)经 blob 通道推送,不发大 body(BUG-1)', () async {
      await seedServerConfig();
      // 300KiB 正文:超过 SYNC_INLINE_MAX,必须 blob 外置。
      final bigText = 'x' * (256 * 1024 + 44 * 1024);
      final expectedHash = sha256HexOfText(bigText);
      final blobPuts = <http.Request>[];
      final notePuts = <http.Request>[];
      final controller = NotesController(
        store: NotesStore(),
        serverStore: QxServerStore(),
        client: SyncClient(
          client: MockClient((req) async {
            if (req.url.path.startsWith('/api/sync/blobs/')) {
              blobPuts.add(req);
              expect(req.url.path, '/api/sync/blobs/$expectedHash');
              expect(req.headers['content-type'],
                  contains('application/octet-stream'));
              return http.Response(jsonEncode({'ok': true}), 200);
            }
            if (req.url.path.startsWith('/api/notes/')) {
              notePuts.add(req);
              return http.Response(
                jsonEncode({'rev': 1, 'updatedAt': 5}),
                200,
              );
            }
            // changes:bootstrap 全量空。
            return http.Response(changesBody([]), 200);
          }),
        ),
      );
      addTearDown(controller.dispose);
      await controller.ready;
      final entry = await controller.createNote(title: 'big', body: bigText);
      await controller.sync();

      // 一次 blob PUT + 一次小 note PUT,body 里没有正文,只有 contentHash。
      expect(blobPuts, hasLength(1));
      expect(blobPuts.single.bodyBytes, hasLength(utf8.encode(bigText).length));
      expect(notePuts, hasLength(1));
      final noteBody = jsonDecode(notePuts.single.body) as Map<String, Object?>;
      expect(noteBody['contentHash'], expectedHash);
      expect(noteBody.containsKey('body'), isFalse,
          reason: 'BUG-1:>256KiB body 会卡死 qx-server,绝不能随 note PUT 发');
      // 推送完成后本地仍是完整正文(外置只影响传输,不影响本地缓存)。
      final synced = controller.store.entry(entry.id)!;
      expect(synced.body, bigText);
      expect(synced.dirty, isFalse);
      expect(synced.contentHash, expectedHash);
      expect(controller.store.outbox, isEmpty);
    });

    test('另一端的大笔记:外置行→blob 拉回物化正文', () async {
      await seedServerConfig();
      final bigText = 'y' * (256 * 1024 + 10 * 1024);
      final expectedHash = sha256HexOfText(bigText);
      final controller = NotesController(
        store: NotesStore(),
        serverStore: QxServerStore(),
        client: SyncClient(
          client: MockClient((req) async {
            if (req.url.path.startsWith('/api/sync/blobs/')) {
              expect(req.url.path, '/api/sync/blobs/$expectedHash');
              return http.Response(bigText, 200);
            }
            return jsonRes(
              changesBody([
                noteRow('nbig',
                    rev: 2, content: null, contentHash: expectedHash),
              ]),
              200,
            );
          }),
        ),
      );
      addTearDown(controller.dispose);
      await controller.ready;
      final entry = controller.store.entry('nbig')!;
      expect(entry.body, bigText);
      expect(entry.bodyExternal, isFalse);
      expect(entry.contentHash, expectedHash);
    });
  });

  // ── B1:tags 契约兼容(数组+字符串)─────────────────────────────

  group('SyncChange.tags 兼容数组与字符串(镜像 PC remote_tags)', () {
    test('数组形态:跳过非串元素', () {
      expect(SyncChange.fromJson({'tags': ['a', 1, 'b']}).tags, ['a', 'b']);
    });
    test('字符串形态:JSON 数组字符串→解析', () {
      expect(SyncChange.fromJson({'tags': '["a","b"]'}).tags, ['a', 'b']);
      expect(SyncChange.fromJson({'tags': '[]'}).tags, isEmpty);
    });
    test('字符串形态混合元素→空(Rust Vec<String> 整串失败语义)', () {
      expect(SyncChange.fromJson({'tags': '["a",1]'}).tags, isEmpty);
    });
    test('非法 JSON/数字/缺省→空,不阻断同步', () {
      expect(SyncChange.fromJson({'tags': 'not json'}).tags, isEmpty);
      expect(SyncChange.fromJson({'tags': 42}).tags, isEmpty);
      expect(SyncChange.fromJson({}).tags, isEmpty);
    });
    test('parseChangesBody:字符串 tags 行正常解析', () {
      final row = noteRow('n1');
      row['tags'] = '["work"]';
      final (_, rows) = parseChangesBody(changesBody([row]));
      expect(rows.single.tags, ['work']);
    });
    test('拉取链路:旧服务端字符串 tags→本地归一为数组', () async {
      await seedServerConfig();
      final row = noteRow('n1');
      row['tags'] = '["work","dev:d-1"]';
      final controller = NotesController(
        store: NotesStore(),
        serverStore: QxServerStore(),
        client: SyncClient(
          client: MockClient((req) async => jsonRes(changesBody([row]), 200)),
        ),
      );
      addTearDown(controller.dispose);
      await controller.ready;
      expect(controller.store.entry('n1')!.tags, ['work', 'dev:d-1']);
    });
  });

  // ── B1:回收站与冲突合并 ────────────────────────────────────────

  group('回收站与冲突合并', () {
    /// 全接受 PUT 的 mock:rev=10/updatedAt=999;changes 恒空。
    NotesController acceptingController(List<http.Request> puts) {
      final controller = NotesController(
        store: NotesStore(),
        serverStore: QxServerStore(),
        client: SyncClient(
          client: MockClient((req) async {
            if (req.url.path.startsWith('/api/notes/')) {
              puts.add(req);
              return http.Response(
                jsonEncode({'rev': 10, 'updatedAt': 999}),
                200,
              );
            }
            return http.Response(changesBody([]), 200);
          }),
        ),
      );
      addTearDown(controller.dispose);
      return controller;
    }

    NoteEntry seedEntry(
      String id, {
      required String title,
      String body = '',
      int rev = 1,
      bool deleted = false,
      bool dirty = false,
      int updatedAt = 100,
    }) =>
        NoteEntry(
          id: id,
          title: title,
          tags: const [],
          body: body,
          rev: rev,
          deleted: deleted,
          updatedAt: updatedAt,
          mtimeMs: updatedAt,
          dirty: dirty,
        );

    test('conflictPairs:后缀剥尾配对,孤儿副本 original=null', () async {
      await seedServerConfig();
      final controller = acceptingController([]);
      await controller.ready;
      await controller.store.upsert(seedEntry('n1', title: 'foo', rev: 3));
      await controller.store.upsert(
          seedEntry('n2', title: 'foo(本机修改)', rev: 1, updatedAt: 200));
      await controller.store
          .upsert(seedEntry('n3', title: 'bar(本机删除未生效)', updatedAt: 300));
      await controller.store.upsert(seedEntry('n4', title: '普通笔记'));

      final pairs = controller.conflictPairs();
      expect(pairs.length, 2);
      final edit = pairs.firstWhere((p) => p.copy.id == 'n2');
      expect(edit.baseTitle, 'foo');
      expect(edit.original!.id, 'n1');
      expect(edit.localDeleted, isFalse);
      final del = pairs.firstWhere((p) => p.copy.id == 'n3');
      expect(del.baseTitle, 'bar');
      expect(del.original, isNull);
      expect(del.localDeleted, isTrue);
    });

    test('resolveConflict keepLocal:原条目改为本机版,副本进回收站', () async {
      await seedServerConfig();
      final puts = <http.Request>[];
      final controller = acceptingController(puts);
      await controller.ready;
      await controller.store
          .upsert(seedEntry('n1', title: 'foo', body: 'server text', rev: 3));
      await controller.store.upsert(seedEntry('n2',
          title: 'foo(本机修改)', body: 'local text', updatedAt: 200));

      final pair = controller.conflictPairs().single;
      await controller.resolveConflict(pair, ConflictResolution.keepLocal);

      final original = controller.store.entry('n1')!;
      expect(original.title, 'foo');
      expect(original.body, 'local text');
      expect(original.deleted, isFalse);
      expect(original.dirty, isFalse); // 推送成功
      final copy = controller.store.entry('n2')!;
      expect(copy.deleted, isTrue);
      expect(copy.dirty, isFalse);
      // 两条 PUT:原条目(存活+本机正文)与副本(墓碑)。
      expect(puts.length, 2);
      final putOriginal = jsonDecode(
              puts.firstWhere((r) => r.url.pathSegments.last == 'n1').body)
          as Map<String, Object?>;
      expect(putOriginal['body'], 'local text');
      expect(putOriginal['deleted'], false);
      final putCopy = jsonDecode(
              puts.firstWhere((r) => r.url.pathSegments.last == 'n2').body)
          as Map<String, Object?>;
      expect(putCopy['deleted'], true);
    });

    test('resolveConflict keepServer:副本进回收站,原条目不动', () async {
      await seedServerConfig();
      final controller = acceptingController([]);
      await controller.ready;
      await controller.store
          .upsert(seedEntry('n1', title: 'foo', body: 'server text', rev: 3));
      await controller.store.upsert(seedEntry('n2',
          title: 'foo(本机修改)', body: 'local text', updatedAt: 200));

      final pair = controller.conflictPairs().single;
      await controller.resolveConflict(pair, ConflictResolution.keepServer);

      expect(controller.store.entry('n1')!.body, 'server text');
      expect(controller.store.entry('n1')!.dirty, isFalse);
      expect(controller.store.entry('n2')!.deleted, isTrue);
    });

    test('resolveConflict keepBoth:副本剥后缀转正,两条都存活', () async {
      await seedServerConfig();
      final controller = acceptingController([]);
      await controller.ready;
      await controller.store
          .upsert(seedEntry('n1', title: 'foo', body: 'server text', rev: 3));
      await controller.store.upsert(seedEntry('n2',
          title: 'foo(本机修改)', body: 'local text', updatedAt: 200));

      final pair = controller.conflictPairs().single;
      await controller.resolveConflict(pair, ConflictResolution.keepBoth);

      expect(controller.store.entry('n1')!.deleted, isFalse);
      final copy = controller.store.entry('n2')!;
      expect(copy.title, 'foo');
      expect(copy.body, 'local text');
      expect(copy.deleted, isFalse);
      expect(controller.conflictPairs(), isEmpty);
    });

    test('resolveConflict keepLocal(删除未生效):重新删原条目+副本', () async {
      await seedServerConfig();
      final controller = acceptingController([]);
      await controller.ready;
      await controller.store
          .upsert(seedEntry('n1', title: 'foo', body: 'server text', rev: 3));
      await controller.store.upsert(seedEntry('n2',
          title: 'foo(本机删除未生效)', body: 'local text', updatedAt: 200));

      final pair = controller.conflictPairs().single;
      expect(pair.localDeleted, isTrue);
      await controller.resolveConflict(pair, ConflictResolution.keepLocal);

      expect(controller.store.entry('n1')!.deleted, isTrue);
      expect(controller.store.entry('n2')!.deleted, isTrue);
      expect(controller.visibleNotes(), isEmpty);
    });

    test('restoreNote:墓碑复活推送 deleted=false,本机删除的正文完整恢复',
        () async {
      await seedServerConfig();
      final puts = <http.Request>[];
      final controller = acceptingController(puts);
      await controller.ready;
      // 本机发起的删除:markSynced 不清正文,本地仍保有。
      await controller.store.upsert(seedEntry('n1',
          title: 'foo', body: 'kept body', rev: 2, deleted: true));

      await controller.restoreNote('n1');
      await controller.sync();

      final entry = controller.store.entry('n1')!;
      expect(entry.deleted, isFalse);
      expect(entry.body, 'kept body');
      expect(entry.dirty, isFalse); // 推送成功
      final put = jsonDecode(puts.single.body) as Map<String, Object?>;
      expect(put['deleted'], false);
      expect(put['baseRev'], 2);
      expect(put['body'], 'kept body');
      expect(controller.trashNotes(), isEmpty);
    });

    test('restoreNote:远端墓碑无正文,拒绝推空正文抹掉服务器保留正文',
        () async {
      await seedServerConfig();
      final puts = <http.Request>[];
      final controller = acceptingController(puts);
      await controller.ready;
      // 远端拉回的墓碑:sync 对 deleted 行恒不下发正文,本机 body 为空。
      await controller.store.upsert(seedEntry('n1',
          title: 'foo', body: '', rev: 2, deleted: true));

      await controller.restoreNote('n1');

      expect(controller.store.entry('n1')!.deleted, isTrue);
      expect(controller.state.error, '正文不在本机,请在电脑端恢复。');
      expect(puts, isEmpty);
    });

    test('purgeNote:已同步墓碑本地移除', () async {
      await seedServerConfig();
      final controller = acceptingController([]);
      await controller.ready;
      await controller.store
          .upsert(seedEntry('n1', title: 'foo', rev: 2, deleted: true));

      expect(await controller.purgeNote('n1'), isTrue);
      expect(controller.store.entry('n1'), isNull);
      expect(controller.trashNotes(), isEmpty);
    });

    test('purgeNote:离线拒绝移除未同步墓碑(防全量拉回复活)', () async {
      await seedServerConfig();
      final controller = NotesController(
        store: NotesStore(),
        serverStore: QxServerStore(),
        client: SyncClient(
          client: MockClient(
              (req) async => throw http.ClientException('offline')),
        ),
      );
      addTearDown(controller.dispose);
      await controller.ready;
      await controller.store.upsert(seedEntry('n1',
          title: 'foo', rev: 2, deleted: true, dirty: true));
      await controller.store.enqueue('n1', queuedAt: 1);

      expect(await controller.purgeNote('n1'), isFalse);
      expect(controller.store.entry('n1'), isNotNull);
      expect(controller.state.error, isNotNull);
    });

    test('trashNotes:只含墓碑,updatedAt 倒序', () async {
      await seedServerConfig();
      final controller = acceptingController([]);
      await controller.ready;
      await controller.store.upsert(seedEntry('live', title: '存活'));
      await controller.store.upsert(
          seedEntry('t1', title: '旧墓碑', deleted: true, updatedAt: 100));
      await controller.store.upsert(
          seedEntry('t2', title: '新墓碑', deleted: true, updatedAt: 200));

      final trash = controller.trashNotes();
      expect(trash.map((n) => n.id).toList(), ['t2', 't1']);
    });
  });
}
