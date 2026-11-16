import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:qianxun_mobile/app/app.dart';
import 'package:qianxun_mobile/app/theme/qx_theme.dart';
import 'package:qianxun_mobile/data/notes/notes_store.dart';
import 'package:qianxun_mobile/data/server/qx_server_config.dart';
import 'package:qianxun_mobile/data/store/connection_store.dart';
import 'package:qianxun_mobile/data/store/secure_kv.dart';
import 'package:qianxun_mobile/features/connections/application/connections_controller.dart';
import 'package:qianxun_mobile/features/notes/application/notes_controller.dart';
import 'package:qianxun_mobile/features/server/application/server_fleet_controller.dart';
import 'package:shared_preferences/shared_preferences.dart';

/// B2 任务1：底部导航四 tab（连接/笔记/日志/设置）+ 保状态 + 深链直达。
///
/// stub 控制器不引导不联网（store.load 永不完成 → 不建定时器）；
/// 笔记用种子数据 + boundServer:true，让搜索框可交互。
class _NeverConnectionStore implements ConnectionStore {
  @override
  Future<List<Connection>> load() => Completer<List<Connection>>().future;

  @override
  Future<void> save(List<Connection> connections) async {}
}

class _StubConnectionsController extends ConnectionsController {
  _StubConnectionsController(super.store) {
    state = const ConnectionsReady([]);
  }

  @override
  Future<void> refreshStatuses() async {}
}

class _NeverServerStore implements QxServerStore {
  @override
  Future<QxServerConfig?> load() => Completer<QxServerConfig?>().future;

  @override
  Future<void> save(QxServerConfig config) async {}

  @override
  Future<void> clear() async {}
}

class _StubFleetController extends ServerFleetController {
  _StubFleetController({required super.store, required super.client}) {
    state = const ServerFleetState();
  }
}

class _StubNotesController extends NotesController {
  _StubNotesController({
    required super.store,
    required super.serverStore,
    required super.client,
  }) {
    state = const NotesState(boundServer: true);
  }

  @override
  Future<void> sync() async {}
}

void main() {
  setUp(() {
    SharedPreferences.setMockInitialValues({});
  });

  Future<NotesStore> seedStore() async {
    SharedPreferences.setMockInitialValues({
      'qx.notes.v1': jsonEncode({
        'v': 1,
        'cursor': 0,
        'notes': {
          'n1': const NoteEntry(
            id: 'n1',
            title: '买牛奶',
            tags: [],
            body: '',
            rev: 1,
            deleted: false,
            updatedAt: 1700000000000,
            mtimeMs: 1700000000000,
          ).toJson(),
        },
        'outbox': [],
      }),
    });
    final store = NotesStore.withPrefs(await SharedPreferences.getInstance());
    await store.load();
    return store;
  }

  Widget app(String initialLocation, NotesStore store) {
    return ProviderScope(
      overrides: [
        credentialVaultProvider.overrideWithValue(
          CredentialVault(secure: MemorySecureKv(), legacy: PrefsKv()),
        ),
        connectionStoreProvider.overrideWithValue(_NeverConnectionStore()),
        connectionsControllerProvider.overrideWith(
          (ref) => _StubConnectionsController(ref.watch(connectionStoreProvider)),
        ),
        serverStoreProvider.overrideWithValue(_NeverServerStore()),
        serverFleetProvider.overrideWith(
          (ref) => _StubFleetController(
            store: ref.watch(serverStoreProvider),
            client: ref.watch(qxServerClientProvider),
          ),
        ),
        notesStoreProvider.overrideWithValue(store),
        notesControllerProvider.overrideWith(
          (ref) => _StubNotesController(
            store: ref.watch(notesStoreProvider),
            serverStore: ref.watch(serverStoreProvider),
            client: ref.watch(syncClientProvider),
          ),
        ),
      ],
      child: MaterialApp.router(
        routerConfig: buildAppRouter(initialLocation: initialLocation),
        theme: QxTheme.dark(),
      ),
    );
  }

  NavigationBar bar(WidgetTester tester) =>
      tester.widget<NavigationBar>(find.byType(NavigationBar));

  testWidgets('底部导航四 tab，默认落在连接页', (tester) async {
    await tester.pumpWidget(app('/', await seedStore()));
    await tester.pumpAndSettle();

    expect(find.byType(NavigationBar), findsOneWidget);
    expect(bar(tester).destinations.length, 4);
    expect(bar(tester).selectedIndex, 0);
    expect(find.text('笔记'), findsOneWidget); // 导航标签（笔记页在后台）
    expect(find.text('日志'), findsOneWidget);
    expect(find.text('设置'), findsOneWidget);
  });

  testWidgets('tab 切换保状态：笔记搜索词切走再切回还在', (tester) async {
    await tester.pumpWidget(app('/', await seedStore()));
    await tester.pumpAndSettle();

    // 连接 → 笔记
    await tester.tap(find.byIcon(Icons.sticky_note_2_outlined));
    await tester.pumpAndSettle();
    expect(bar(tester).selectedIndex, 1);
    expect(find.text('买牛奶'), findsOneWidget);

    await tester.enterText(find.byType(TextField), '牛奶');
    await tester.pump();

    // 笔记 → 日志
    await tester.tap(find.byIcon(Icons.receipt_long_outlined));
    await tester.pumpAndSettle();
    expect(bar(tester).selectedIndex, 2);
    expect(find.text('运行日志'), findsOneWidget);

    // 日志 → 笔记：IndexedStack 保状态，搜索词不丢
    await tester.tap(find.byIcon(Icons.sticky_note_2_outlined));
    await tester.pumpAndSettle();
    expect(bar(tester).selectedIndex, 1);
    expect(tester.widget<TextField>(find.byType(TextField)).controller!.text,
        '牛奶');
  });

  testWidgets('深链 /settings 直达设置 tab', (tester) async {
    await tester.pumpWidget(app('/settings', await seedStore()));
    await tester.pumpAndSettle();

    expect(bar(tester).selectedIndex, 3);
    expect(find.text('未配对服务器'), findsOneWidget);
  });

  testWidgets('深链 /logs 直达日志 tab', (tester) async {
    await tester.pumpWidget(app('/logs', await seedStore()));
    await tester.pumpAndSettle();

    expect(bar(tester).selectedIndex, 2);
    expect(find.text('运行日志'), findsOneWidget);
  });

  testWidgets('深链 /notes 直达笔记 tab', (tester) async {
    await tester.pumpWidget(app('/notes', await seedStore()));
    await tester.pumpAndSettle();

    expect(bar(tester).selectedIndex, 1);
    expect(find.text('买牛奶'), findsOneWidget);
    expect(find.byType(TextField), findsOneWidget);
  });
}
