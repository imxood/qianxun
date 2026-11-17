import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:go_router/go_router.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:qianxun_mobile/app/theme/qx_theme.dart';
import 'package:qianxun_mobile/data/notes/notes_store.dart';
import 'package:qianxun_mobile/data/server/qx_server_config.dart';
import 'package:qianxun_mobile/data/server/sync_client.dart';
import 'package:qianxun_mobile/features/notes/application/notes_controller.dart';
import 'package:qianxun_mobile/features/notes/presentation/note_conflict_page.dart';
import 'package:qianxun_mobile/features/notes/presentation/note_editor_page.dart';
import 'package:qianxun_mobile/features/notes/presentation/note_trash_page.dart';
import 'package:qianxun_mobile/features/notes/presentation/notes_screen.dart';
import 'package:qianxun_mobile/features/server/application/server_fleet_controller.dart'
    show serverStoreProvider;
import 'package:shared_preferences/shared_preferences.dart';

/// B1：列表页(docs/34 §5)——搜索置顶、标签横滑、滑动删除确认、
/// 多选批量删除、冲突徽标/提示条、回收站恢复/彻底删除。
///
/// stub 控制器不引导不联网;同步协议另有 notes_sync_test 覆盖。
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
    SharedPreferences.setMockInitialValues({});
    // B2:真 QxServerStore 走 secure 通道,FakeAsync 下必须 mock(同 markdown)。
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

  NoteEntry entry(
    String id, {
    required String title,
    String body = '',
    List<String> tags = const [],
    bool deleted = false,
    int updatedAt = 1700000000000,
  }) =>
      NoteEntry(
        id: id,
        title: title,
        tags: tags,
        body: body,
        rev: 1,
        deleted: deleted,
        updatedAt: updatedAt,
        mtimeMs: updatedAt,
      );

  Widget app(NotesStore store, {SyncClient? client}) {
    final router = GoRouter(
      initialLocation: '/notes',
      routes: [
        GoRoute(
          path: '/',
          builder: (_, __) => const Scaffold(body: Center(child: Text('连接页'))),
        ),
        GoRoute(
          path: '/notes',
          builder: (_, __) => const NotesScreen(),
          routes: [
            GoRoute(
              path: 'edit/:noteId',
              builder: (_, state) =>
                  NoteEditorPage(noteId: state.pathParameters['noteId']!),
            ),
            // B2：回收站/冲突改 GoRouter 路由（原 Navigator.push）。
            GoRoute(
              path: 'trash',
              builder: (_, __) => const NoteTrashPage(),
            ),
            GoRoute(
              path: 'conflicts',
              builder: (_, __) => const NoteConflictListPage(),
            ),
            GoRoute(
              path: 'conflict/:noteId',
              builder: (_, state) => NoteConflictMergePage(
                  noteId: state.pathParameters['noteId']!),
            ),
          ],
        ),
      ],
    );
    return ProviderScope(
      overrides: [
        notesStoreProvider.overrideWithValue(store),
        if (client != null) syncClientProvider.overrideWithValue(client),
        notesControllerProvider.overrideWith(
          (ref) => _StubNotesController(
            store: ref.watch(notesStoreProvider),
            serverStore: ref.watch(serverStoreProvider),
            client: ref.watch(syncClientProvider),
            initial: const NotesState(boundServer: true),
          ),
        ),
      ],
      child: MaterialApp.router(theme: QxTheme.dark(), routerConfig: router),
    );
  }

  testWidgets('搜索置顶:查 title/body/tags,清除恢复', (tester) async {
    final store = await seedStore({
      'n1': entry('n1', title: '购物清单', body: '买牛奶'),
      'n2': entry('n2', title: '工作笔记', body: '开会', tags: ['work']),
    });
    await tester.pumpWidget(app(store));
    await tester.pumpAndSettle();

    // 列表页只有一个 TextField(搜索框)。
    expect(find.byType(TextField), findsOneWidget);
    expect(find.text('购物清单'), findsOneWidget);
    expect(find.text('工作笔记'), findsOneWidget);

    await tester.enterText(find.byType(TextField), '牛奶'); // body 命中
    await tester.pumpAndSettle();
    expect(find.text('购物清单'), findsOneWidget);
    expect(find.text('工作笔记'), findsNothing);

    await tester.enterText(find.byType(TextField), 'WORK'); // tag 大小写不敏感
    await tester.pumpAndSettle();
    expect(find.text('工作笔记'), findsOneWidget);
    expect(find.text('购物清单'), findsNothing);

    await tester.enterText(find.byType(TextField), '不存在');
    await tester.pumpAndSettle();
    expect(find.text('没有匹配的笔记'), findsOneWidget);
    await tester.tap(find.text('清除筛选'));
    await tester.pumpAndSettle();
    expect(find.text('购物清单'), findsOneWidget);
    expect(find.text('工作笔记'), findsOneWidget);
  });

  testWidgets('标签横滑过滤:单选 toggle,dev: 内部 tag 不显示', (tester) async {
    final store = await seedStore({
      'n1': entry('n1', title: '甲', tags: ['work']),
      'n2': entry('n2', title: '乙', tags: ['life', 'dev:d-1']),
    });
    await tester.pumpWidget(app(store));
    await tester.pumpAndSettle();

    expect(find.byType(FilterChip), findsNWidgets(2)); // life/work
    expect(find.text('dev:d-1'), findsNothing);

    await tester.tap(find.text('work'));
    await tester.pumpAndSettle();
    expect(find.text('甲'), findsOneWidget);
    expect(find.text('乙'), findsNothing);

    await tester.tap(find.text('work')); // 再点取消
    await tester.pumpAndSettle();
    expect(find.text('甲'), findsOneWidget);
    expect(find.text('乙'), findsOneWidget);
  });

  testWidgets('滑动删除:二次确认,取消保留,确认进回收站', (tester) async {
    final store = await seedStore({'n1': entry('n1', title: '购物清单')});
    await tester.pumpWidget(app(store));
    await tester.pumpAndSettle();

    await tester.drag(
        find.byKey(const ValueKey('note-n1')), const Offset(-600, 0));
    await tester.pumpAndSettle();
    expect(find.text('「购物清单」将移入回收站。'), findsOneWidget);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(find.text('购物清单'), findsOneWidget);
    expect(store.entry('n1')!.deleted, isFalse);

    await tester.drag(
        find.byKey(const ValueKey('note-n1')), const Offset(-600, 0));
    await tester.pumpAndSettle();
    await tester.tap(find.text('删除'));
    await tester.pumpAndSettle();
    expect(find.text('购物清单'), findsNothing);
    expect(store.entry('n1')!.deleted, isTrue);
    expect(find.text('还没有笔记'), findsOneWidget);
  });

  testWidgets('多选批量删除:选择→勾选→确认→退出选择态', (tester) async {
    final store = await seedStore({
      'n1': entry('n1', title: '甲'),
      'n2': entry('n2', title: '乙'),
      'n3': entry('n3', title: '丙'),
    });
    await tester.pumpWidget(app(store));
    await tester.pumpAndSettle();

    await tester.tap(find.byTooltip('选择'));
    await tester.pumpAndSettle();
    expect(find.text('已选 0 项'), findsOneWidget);

    await tester.tap(find.text('甲'));
    await tester.tap(find.text('乙'));
    await tester.pumpAndSettle();
    expect(find.text('已选 2 项'), findsOneWidget);

    await tester.tap(find.byTooltip('删除'));
    await tester.pumpAndSettle();
    expect(find.text('将 2 条笔记移入回收站。'), findsOneWidget);
    await tester.tap(find.text('删除'));
    await tester.pumpAndSettle();

    expect(store.entry('n1')!.deleted, isTrue);
    expect(store.entry('n2')!.deleted, isTrue);
    expect(store.entry('n3')!.deleted, isFalse);
    expect(find.text('丙'), findsOneWidget);
    expect(find.text('笔记'), findsOneWidget); // 退出选择态
  });

  testWidgets('冲突提示条+行徽标:单处冲突直接进合并页', (tester) async {
    final store = await seedStore({
      'n1': entry('n1', title: 'foo', body: 'server text'),
      'n2': entry('n2', title: 'foo(本机修改)', body: 'local text'),
    });
    await tester.pumpWidget(app(store));
    await tester.pumpAndSettle();

    expect(find.text('有 1 处冲突'), findsOneWidget);
    // 原条目+副本行徽标 + AppBar 共用 SyncStatusBadge(B4)。
    expect(find.text('冲突'), findsNWidgets(3));

    await tester.tap(find.text('处理'));
    await tester.pumpAndSettle();
    expect(find.text('冲突合并'), findsOneWidget);
    expect(find.text('用本机版'), findsOneWidget);
    expect(find.text('用服务器版'), findsOneWidget);
    expect(find.text('都保留'), findsOneWidget);
  });

  testWidgets('回收站:恢复墓碑(正文保留),空态有返回动作', (tester) async {
    final store = await seedStore({
      'live': entry('live', title: '存活笔记'),
      't1': entry('t1', title: '已删笔记', body: 'kept body', deleted: true),
    });
    await tester.pumpWidget(app(store));
    await tester.pumpAndSettle();

    await tester.tap(find.byTooltip('回收站'));
    await tester.pumpAndSettle();
    expect(find.text('回收站'), findsOneWidget);
    expect(find.text('已删笔记'), findsOneWidget);
    expect(find.text('存活笔记'), findsNothing);

    await tester.tap(find.text('恢复'));
    await tester.pumpAndSettle();
    expect(store.entry('t1')!.deleted, isFalse);
    expect(store.entry('t1')!.body, 'kept body');
    expect(find.text('回收站是空的'), findsOneWidget);
    await tester.tap(find.text('返回笔记'));
    await tester.pumpAndSettle();
    expect(find.text('已删笔记'), findsOneWidget); // 回到列表,已复活
  });

  testWidgets('回收站:彻底删除需确认,服务端硬删成功后本地移除', (tester) async {
    // B4:purge 走 DELETE /api/notes/{id}?hard=1,需配对配置+mock 通道。
    SharedPreferences.setMockInitialValues({
      'qx.server.v1': jsonEncode(const QxServerConfig(
        server: 'https://srv.test',
        deviceId: 'd-1',
        deviceToken: '0123456789abcdef0123456789abcdef',
      ).toJson()),
      'qx.notes.v1': jsonEncode({
        'v': 1,
        'cursor': 0,
        'notes': {'t1': entry('t1', title: '已删笔记', deleted: true).toJson()},
        'outbox': [],
      }),
    });
    final store = NotesStore.withPrefs(await SharedPreferences.getInstance());
    await store.load();
    final deletes = <http.Request>[];
    final client = SyncClient(client: MockClient((req) async {
      const headers = {'content-type': 'application/json; charset=utf-8'};
      if (req.method == 'DELETE') {
        deletes.add(req);
        return http.Response('{}', 200, headers: headers);
      }
      return http.Response('{"cursor":0,"changes":[]}', 200, headers: headers);
    }));
    await tester.pumpWidget(app(store, client: client));
    await tester.pumpAndSettle();

    await tester.tap(find.byTooltip('回收站'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('彻底删除'));
    await tester.pumpAndSettle();
    expect(find.text('「已删笔记」将永久删除,不可恢复。'), findsOneWidget);
    // 弹窗确认按钮(FilledButton)与行按钮(TextButton)区分。
    await tester.tap(find.widgetWithText(FilledButton, '彻底删除'));
    await tester.pumpAndSettle();
    expect(store.entry('t1'), isNull);
    expect(find.text('回收站是空的'), findsOneWidget);
    expect(deletes, hasLength(1));
    expect(deletes.single.url.path, '/api/notes/t1');
    expect(deletes.single.url.queryParameters['hard'], '1');
  });
}
