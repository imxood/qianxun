import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:go_router/go_router.dart';
import 'package:qianxun_mobile/app/theme/qx_theme.dart';
import 'package:qianxun_mobile/data/notes/notes_store.dart';
import 'package:qianxun_mobile/features/notes/application/notes_controller.dart';
import 'package:qianxun_mobile/features/notes/presentation/note_editor_page.dart';
import 'package:qianxun_mobile/features/notes/presentation/notes_screen.dart';
import 'package:qianxun_mobile/features/server/application/server_fleet_controller.dart'
    show serverStoreProvider;
import 'package:shared_preferences/shared_preferences.dart';

/// B0：笔记空态动作按钮 + 删除确认（docs/34 §4.1/§4.2）。
///
/// 用不引导、不联网的 stub 控制器：只测 UI 行为，同步协议另有
/// notes_sync_test 覆盖。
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

  Widget app({NotesState initial = const NotesState(), NotesStore? store}) {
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
          ],
        ),
      ],
    );
    return ProviderScope(
      overrides: [
        if (store != null) notesStoreProvider.overrideWithValue(store),
        notesControllerProvider.overrideWith(
          (ref) => _StubNotesController(
            store: ref.watch(notesStoreProvider),
            serverStore: ref.watch(serverStoreProvider),
            client: ref.watch(syncClientProvider),
            initial: initial,
          ),
        ),
      ],
      child: MaterialApp.router(theme: QxTheme.dark(), routerConfig: router),
    );
  }

  testWidgets('未绑服务器空态有「去连接」按钮，点击回连接页', (tester) async {
    await tester.pumpWidget(app());
    await tester.pumpAndSettle();
    expect(find.text('还没有连接服务器'), findsOneWidget);

    await tester.tap(find.text('去连接'));
    await tester.pumpAndSettle();
    expect(find.text('连接页'), findsOneWidget);
  });

  testWidgets('空笔记列表有「新建笔记」按钮，点击进编辑页', (tester) async {
    await tester.pumpWidget(app(initial: const NotesState(boundServer: true)));
    await tester.pumpAndSettle();
    expect(find.text('还没有笔记'), findsOneWidget);

    await tester.tap(find.text('新建笔记'));
    await tester.pumpAndSettle();
    expect(find.byType(NoteEditorPage), findsOneWidget);
    expect(find.byType(TextField), findsNWidgets(2));
  });

  testWidgets('删除笔记需二次确认：取消保留，确认才删', (tester) async {
    const entry = NoteEntry(
      id: 'n1',
      title: '测试笔记',
      tags: [],
      body: '正文',
      rev: 1,
      deleted: false,
      updatedAt: 1700000000000,
      mtimeMs: 1700000000000,
    );
    SharedPreferences.setMockInitialValues({
      'qx.notes.v1': jsonEncode({
        'v': 1,
        'cursor': 0,
        'notes': {'n1': entry.toJson()},
        'outbox': [],
      }),
    });
    final store = NotesStore.withPrefs(await SharedPreferences.getInstance());
    await store.load();

    await tester.pumpWidget(
      app(initial: const NotesState(boundServer: true), store: store),
    );
    await tester.pumpAndSettle();
    expect(find.text('测试笔记'), findsOneWidget);

    // B4:长按改为动作菜单(置顶/移动/版本历史/删除),删除仍需二次确认。
    await tester.longPress(find.text('测试笔记'));
    await tester.pumpAndSettle();
    expect(find.text('置顶'), findsOneWidget);
    await tester.tap(find.text('删除'));
    await tester.pumpAndSettle();
    expect(find.text('删除笔记'), findsOneWidget);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(find.text('测试笔记'), findsOneWidget);
    expect(store.entry('n1')!.deleted, isFalse);

    await tester.longPress(find.text('测试笔记'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('删除')); // 菜单项
    await tester.pumpAndSettle();
    await tester.tap(find.widgetWithText(FilledButton, '删除')); // 确认弹窗
    await tester.pumpAndSettle();
    expect(find.text('测试笔记'), findsNothing);
    expect(store.entry('n1')!.deleted, isTrue);
    expect(find.text('还没有笔记'), findsOneWidget);
  });
}