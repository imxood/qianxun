import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:go_router/go_router.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:qianxun_mobile/app/theme/qx_theme.dart';
import 'package:qianxun_mobile/data/notes/notes_store.dart';
import 'package:qianxun_mobile/data/notes/sha256.dart';
import 'package:qianxun_mobile/data/server/qx_server_config.dart';
import 'package:qianxun_mobile/data/server/sync_client.dart';
import 'package:qianxun_mobile/features/notes/application/blob_refs.dart';
import 'package:qianxun_mobile/features/notes/application/folder_tree.dart';
import 'package:qianxun_mobile/features/notes/application/markdown_format.dart';
import 'package:qianxun_mobile/features/notes/application/notes_controller.dart';
import 'package:qianxun_mobile/features/notes/application/share_intake.dart';
import 'package:qianxun_mobile/features/notes/presentation/note_trash_page.dart';
import 'package:qianxun_mobile/features/notes/presentation/note_versions_page.dart';
import 'package:qianxun_mobile/features/notes/presentation/notes_screen.dart';
import 'package:receive_sharing_intent/receive_sharing_intent.dart';
import 'package:shared_preferences/shared_preferences.dart';

/// B4:folder/pinned 契约、图片 blob 引用、分享解析、版本历史、硬删。
///
/// 纯函数直接单测;协议用 MockClient;控制器用真 NotesController +
/// mock 通道(同 notes_sync_test 形态);widget 只测关键交互。
const server = 'https://srv.test';
const token = '0123456789abcdef0123456789abcdef';
final shaA = 'a' * 64;
final shaB = 'b' * 64;

QxServerConfig testConfig() =>
    const QxServerConfig(server: server, deviceId: 'd-1', deviceToken: token);

void seedServerConfig() {
  SharedPreferences.setMockInitialValues({
    'qx.server.v1': jsonEncode(testConfig().toJson()),
  });
}

http.Response jsonRes(Object body, [int status = 200]) => http.Response(
      jsonEncode(body),
      status,
      headers: {'content-type': 'application/json; charset=utf-8'},
    );

http.Response emptyChanges() => jsonRes({'cursor': 0, 'changes': []});

