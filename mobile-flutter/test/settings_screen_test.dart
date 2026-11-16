import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:package_info_plus/package_info_plus.dart';
import 'package:qianxun_mobile/app/theme/qx_theme.dart';
import 'package:qianxun_mobile/core/app_info.dart';
import 'package:qianxun_mobile/core/qx_log.dart';
import 'package:qianxun_mobile/data/server/qx_server_config.dart';
import 'package:qianxun_mobile/data/store/connection_store.dart';
import 'package:qianxun_mobile/data/store/secure_kv.dart';
import 'package:qianxun_mobile/features/connections/application/connections_controller.dart';
import 'package:qianxun_mobile/features/server/application/server_fleet_controller.dart';
import 'package:qianxun_mobile/features/settings/presentation/settings_screen.dart';
import 'package:shared_preferences/shared_preferences.dart';

/// B2 任务2：设置页——服务器与凭据状态、重新配对入口、清除凭据
/// 二次确认、设备改名、日志级别持久化、版本串单一来源、凭据失效出口。
class _RecordingConnectionStore implements ConnectionStore {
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
  final savedConfigs = <QxServerConfig>[];

  @override
  Future<QxServerConfig?> load() => Completer<QxServerConfig?>().future;

  @override
  Future<void> save(QxServerConfig config) async {
    savedConfigs.add(config);
  }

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
  const config = QxServerConfig(
    server: 'https://192.0.2.20:8443',
    deviceId: 'd-1',
    deviceToken: '0123456789abcdef0123456789abcdef',
    deviceName: '我的手机',
  );
  const conn = Connection(
    id: 'c1',
    name: '测试电脑',
    url: 'https://192.0.2.10:8443',
    addedAt: 1700000000000,
  );

  setUp(() {
    SharedPreferences.setMockInitialValues({});
    qxlog.minLevel = QxLevel.info;
    PackageInfo.setMockInitialValues(
      appName: '千寻',
      packageName: 'com.qianxun.mobile',
      version: '0.3.9',
      buildNumber: '30022',
      buildSignature: '',
    );
  });

  Widget app({
    required _RecordingConnectionStore connStore,
    required _NeverServerStore serverStore,
    required CredentialVault vault,
    ServerFleetState fleetInitial = const ServerFleetState(),
    List<Connection> connections = const [],
  }) {
    return ProviderScope(
      overrides: [
        credentialVaultProvider.overrideWithValue(vault),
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
        home: const SettingsScreen(),
      ),
    );
  }

  CredentialVault memoryVault() =>
      CredentialVault(secure: MemorySecureKv(), legacy: PrefsKv());

  testWidgets('版本信息来自 package_info_plus（单一来源）', (tester) async {
    await QxAppInfo.init();
    await tester.pumpWidget(app(
      connStore: _RecordingConnectionStore(),
      serverStore: _NeverServerStore(),
      vault: memoryVault(),
    ));
    await tester.pumpAndSettle();

    expect(QxAppInfo.displayVersion, 'v0.3.9+30022');
    expect(QxAppInfo.userAgent, 'QianxunMobile/0.3.9 (Flutter)');
    expect(find.text('个人代码工作台 · v0.3.9+30022'), findsOneWidget);
  });

  testWidgets('未配对：空态 + 配对入口', (tester) async {
    await tester.pumpWidget(app(
      connStore: _RecordingConnectionStore(),
      serverStore: _NeverServerStore(),
      vault: memoryVault(),
    ));
    await tester.pumpAndSettle();

    expect(find.text('未配对服务器'), findsOneWidget);
    expect(find.widgetWithText(FilledButton, '配对'), findsOneWidget);
    expect(find.text('设备改名'), findsNothing);
    expect(find.text('已加密保存'), findsOneWidget);
  });

  testWidgets('已配对：地址/设备名/重新配对/改名/移除', (tester) async {
    await tester.pumpWidget(app(
      connStore: _RecordingConnectionStore(),
      serverStore: _NeverServerStore(),
      vault: memoryVault(),
      fleetInitial: const ServerFleetState(config: config),
    ));
    await tester.pumpAndSettle();

    expect(find.text('192.0.2.20'), findsOneWidget);
    expect(find.text('我的手机'), findsOneWidget);
    expect(find.text('重新配对'), findsOneWidget);
    expect(find.text('设备改名'), findsOneWidget);
    expect(find.text('移除此服务器'), findsOneWidget);
  });

