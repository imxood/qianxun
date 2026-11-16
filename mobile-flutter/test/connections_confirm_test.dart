import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:qianxun_mobile/app/theme/qx_theme.dart';
import 'package:qianxun_mobile/data/server/qx_server_config.dart';
import 'package:qianxun_mobile/data/store/connection_store.dart';
import 'package:qianxun_mobile/features/connections/application/connections_controller.dart';
import 'package:qianxun_mobile/features/connections/presentation/connections_screen.dart';
import 'package:qianxun_mobile/features/server/application/server_fleet_controller.dart';

/// B0：删除连接 / 移除服务器二次确认 + 服务器空态动作按钮
/// （docs/34 §4.1/§4.2）。
///
/// stub 控制器的 store.load() 永不完成 → 引导卡住，不建探测定时器、
/// 不联网；状态直接注入，只测 UI 行为。
class _NeverConnectionStore implements ConnectionStore {
  final saved = <List<Connection>>[];

  @override
  Future<List<Connection>> load() => Completer<List<Connection>>().future;

  @override
  Future<void> save(List<Connection> connections) async {
    saved.add(connections);
  }
}

class _StubConnectionsController extends ConnectionsController {
  _StubConnectionsController(super.store, List<Connection> list) {
    state = ConnectionsReady(list);
  }

  @override
  Future<void> refreshStatuses() async {}
}

class _NeverServerStore implements QxServerStore {
  bool cleared = false;

  @override
  Future<QxServerConfig?> load() => Completer<QxServerConfig?>().future;

  @override
  Future<void> save(QxServerConfig config) async {}

  @override
  Future<void> clear() async {
    cleared = true;
  }
}

class _StubFleetController extends ServerFleetController {
  _StubFleetController({
    required super.store,
    required super.client,
    required ServerFleetState initial,
  }) {
    state = initial;
  }
}

void main() {
  // RFC5737 占位地址，不入库真实端点。
  const conn = Connection(
    id: 'c1',
    name: '测试电脑',
    url: 'https://192.0.2.10:8443',
    addedAt: 1700000000000,
  );
  const config = QxServerConfig(
    server: 'https://srv.test',
    deviceId: 'd-1',
    deviceToken: '0123456789abcdef0123456789abcdef',
  );

  Widget app({
    required _NeverConnectionStore connStore,
    required _NeverServerStore serverStore,
    required List<Connection> connections,
    required ServerFleetState fleetInitial,
  }) {
    return ProviderScope(
      overrides: [
        connectionStoreProvider.overrideWithValue(connStore),
        connectionsControllerProvider.overrideWith(
          (ref) => _StubConnectionsController(
            ref.watch(connectionStoreProvider),
            connections,
          ),
        ),
        serverStoreProvider.overrideWithValue(serverStore),
        serverFleetProvider.overrideWith(
          (ref) => _StubFleetController(
            store: ref.watch(serverStoreProvider),
            client: ref.watch(qxServerClientProvider),
            initial: fleetInitial,
          ),
        ),
      ],
      child: MaterialApp(
        theme: QxTheme.dark(),
        home: ConnectionsScreen(onOpen: (_) {}),
      ),
    );
  }

  testWidgets('删除连接需二次确认：取消保留，确认才删', (tester) async {
    final connStore = _NeverConnectionStore();
    final serverStore = _NeverServerStore();
    await tester.pumpWidget(app(
      connStore: connStore,
      serverStore: serverStore,
      connections: [conn],
      fleetInitial: const ServerFleetState(),
    ));
    await tester.pumpAndSettle();
    expect(find.text('测试电脑'), findsOneWidget);

    Future<void> openDelete() async {
      await tester.tap(find.byTooltip('更多操作'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('删除连接'));
      await tester.pumpAndSettle();
    }

    await openDelete();
    expect(find.text('删除连接'), findsOneWidget);
    expect(find.textContaining('重新配对'), findsOneWidget);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(find.text('测试电脑'), findsOneWidget);
    expect(connStore.saved, isEmpty);

    await openDelete();
    await tester.tap(find.text('删除'));
    await tester.pumpAndSettle();
    expect(find.text('测试电脑'), findsNothing);
    expect(connStore.saved.last, isEmpty);
  });

  testWidgets('移除服务器需二次确认；服务器空态有「添加设备」按钮',
      (tester) async {
    final connStore = _NeverConnectionStore();
    final serverStore = _NeverServerStore();
    await tester.pumpWidget(app(
      connStore: connStore,
      serverStore: serverStore,
      connections: const [],
      fleetInitial: const ServerFleetState(config: config, devices: []),
    ));
    await tester.pumpAndSettle();
    expect(find.text('服务器上还没有设备'), findsOneWidget);
    expect(find.text('添加设备'), findsOneWidget);

    Future<void> openRemove() async {
      await tester.tap(find.byTooltip('服务器管理'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('移除此服务器'));
      await tester.pumpAndSettle();
    }

    await openRemove();
    expect(find.text('移除此服务器'), findsOneWidget);
    expect(find.textContaining('服务器侧注册不受影响'), findsOneWidget);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(find.text('服务器上还没有设备'), findsOneWidget);
    expect(serverStore.cleared, isFalse);

    await openRemove();
    await tester.tap(find.text('移除'));
    await tester.pumpAndSettle();
    expect(serverStore.cleared, isTrue);
    expect(find.text('服务器上还没有设备'), findsNothing);
    expect(
      find.text('已移除服务器记录（服务器侧注册不受影响）。'),
      findsOneWidget,
    );
  });
}