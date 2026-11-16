import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_markdown/flutter_markdown.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:go_router/go_router.dart';
import 'package:qianxun_mobile/app/theme/qx_theme.dart';
import 'package:qianxun_mobile/data/notes/notes_store.dart';
import 'package:qianxun_mobile/features/notes/application/notes_controller.dart';
import 'package:qianxun_mobile/features/notes/presentation/note_conflict_page.dart';
import 'package:qianxun_mobile/features/notes/presentation/note_editor_page.dart';
import 'package:qianxun_mobile/features/notes/presentation/notes_screen.dart';
import 'package:qianxun_mobile/features/server/application/server_fleet_controller.dart'
    show serverStoreProvider;
import 'package:shared_preferences/shared_preferences.dart';

/// B1：markdown 源码编辑器(docs/34 §1.5)——默认键盘、autofocus、
/// 按需预览、轻量格式行、独立保存状态条、标签弹层。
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
    // B2:editNote/resolveConflict 经 _config()→vault→secure 通道;
    // FakeAsync 下未 mock 的通道永不完成,落库会静默挂起。内存平台兜底。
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
    String title = '标题',
    String body = '正文',
    List<String> tags = const [],
    bool dirty = false,
  }) =>
      NoteEntry(
        id: id,
        title: title,
        tags: tags,
        body: body,
        rev: 1,
        deleted: false,
        updatedAt: 1700000000000,
        mtimeMs: 1700000000000,
        dirty: dirty,
      );

  Widget app(NotesStore store, {String noteId = 'n1'}) {
    final router = GoRouter(
      initialLocation: '/notes/edit/$noteId',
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
            // B2：冲突合并改 GoRouter 路由（原 Navigator.push）。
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

  TextField fieldAt(WidgetTester tester, int i) =>
      tester.widget<TextField>(find.byType(TextField).at(i));

  testWidgets('已有笔记:autofocus 聚焦正文,状态条独立显示「已保存」',
      (tester) async {
    final store = await seedStore({'n1': entry('n1')});
    await tester.pumpWidget(app(store));
    await tester.pumpAndSettle();

    expect(find.byType(TextField), findsNWidgets(2));
    expect(fieldAt(tester, 0).autofocus, isFalse); // 标题已有内容
    expect(fieldAt(tester, 1).autofocus, isTrue); // 正文
    // 保存状态不寄生 AppBar 标题。
    expect(find.text('编辑'), findsOneWidget);
    expect(find.text('编辑(待同步)'), findsNothing);
    expect(find.text('已保存'), findsOneWidget);
  });

  testWidgets('新笔记(空标题):autofocus 聚焦标题,dirty 显示「待同步」',
      (tester) async {
    final store =
        await seedStore({'n1': entry('n1', title: '', body: '', dirty: true)});
    await tester.pumpWidget(app(store));
    await tester.pumpAndSettle();

    expect(fieldAt(tester, 0).autofocus, isTrue);
    expect(fieldAt(tester, 1).autofocus, isFalse);
    expect(find.text('待同步'), findsOneWidget);
    expect(find.text('编辑(待同步)'), findsNothing);
  });

  testWidgets('眼睛切换预览:MarkdownBody 渲染,格式行隐藏,可切回',
      (tester) async {
    final store = await seedStore({'n1': entry('n1', body: '# 你好')});
    await tester.pumpWidget(app(store));
    await tester.pumpAndSettle();

    await tester.tap(find.byTooltip('预览'));
    await tester.pumpAndSettle();
    expect(find.byType(MarkdownBody), findsOneWidget);
    expect(find.byType(TextField), findsNWidgets(1)); // 只剩标题
    expect(find.byTooltip('加粗'), findsNothing);
    expect(find.text('你好'), findsOneWidget); // h1 渲染

    await tester.tap(find.byTooltip('编辑'));
    await tester.pumpAndSettle();
    expect(find.byType(MarkdownBody), findsNothing);
    expect(find.byType(TextField), findsNWidgets(2));
    expect(find.byTooltip('加粗'), findsOneWidget);
  });

  testWidgets('格式行插入 markdown 语法并落库,焦点还给正文(默认键盘)',
      (tester) async {
    final store = await seedStore({'n1': entry('n1', body: '')});
    await tester.pumpWidget(app(store));
    await tester.pumpAndSettle();

    await tester.enterText(find.byType(TextField).last, 'hello');
    await tester.pump();
    // enterText 后光标在文末:加粗插入成对标记。
    await tester.tap(find.byTooltip('加粗'));
    await tester.pump();
    expect(fieldAt(tester, 1).controller!.text, 'hello****');
    // 列表前缀作用于当前行。
    await tester.tap(find.byTooltip('列表'));
    await tester.pump();
    expect(fieldAt(tester, 1).controller!.text, '- hello****');
    // 焦点回到正文(不接管键盘)。
    expect(fieldAt(tester, 1).focusNode!.hasFocus, isTrue);

    // 防抖 1.5s 后落库。
    await tester.pump(const Duration(milliseconds: 1600));
    await tester.pumpAndSettle();
    expect(store.entry('n1')!.body, '- hello****');
    expect(store.entry('n1')!.dirty, isTrue);
  });

  testWidgets('冲突笔记:状态条「冲突」→「处理」进合并页,都保留后消除',
      (tester) async {
    final store = await seedStore({
      'n1': entry('n1', title: 'foo', body: 'server text'),
      'n2': entry('n2', title: 'foo(本机修改)', body: 'local text'),
    });
    await tester.pumpWidget(app(store));
    await tester.pumpAndSettle();

    expect(find.text('冲突'), findsOneWidget);
    await tester.tap(find.text('处理'));
    await tester.pumpAndSettle();
    expect(find.text('冲突合并'), findsOneWidget);
    expect(find.text('本机版本'), findsOneWidget);
    expect(find.text('服务器版本'), findsOneWidget);
    expect(find.text('local text'), findsOneWidget);
    expect(find.text('server text'), findsOneWidget);

    await tester.tap(find.text('都保留'));
    await tester.pumpAndSettle();
    // 副本剥后缀转正,冲突消除,回到编辑页。
    expect(find.text('冲突合并'), findsNothing);
    expect(store.entry('n2')!.title, 'foo');
    expect(store.entry('n2')!.deleted, isFalse);
    expect(find.text('冲突'), findsNothing);
  });

  testWidgets('标签弹层:添加/删除 tag,dev: 设备 tag 原样保留', (tester) async {
    final store = await seedStore({
      'n1': entry('n1', tags: ['work', 'dev:d-1']),
    });
    await tester.pumpWidget(app(store));
    await tester.pumpAndSettle();

    await tester.tap(find.byTooltip('标签'));
    await tester.pumpAndSettle();
    expect(find.text('新标签'), findsOneWidget); // hint
    expect(find.byType(InputChip), findsOneWidget); // work(dev: 不显示)

    await tester.enterText(find.byType(TextField).last, 'idea');
    await tester.tap(find.byTooltip('添加'));
    await tester.pumpAndSettle();
    expect(find.byType(InputChip), findsNWidgets(2));

    // 删除 work chip:chip 自身与删除钮各有一个 InkWell,删除钮是内层(后一个)。
    await tester.tap(find.descendant(
      of: find.widgetWithText(InputChip, 'work'),
      matching: find.byType(InkWell),
    ).last);
    await tester.pumpAndSettle();
    expect(find.byType(InputChip), findsOneWidget);

    await tester.tap(find.text('完成'));
    await tester.pumpAndSettle();
    expect(store.entry('n1')!.tags, ['idea', 'dev:d-1']);
  });

  testWidgets('删除走回收站文案,二次确认后才删', (tester) async {
    final store = await seedStore({'n1': entry('n1')});
    await tester.pumpWidget(app(store));
    await tester.pumpAndSettle();

    await tester.tap(find.byTooltip('删除'));
    await tester.pumpAndSettle();
    expect(find.text('这条笔记将移入回收站。'), findsOneWidget);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(store.entry('n1')!.deleted, isFalse);

    await tester.tap(find.byTooltip('删除'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('删除'));
    await tester.pumpAndSettle();
    expect(store.entry('n1')!.deleted, isTrue);
  });
}