  testWidgets('设备改名：弹框输入→控制器更新', (tester) async {
    final serverStore = _NeverServerStore();
    await tester.pumpWidget(app(
      connStore: _RecordingConnectionStore(),
      serverStore: serverStore,
      vault: memoryVault(),
      fleetInitial: const ServerFleetState(config: config),
    ));
    await tester.pumpAndSettle();

    await tester.tap(find.text('设备改名'));
    await tester.pumpAndSettle();
    expect(find.text('本机在服务器上的名字'), findsOneWidget);

    await tester.enterText(find.byType(TextField), '新名字');
    await tester.tap(find.text('保存'));
    await tester.pumpAndSettle();

    expect(serverStore.savedConfigs.last.deviceName, '新名字');
  });

  testWidgets('移除此服务器：二次确认，取消不删', (tester) async {
    final serverStore = _NeverServerStore();
    await tester.pumpWidget(app(
      connStore: _RecordingConnectionStore(),
      serverStore: serverStore,
      vault: memoryVault(),
      fleetInitial: const ServerFleetState(config: config),
    ));
    await tester.pumpAndSettle();

    await tester.tap(find.text('移除此服务器'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(serverStore.cleared, isFalse);

    await tester.tap(find.text('移除此服务器'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('移除'));
    await tester.pumpAndSettle();
    expect(serverStore.cleared, isTrue);
    expect(find.text('已移除服务器记录（服务器侧注册不受影响）。'), findsOneWidget);
  });

  testWidgets('清除凭据：二次确认，取消不删；确认清空连接与服务器', (tester) async {
    final connStore = _RecordingConnectionStore();
    final serverStore = _NeverServerStore();
    await tester.pumpWidget(app(
      connStore: connStore,
      serverStore: serverStore,
      vault: memoryVault(),
      fleetInitial: const ServerFleetState(config: config),
      connections: const [conn],
    ));
    await tester.pumpAndSettle();

    await tester.tap(find.text('清除凭据'));
    await tester.pumpAndSettle();
    expect(
      find.text('将清除本机保存的全部连接与服务器凭据，需重新配对。'),
      findsOneWidget,
    );
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(connStore.saved, isEmpty);
    expect(serverStore.cleared, isFalse);

    await tester.tap(find.text('清除凭据'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('清除'));
    await tester.pumpAndSettle();
    expect(connStore.saved.last, isEmpty);
    expect(serverStore.cleared, isTrue);
    expect(find.text('凭据已清除，请重新配对。'), findsOneWidget);
  });

  testWidgets('日志级别：选择即生效并持久化', (tester) async {
    await tester.pumpWidget(app(
      connStore: _RecordingConnectionStore(),
      serverStore: _NeverServerStore(),
      vault: memoryVault(),
    ));
    await tester.pumpAndSettle();

    await tester.tap(find.byType(DropdownButton<QxLevel>));
    await tester.pumpAndSettle();
    await tester.tap(find.text('DEBUG').last);
    await tester.pumpAndSettle();

    expect(qxlog.minLevel, QxLevel.debug);
    final prefs = await SharedPreferences.getInstance();
    expect(prefs.getString(QxLog.levelPrefsKey), 'DEBUG');
  });

  testWidgets('凭据失效：横幅 + 重新配对出口', (tester) async {
    final vault = memoryVault()..invalid.value = true;
    await tester.pumpWidget(app(
      connStore: _RecordingConnectionStore(),
      serverStore: _NeverServerStore(),
      vault: vault,
    ));
    await tester.pumpAndSettle();

    expect(find.text('凭据已失效，请重新配对'), findsOneWidget);
    // FilledButton.icon 运行时是私有子类 _FilledButtonWithIcon，byType 不命中，按文案找。
    expect(find.text('重新配对'), findsOneWidget);
    expect(find.text('加密存储不可用'), findsOneWidget);
  });
}