NoteEntry seedEntry(
  String id, {
  String title = '标题',
  String body = '正文',
  int rev = 1,
  bool deleted = false,
  bool dirty = false,
  int updatedAt = 1700000000000,
  String folder = '',
  bool pinned = false,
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
      folder: folder,
      pinned: pinned,
      dirty: dirty,
    );

/// 真控制器 + mock 通道;ready 等引导完成。
Future<NotesController> controllerWith(MockClient mock) async {
  final c = NotesController(
    store: NotesStore(),
    serverStore: QxServerStore(),
    client: SyncClient(client: mock),
  );
  addTearDown(c.dispose);
  await c.ready;
  return c;
}

/// 接受一切 PUT/DELETE 的笔记端点,记录请求体。
MockClient acceptingNotes(List<http.Request> puts) => MockClient((req) async {
      if (req.url.path.startsWith('/api/notes/')) {
        puts.add(req);
        return jsonRes({'rev': 10, 'updatedAt': 999});
      }
      return emptyChanges();
    });

class _StubNotesController extends NotesController {
  _StubNotesController({
    required super.store,
    required super.serverStore,
    required super.client,
    required NotesState initial,
  }) {
    state = initial;
  }

  @override
  Future<void> sync() async {}
}

void main() {
  setUp(() {
    // ⛔ 不 mock FlutterSecureStorage:mock 会让 Keystore「可用」,
    // CredentialVault.instance 的 _migrated 标记跨测试缓存后,后续
    // prefs 种子不再迁移 → config 恒 null。保持插件缺失 → 降级明文
    // prefs(与 notes_sync_test 同形态)。
    SharedPreferences.setMockInitialValues({});
  });

  group('folder 纯函数', () {
    test('normalizeFolderPath:去空白/首尾斜杠/折叠分隔符', () {
      expect(normalizeFolderPath(' /work/项目A/ '), 'work/项目A');
      expect(normalizeFolderPath('a//b'), 'a/b');
      expect(normalizeFolderPath('///'), '');
      expect(normalizeFolderPath('  '), '');
    });

    test('buildFolderTree:补全祖先、去重、排序', () {
      final tree = buildFolderTree(['work/b', 'work/a', 'work/a', 'life']);
      expect(tree.map((n) => n.name), ['life', 'work']);
      final work = tree.firstWhere((n) => n.name == 'work');
      expect(work.children.map((n) => n.name), ['a', 'b']);
      // 只挂叶子时中间层也要可见。
      final deep = buildFolderTree(['x/y/z']);
      expect(deep.single.name, 'x');
      expect(deep.single.children.single.name, 'y');
      expect(deep.single.children.single.children.single.path, 'x/y/z');
      expect(buildFolderTree(['', '  ']), isEmpty);
    });

    test('folderMatchesPrefix:相等或子文件夹,空 filter=全部', () {
      expect(folderMatchesPrefix('work/a', 'work'), isTrue);
      expect(folderMatchesPrefix('work', 'work'), isTrue);
      expect(folderMatchesPrefix('work2', 'work'), isFalse);
      expect(folderMatchesPrefix('', 'work'), isFalse);
      expect(folderMatchesPrefix('anything', ''), isTrue);
    });

    test('folderCounts:含子文件夹、只数存活', () {
      final counts = folderCounts([
        seedEntry('n1', folder: 'work/a'),
        seedEntry('n2', folder: 'work'),
        seedEntry('n3', folder: 'work/a', deleted: true),
        seedEntry('n4'),
      ]);
      expect(counts['work'], 2);
      expect(counts['work/a'], 1);
      expect(counts.containsKey(''), isFalse);
    });

    test('remapFolderPrefix:相等/子路径换前缀,其余不动', () {
      expect(remapFolderPrefix('work/a', 'work', 'job'), 'job/a');
      expect(remapFolderPrefix('work', 'work', 'job'), 'job');
      expect(remapFolderPrefix('other', 'work', 'job'), 'other');
    });

    test('compareNotesForList:pinned→dirty→时间倒序', () {
      final pinnedOld = seedEntry('p', pinned: true, updatedAt: 1);
      final fresh = seedEntry('f', updatedAt: 9);
      final dirty = seedEntry('d', dirty: true, updatedAt: 2);
      final list = [fresh, dirty, pinnedOld]..sort(compareNotesForList);
      expect(list.map((n) => n.id), ['p', 'd', 'f']);
    });
  });

  group('blob 引用', () {
    test('blobImageMarkdown 与 sha 校验', () {
      expect(blobImageMarkdown(shaA), '![](qx-blob:$shaA)');
      expect(isValidSha256(shaA), isTrue);
      expect(isValidSha256(shaA.toUpperCase()), isTrue);
      expect(isValidSha256('a' * 63), isFalse);
      expect(isValidSha256('g' * 64), isFalse);
    });

    test('blobShaFromUri:qx-blob 命中,非法/其它 scheme 拒绝', () {
      expect(blobShaFromUri(Uri.parse('qx-blob:$shaA')), shaA);
      expect(blobShaFromUri(Uri.parse('qx-blob:${shaA.toUpperCase()}')), shaA);
      expect(blobShaFromUri(Uri.parse('qx-blob:short')), isNull);
      expect(blobShaFromUri(Uri.parse('https://x/$shaA')), isNull);
    });

    test('parseBlobRefs:去重保序、大小写归一', () {
      final md = '前文 ${blobImageMarkdown(shaA)} 中 '
          '${blobImageMarkdown(shaB)} 后 ${blobImageMarkdown(shaA.toUpperCase())}';
      expect(parseBlobRefs(md), [shaA, shaB]);
      expect(parseBlobRefs('无引用'), isEmpty);
    });
  });

  group('MarkdownFormat.image', () {
    test('空文本:独立行块,光标落块后', () {
      final v = MarkdownFormat.image(const TextEditingValue(), shaA);
      expect(v.text, '![](qx-blob:$shaA)\n');
      expect(v.selection.baseOffset, v.text.length);
      expect(v.composing, TextRange.empty);
    });

    test('行尾插入:按需补换行', () {
      const value = TextEditingValue(
        text: 'abc',
        selection: TextSelection.collapsed(offset: 3),
      );
      final v = MarkdownFormat.image(value, shaA);
      expect(v.text, 'abc\n![](qx-blob:$shaA)\n');
    });

    test('选区替换:选中文字被图片块取代', () {
      const value = TextEditingValue(
        text: 'abXY',
        selection: TextSelection(baseOffset: 2, extentOffset: 4),
      );
      final v = MarkdownFormat.image(value, shaA);
      expect(v.text, 'ab\n![](qx-blob:$shaA)\n');
    });
  });

  group('分享解析', () {
    test('buildShareDraft:标题=首非空行截 40,正文拼接', () {
      final draft = buildShareDraft([
        const SharedItem(text: '\n第一行\n第二行'),
        const SharedItem(text: '另一段'),
      ]);
      expect(draft.title, '第一行');
      expect(draft.body, '第一行\n第二行\n\n另一段');
      expect(draft.imagePaths, isEmpty);

      final long = buildShareDraft([SharedItem(text: 'x' * 60)]);
      expect(long.title, 'x' * 40);
    });

    test('buildShareDraft:纯图片→「图片笔记」;全空→空草稿', () {
      final img = buildShareDraft([const SharedItem(imagePath: '/tmp/a.png')]);
      expect(img.title, '图片笔记');
      expect(img.body, '');
      expect(img.imagePaths, ['/tmp/a.png']);

      final empty = buildShareDraft(const [SharedItem(text: '  ')]);
      expect(empty.title, '');
      expect(empty.body, '');
    });

    test('sharedItemsFromMedia:text/url 收文本,image 收路径,video 跳过', () {
      final items = sharedItemsFromMedia([
        SharedMediaFile(
            path: 'p', type: SharedMediaType.text, message: '你好'),
        SharedMediaFile(path: 'https://x', type: SharedMediaType.url),
        SharedMediaFile(path: '/tmp/a.png', type: SharedMediaType.image),
        SharedMediaFile(
            path: '/tmp/b.jpg',
            type: SharedMediaType.file,
            mimeType: 'image/jpeg'),
        SharedMediaFile(
            path: '/tmp/c.pdf',
            type: SharedMediaType.file,
            mimeType: 'application/pdf'),
        SharedMediaFile(path: '/tmp/v.mp4', type: SharedMediaType.video),
      ]);
      expect(items.length, 4);
      expect(items[0].text, '你好');
      expect(items[1].text, 'https://x');
      expect(items[2].imagePath, '/tmp/a.png');
      expect(items[3].imagePath, '/tmp/b.jpg');
    });
  });

  group('versions 解析', () {
    test('parseVersionsBody:{versions:[…]} 与顶层数组,createdAt 秒→毫秒', () {
      final row = {
        'rev': 2,
        'title': '旧版',
        'folder': 'w',
        'tags': ['a'],
        'createdAt': 1700000000,
        'contentHash': shaA,
      };
      for (final body in [
        jsonEncode({'versions': [row]}),
        jsonEncode([row]),
      ]) {
        final list = parseVersionsBody(body);
        expect(list, hasLength(1));
        expect(list.single.rev, 2);
        expect(list.single.createdAt, 1700000000000);
        expect(list.single.folder, 'w');
        expect(list.single.tags, ['a']);
        expect(list.single.body, isNull); // 列表不带正文
      }
    });

    test('parseVersionsBody:坏条目跳过,坏形状抛 FormatException', () {
      final list = parseVersionsBody(jsonEncode({
        'versions': [
          {'rev': 0},
          'not-a-map',
          {'rev': 3, 'content': '正文'},
        ],
      }));
      expect(list.single.rev, 3);
      expect(list.single.body, '正文');
      expect(() => parseVersionsBody('not json'), throwsFormatException);
      expect(() => parseVersionsBody('{"x":1}'), throwsFormatException);
    });
  });

  group('模型契约(folder/pinned/purged)', () {
    test('SyncChange.fromJson:缺失兼容,显式透传', () {
      final old = SyncChange.fromJson({
        'cursor': 1,
        'kind': 'note',
        'id': 'n1',
        'rev': 1,
        'deleted': false,
        'updatedAt': 5,
      });
      expect(old.folder, '');
      expect(old.pinned, isFalse);
      expect(old.purged, isFalse);

      final fresh = SyncChange.fromJson({
        'cursor': 2,
        'kind': 'note',
        'id': 'n1',
        'rev': 2,
        'deleted': true,
        'purged': true,
        'updatedAt': 6,
        'folder': 'work/a',
        'pinned': true,
      });
      expect(fresh.folder, 'work/a');
      expect(fresh.pinned, isTrue);
      expect(fresh.purged, isTrue);
    });

    test('NotePut.toJson:folder/pinned 恒带(默认也写)', () {
      const put = NotePut(id: 'n1', baseRev: 0, title: 't', mtimeMs: 1);
      final json = put.toJson();
      expect(json['folder'], '');
      expect(json['pinned'], false);
      const put2 = NotePut(
          id: 'n1', baseRev: 1, title: 't', mtimeMs: 1,
          folder: 'w', pinned: true);
      expect(put2.toJson()['folder'], 'w');
      expect(put2.toJson()['pinned'], true);
    });

    test('NoteEntry roundtrip + applyServerRow 透传 folder/pinned', () async {
      final store = NotesStore.withPrefs(await SharedPreferences.getInstance());
      await store.load();
      final e = seedEntry('n1', folder: 'w', pinned: true);
      await store.upsert(e);
      final back = NoteEntry.fromJson(jsonDecode(jsonEncode(e.toJson())));
      expect(back.folder, 'w');
      expect(back.pinned, isTrue);
      // 缺失字段兼容。
      final legacy = NoteEntry.fromJson({
        'id': 'n2', 'title': 't', 'body': '', 'rev': 1,
        'deleted': false, 'updatedAt': 1, 'mtimeMs': 1,
      });
      expect(legacy.folder, '');
      expect(legacy.pinned, isFalse);

      final ok = await store.applyServerRow(SyncChange.fromJson({
        'cursor': 3, 'kind': 'note', 'id': 'n1', 'rev': 2,
        'deleted': false, 'updatedAt': 9, 'content': '新正文',
        'folder': 'job', 'pinned': false,
      }));
      expect(ok, isTrue);
      expect(store.entry('n1')!.folder, 'job');
      expect(store.entry('n1')!.pinned, isFalse);
    });

    test('store.folders:登记持久化,去空排序', () async {
      final prefs = await SharedPreferences.getInstance();
      final store = NotesStore.withPrefs(prefs);
      await store.load();
      await store.setFolders(['b', 'a', '', 'a']);
      expect(store.folders, ['a', 'b']);
      final reloaded = NotesStore.withPrefs(prefs);
      await reloaded.load();
      expect(reloaded.folders, ['a', 'b']);
    });
  });

  group('SyncClient B4 路由', () {
    test('fetchVersions:GET 列表,404→不支持', () async {
      final reqs = <http.Request>[];
      final client = SyncClient(client: MockClient((req) async {
        reqs.add(req);
        if (req.url.path == '/api/notes/n1/versions') {
          return jsonRes({'versions': [{'rev': 1}]});
        }
        return jsonRes({'error': 'no'}, 404);
      }));
      final ok = await client.fetchVersions(server, token, 'n1');
      expect(ok, isA<VersionsOk>());
      expect((ok as VersionsOk).versions.single.rev, 1);
      expect(reqs.single.method, 'GET');
      expect(reqs.single.url.path, '/api/notes/n1/versions');
      expect(reqs.single.url.queryParameters['token'], token);

      final missing = await client.fetchVersions(server, token, 'n2');
      expect(missing, isA<VersionsRejected>());
      expect((missing as VersionsRejected).message, '服务器不支持版本历史');
    });

    test('restoreVersion:POST restore,200→新 rev,409→冲突', () async {
      final reqs = <http.Request>[];
      var status = 200;
      final client = SyncClient(client: MockClient((req) async {
        reqs.add(req);
        if (status == 409) {
          return jsonRes({
            'current': {'rev': 9, 'updatedAt': 1, 'contentHash': shaA},
          }, 409);
        }
        return jsonRes({'rev': 5, 'updatedAt': 9});
      }));
      final ok = await client.restoreVersion(server, token, 'n1', 3);
      expect(ok, isA<NotePutOk>());
      expect((ok as NotePutOk).rev, 5);
      expect(reqs.single.method, 'POST');
      expect(reqs.single.url.path, '/api/notes/n1/versions/3/restore');

      status = 409;
      final conflict = await client.restoreVersion(server, token, 'n1', 3);
      expect(conflict, isA<NotePutConflict>());
      expect((conflict as NotePutConflict).current.rev, 9);
    });

    test('deleteNoteHard:DELETE ?hard=1,2xx/404 幂等,400 拒绝', () async {
      final reqs = <http.Request>[];
      var status = 200;
      final client = SyncClient(client: MockClient((req) async {
        reqs.add(req);
        return jsonRes({'error': 'bad'}, status);
      }));
      expect(await client.deleteNoteHard(server, token, 'n1'),
          isA<NoteDeleteOk>());
      expect(reqs.single.method, 'DELETE');
      expect(reqs.single.url.path, '/api/notes/n1');
      expect(reqs.single.url.queryParameters['hard'], '1');

      status = 404;
      expect(await client.deleteNoteHard(server, token, 'n1'),
          isA<NoteDeleteOk>());
      status = 400;
      expect(await client.deleteNoteHard(server, token, 'n1'),
          isA<NoteDeleteRejected>());
    });

    test('putBlob image:true → ?image=1,raw bytes 透传', () async {
      final bytes = Uint8List.fromList([1, 2, 3]);
      final reqs = <http.Request>[];
      final client = SyncClient(client: MockClient((req) async {
        reqs.add(req);
        return jsonRes({});
      }));
      final ok = await client.putBlob(server, token, shaA, bytes, image: true);
      expect(ok, isA<BlobPutOk>());
      expect(reqs.single.method, 'PUT');
      expect(reqs.single.url.path, '/api/sync/blobs/$shaA');
      expect(reqs.single.url.queryParameters['image'], '1');
      expect(reqs.single.bodyBytes, bytes);
    });
  });

  group('控制器 B4', () {
    test('restoreVersion:未配对拒绝;成功拉新 rev;冲突提示重试', () async {
      // 未配对。
      final offline = await controllerWith(MockClient((_) async => emptyChanges()));
      expect(await offline.restoreVersion('n1', 2), isFalse);
      expect(offline.state.error, '未连接服务器,无法恢复版本。');

      // 成功:POST restore → 200,随后增量拉取。
      seedServerConfig();
      final reqs = <http.Request>[];
      final ok = await controllerWith(MockClient((req) async {
        reqs.add(req);
        if (req.url.path.endsWith('/restore')) {
          return jsonRes({'rev': 5, 'updatedAt': 9});
        }
        return emptyChanges();
      }));
      expect(await ok.restoreVersion('n1', 2), isTrue);
      expect(
          reqs.where((r) => r.url.path.endsWith('/restore')).single.method,
          'POST');

      // 冲突:409 → 同步最新状态 + 一句原因。
      final conflict = await controllerWith(MockClient((req) async {
        if (req.url.path.endsWith('/restore')) {
          return jsonRes({
            'current': {'rev': 9, 'updatedAt': 1, 'contentHash': ''},
          }, 409);
        }
        return emptyChanges();
      }));
      expect(await conflict.restoreVersion('n1', 2), isFalse);
      expect(conflict.state.error, '恢复遇冲突,已同步最新状态,请重试。');
    });

    test('fetchVersions:未配对一句原因', () async {
      final c = await controllerWith(MockClient((_) async => emptyChanges()));
      final r = await c.fetchVersions('n1');
      expect(r, isA<VersionsRejected>());
      expect((r as VersionsRejected).message, '未连接服务器,无法查看版本历史。');
    });

    test('purgeNote:未配对/离线拒绝,服务端硬删成功才本地移除', () async {
      // 未配对。
      final noConfig = await controllerWith(MockClient((_) async => emptyChanges()));
      await noConfig.store.upsert(seedEntry('t1', deleted: true));
      expect(await noConfig.purgeNote('t1'), isFalse);
      expect(noConfig.state.error, '未连接服务器,无法彻底删除。');
      expect(noConfig.store.entry('t1'), isNotNull);

      // 离线(请求抛错)。
      seedServerConfig();
      final offline = await controllerWith(
          MockClient((_) async => throw http.ClientException('network down')));
      await offline.store.upsert(seedEntry('t1', deleted: true));
      expect(await offline.purgeNote('t1'), isFalse);
      expect(offline.state.error, contains('彻底删除失败'));
      expect(offline.store.entry('t1'), isNotNull);

      // 成功:DELETE ?hard=1 → 本地移除。
      final deletes = <http.Request>[];
      final ok = await controllerWith(MockClient((req) async {
        if (req.method == 'DELETE') {
          deletes.add(req);
          return jsonRes({});
        }
        return emptyChanges();
      }));
      await ok.store.upsert(seedEntry('t1', deleted: true));
      expect(await ok.purgeNote('t1'), isTrue);
      expect(ok.store.entry('t1'), isNull);
      expect(deletes.single.url.queryParameters['hard'], '1');
    });

    test('硬删墓碑(purged)拉回:本地真删,⛔ 不留软删正文', () async {
      seedServerConfig();
      final c = await controllerWith(MockClient((req) async {
        if (req.url.path == '/api/sync/changes') {
          return jsonRes({
            'cursor': 7,
            'changes': [
              {
                'cursor': 7, 'kind': 'note', 'id': 'n1', 'rev': 2,
                'deleted': true, 'purged': true, 'updatedAt': 9,
                'title': '', 'tags': [], 'folder': '', 'pinned': false,
                'mtimeMs': 0, 'size': 0, 'contentHash': '', 'content': null,
              },
            ],
          });
        }
        return emptyChanges();
      }));
      await c.store.upsert(seedEntry('n1'));
      await c.sync();
      expect(c.store.entry('n1'), isNull);
    });

    test('folder/pinned 推送透传 + setPinned/moveNoteToFolder', () async {
      seedServerConfig();
      final puts = <http.Request>[];
      final c = await controllerWith(acceptingNotes(puts));
      final e = await c.createNote(title: 't', body: 'b');
      await c.editNote(e.id, folder: 'work/a', pinned: true);
      await c.sync();
      final last = jsonDecode(puts.last.body) as Map<String, Object?>;
      expect(last['folder'], 'work/a');
      expect(last['pinned'], true);
      expect(c.store.entry(e.id)!.pinned, isTrue);

      await c.setPinned(e.id, false);
      expect(c.store.entry(e.id)!.pinned, isFalse);
      await c.moveNoteToFolder(e.id, ' /job/ ');
      expect(c.store.entry(e.id)!.folder, 'job');
    });

    test('createFolder/renameFolder:登记+前缀 remap+推送', () async {
      seedServerConfig();
      final puts = <http.Request>[];
      final c = await controllerWith(acceptingNotes(puts));
      expect(await c.createFolder(' /空文件夹/ '), '空文件夹');
      expect(c.store.folders, contains('空文件夹'));
      expect(await c.createFolder('//'), '');

      final a = await c.createNote(title: 'a');
      // newNoteId 按毫秒确定性生成:同毫秒两次 createNote 会同 id,
      // 错开 2ms 保证两条独立笔记。
      await Future<void>.delayed(const Duration(milliseconds: 2));
      final b = await c.createNote(title: 'b');
      await c.editNote(a.id, folder: 'work');
      await c.editNote(b.id, folder: 'work/sub');
      await c.createFolder('work/empty');
      puts.clear();
      expect(await c.renameFolder('work', 'job'), isTrue);
      expect(c.store.entry(a.id)!.folder, 'job');
      expect(c.store.entry(b.id)!.folder, 'job/sub');
      expect(c.store.folders, contains('job/empty'));
      expect(c.store.folders, isNot(contains('work/empty')));
      await c.sync();
      // 两条笔记都带新 folder 推送。
      final folders = puts
          .map((r) => (jsonDecode(r.body) as Map)['folder'])
          .toSet();
      expect(folders, containsAll(['job', 'job/sub']));
      expect(await c.renameFolder('job', 'job'), isFalse);
    });

    test('uploadImage:未配对拒绝;成功返回 sha 且带 image 旗标', () async {
      final bytes = Uint8List.fromList([0x89, 0x50, 0x4e, 0x47]);
      final noConfig = await controllerWith(MockClient((_) async => emptyChanges()));
      expect(await noConfig.uploadImage(bytes), isNull);
      expect(noConfig.state.error, '未连接服务器,无法上传图片。');

      seedServerConfig();
      final reqs = <http.Request>[];
      final c = await controllerWith(MockClient((req) async {
        reqs.add(req);
        if (req.url.path.startsWith('/api/sync/blobs/')) return jsonRes({});
        return emptyChanges();
      }));
      final sha = await c.uploadImage(bytes);
      expect(sha, sha256Hex(bytes));
      final blobReq =
          reqs.firstWhere((r) => r.url.path.startsWith('/api/sync/blobs/'));
      expect(blobReq.url.queryParameters['image'], '1');
      expect(blobReq.bodyBytes, bytes);
    });
  });

  group('widget', () {
    setUp(() {
      // FakeAsync 下未 mock 的平台通道**永不完成**(不抛 MissingPluginException,
      // note_editor_markdown_test 同教训):vault→secure 通道必须内存兜底,
      // 否则 editNote/purgeNote/fetchVersions 的 _config() 静默挂起。
      // 控制器组(真 async)不 mock,走插件缺失降级,不受影响。
      FlutterSecureStorage.setMockInitialValues({});
    });

    Future<NotesStore> seedStore(Map<String, NoteEntry> entries) async {
      SharedPreferences.setMockInitialValues({
        'qx.notes.v1': jsonEncode({
          'v': 1,
          'cursor': 0,
          'notes': {for (final e in entries.entries) e.key: e.value.toJson()},
          'outbox': [],
        }),
      });
      final store = NotesStore.withPrefs(await SharedPreferences.getInstance());
      await store.load();
      return store;
    }

    Widget listApp(NotesStore store) {
      final router = GoRouter(
        initialLocation: '/notes',
        routes: [
          GoRoute(
            path: '/notes',
            builder: (_, __) => const NotesScreen(),
            routes: [
              GoRoute(
                path: 'edit/:noteId',
                builder: (_, __) => const Scaffold(body: Text('编辑页')),
              ),
            ],
          ),
        ],
      );
      return ProviderScope(
        overrides: [
          notesStoreProvider.overrideWithValue(store),
          notesControllerProvider.overrideWith(
            (ref) => _StubNotesController(
              store: ref.watch(notesStoreProvider),
              serverStore: QxServerStore(),
              client: SyncClient(client: MockClient((_) async => emptyChanges())),
              initial: const NotesState(boundServer: true),
            ),
          ),
        ],
        child: MaterialApp.router(theme: QxTheme.dark(), routerConfig: router),
      );
    }

    // stub 控制器:不 warmup → 不引导 → 不轮询(真控制器 boundServer 后
    // 30s Timer 会让 pumpAndSettle 永不 settle)。fetchVersions/restoreVersion/
    // purgeNote 用真方法,只 mock 通道与凭据。
    Widget pageApp(Widget child, {SyncClient? client, NotesStore? store}) =>
        ProviderScope(
          overrides: [
            if (store != null) notesStoreProvider.overrideWithValue(store),
            if (client != null) syncClientProvider.overrideWithValue(client),
            notesControllerProvider.overrideWith(
              (ref) => _StubNotesController(
                store: ref.watch(notesStoreProvider),
                serverStore: QxServerStore(),
                client: ref.watch(syncClientProvider),
                initial: const NotesState(boundServer: true),
              ),
            ),
          ],
          child: MaterialApp(theme: QxTheme.dark(), home: child),
        );

    testWidgets('长按菜单:置顶后列表出现 pin 图标,再长按可取消', (tester) async {
      final store = await seedStore({'n1': seedEntry('n1', title: '测试笔记')});
      await tester.pumpWidget(listApp(store));
      await tester.pumpAndSettle();

      await tester.longPress(find.text('测试笔记'));
      await tester.pumpAndSettle();
      expect(find.text('置顶'), findsOneWidget);
      expect(find.text('移动到文件夹'), findsOneWidget);
      expect(find.text('版本历史'), findsOneWidget);
      await tester.tap(find.text('置顶'));
      await tester.pumpAndSettle();
      expect(store.entry('n1')!.pinned, isTrue);
      expect(find.byIcon(Icons.push_pin), findsOneWidget);

      await tester.longPress(find.text('测试笔记'));
      await tester.pumpAndSettle();
      expect(find.text('取消置顶'), findsOneWidget);
    });

    testWidgets('文件夹过滤:底部 sheet 选文件夹→前缀过滤(含子文件夹)',
        (tester) async {
      final store = await seedStore({
        'n1': seedEntry('n1', title: '工作笔记', folder: 'work/a'),
        'n2': seedEntry('n2', title: '生活笔记', folder: 'life'),
      });
      await tester.pumpWidget(listApp(store));
      await tester.pumpAndSettle();

      await tester.tap(find.byTooltip('文件夹'));
      await tester.pumpAndSettle();
      expect(find.text('全部笔记'), findsOneWidget);
      await tester.tap(find.text('work'));
      await tester.pumpAndSettle();
      expect(find.text('工作笔记'), findsOneWidget);
      expect(find.text('生活笔记'), findsNothing);

      // 回到全部。
      await tester.tap(find.byTooltip('文件夹'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('全部笔记'));
      await tester.pumpAndSettle();
      expect(find.text('工作笔记'), findsOneWidget);
      expect(find.text('生活笔记'), findsOneWidget);
    });

    testWidgets('回收站硬删:离线拒绝,墓碑保留+一句原因', (tester) async {
      final store = await seedStore({'t1': seedEntry('t1', title: '已删笔记', deleted: true)});
      await tester.pumpWidget(pageApp(const NoteTrashPage(), store: store));
      await tester.pumpAndSettle();

      await tester.tap(find.text('彻底删除'));
      await tester.pumpAndSettle();
      await tester.tap(find.widgetWithText(FilledButton, '彻底删除'));
      await tester.pumpAndSettle();
      expect(store.entry('t1'), isNotNull);
      expect(find.text('未连接服务器,无法彻底删除。'), findsOneWidget);
    });

    testWidgets('版本页:离线禁用+一句原因', (tester) async {
      await tester.pumpWidget(pageApp(const NoteVersionsPage(noteId: 'n1')));
      await tester.pumpAndSettle();
      expect(find.text('未连接服务器,无法查看版本历史。'), findsOneWidget);
      expect(find.text('无法获取版本历史'), findsOneWidget);
      expect(find.text('恢复'), findsNothing);
    });

    testWidgets('版本页:列表渲染+恢复走 POST restore 并重载', (tester) async {
      // 凭据种进 secure mock:vault 迁移标记(_migrated)跨测试缓存,
      // 只种 prefs 在标记已置位时读不到。secure 直读两条路径都确定。
      FlutterSecureStorage.setMockInitialValues({
        'qx.server.v1': jsonEncode(testConfig().toJson()),
      });
      final reqs = <http.Request>[];
      final client = SyncClient(client: MockClient((req) async {
        reqs.add(req);
        if (req.url.path.endsWith('/restore')) {
          return jsonRes({'rev': 3, 'updatedAt': 9});
        }
        if (req.url.path.endsWith('/versions')) {
          return jsonRes({
            'versions': [
              {'rev': 1, 'title': '初版', 'createdAt': 1700000000},
              {'rev': 2, 'title': '旧版', 'createdAt': 1700000100},
            ],
          });
        }
        return emptyChanges();
      }));
      await tester.pumpWidget(
          pageApp(const NoteVersionsPage(noteId: 'n1'), client: client));
      await tester.pumpAndSettle();
      expect(find.text('rev 2 · 旧版'), findsOneWidget);
      expect(find.text('rev 1 · 初版'), findsOneWidget);

      await tester.tap(find.widgetWithText(TextButton, '恢复').first);
      await tester.pumpAndSettle();
      expect(find.text('将以该版本内容生成新版本。'), findsOneWidget);
      await tester.tap(find.widgetWithText(FilledButton, '恢复'));
      await tester.pumpAndSettle();
      final restore =
          reqs.where((r) => r.url.path.endsWith('/restore')).toList();
      expect(restore, hasLength(1));
      expect(restore.single.url.path, '/api/notes/n1/versions/2/restore');
      expect(restore.single.method, 'POST');
      // 恢复成功后重载列表。
      expect(
          reqs.where((r) => r.url.path.endsWith('/versions')).length,
          greaterThanOrEqualTo(2));
    });
  });
}