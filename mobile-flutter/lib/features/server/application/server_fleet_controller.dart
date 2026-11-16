import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../../core/poll_backoff.dart';
import '../../../data/server/pair_code.dart';
import '../../../data/server/qx_server_client.dart';
import '../../../data/server/qx_server_config.dart';
import '../../../data/store/connection_store.dart';
import '../../../data/store/secure_kv.dart';
import '../../connections/application/connections_controller.dart';

/// `qx.server.v1` 仓库（凭据走 Keystore，测试可 override vault）。
final serverStoreProvider = Provider<QxServerStore>(
    (ref) => QxServerStore(vault: ref.watch(credentialVaultProvider)));

/// qx-server HTTP 客户端（DshPage 的服务器分支也直接 new，不经 provider）。
final qxServerClientProvider =
    Provider<QxServerClient>((ref) => QxServerClient());

/// 服务器舰队控制器：配置加载 + 配对码兑换 + `/api/fleet` 轮询。
///
/// 构造即 `_bootstrap`（读 `qx.server.v1` → 有配置就立刻拉一次舰队）。
final serverFleetProvider =
    StateNotifierProvider<ServerFleetController, ServerFleetState>((ref) {
  return ServerFleetController(
    store: ref.watch(serverStoreProvider),
    client: ref.watch(qxServerClientProvider),
  );
});

/// 服务器舰队状态（M1）。
class ServerFleetState {
  const ServerFleetState({
    this.config,
    this.devices = const [],
    this.error,
    this.lastSyncAt,
    this.loading = false,
    this.pairing = false,
  });

  /// 已配置的服务器（null = 未配置，整个服务器段不显示）。
  final QxServerConfig? config;

  /// 最近一次舰队快照。
  final List<FleetDevice> devices;

  /// 持续性错误（轮询/配对失败的原因）。null = 正常。
  ///
  /// 与 LAN 侧的一次性 `notice` 不同：服务器错误是**持续状态**
  /// （公网链路断了就是断了），要一直显示到下一次成功。
  final String? error;
  final DateTime? lastSyncAt;
  final bool loading;

  /// 配对请求进行中（扫码提交 → 等 /api/pair/submit）。
  final bool pairing;

  bool get hasConfig => config != null;

  ServerFleetState copyWith({
    QxServerConfig? config,
    List<FleetDevice>? devices,
    String? error,
    bool clearError = false,
    DateTime? lastSyncAt,
    bool? loading,
    bool? pairing,
  }) =>
      ServerFleetState(
        config: config ?? this.config,
        devices: devices ?? this.devices,
        error: clearError ? null : (error ?? this.error),
        lastSyncAt: lastSyncAt ?? this.lastSyncAt,
        loading: loading ?? this.loading,
        pairing: pairing ?? this.pairing,
      );
}

/// 服务器舰队控制器。
///
/// 职责：配置持久化、配对码兑换、`/api/fleet` 轮询、错误退避。
/// 轮询策略（讨论轮定案：M1 纯 HTTP 轮询，WS 推送放后续）：
/// - 成功：30s 一拍；
/// - 失败：指数退避 30s → 60s → 120s → 240s 封顶——公网链路断了还
///   每 30s 打一发只会白白耗电，且 frps 侧日志全是噪音。
class ServerFleetController extends StateNotifier<ServerFleetState> {
  ServerFleetController({
    required QxServerStore store,
    required QxServerClient client,
  })  : _store = store,
        _client = client,
        super(const ServerFleetState()) {
    _bootstrap();
  }

  final QxServerStore _store;
  final QxServerClient _client;

  /// 只读快照：`state` 是 StateNotifier 保护成员，纯函数（如配对分派）
  /// 经此读取，不越权直触。
  ServerFleetState get snapshot => state;

  Timer? _pollTimer;
  int _failStreak = 0;
  bool _refreshing = false;

  /// 后台挂起（B2 生命周期）：暂停轮询，回前台恢复。
  bool _paused = false;

  @override
  void dispose() {
    _pollTimer?.cancel();
    _client.dispose();
    super.dispose();
  }

  Future<void> _bootstrap() async {
    final config = await _store.load();
    if (!mounted) return;
    if (config != null) {
      state = state.copyWith(config: config);
      unawaited(refresh());
      _schedulePoll();
    }
  }

  /// 进后台：停轮询（B2）。
  void pausePolling() {
    _paused = true;
    _pollTimer?.cancel();
    _pollTimer = null;
  }

  /// 回前台：立刻刷一次并恢复轮询（B2）。
  void resumePolling() {
    if (!_paused) return;
    _paused = false;
    if (state.config == null) return;
    unawaited(refresh());
    _schedulePoll();
  }

  /// 立即拉一次舰队（轮询与下拉刷新共用）。
  Future<void> refresh() async {
    final config = state.config;
    if (config == null || _refreshing) return;
    _refreshing = true;
    if (mounted) state = state.copyWith(loading: true);
    try {
      final result = await _client.fetchFleet(config);
      if (!mounted) return;
      switch (result) {
        case FleetOk(:final devices):
          _failStreak = 0;
          state = state.copyWith(
            devices: devices,
            clearError: true,
            lastSyncAt: DateTime.now(),
          );
        case FleetAuthFailed(:final message):
          _failStreak += 1;
          state = state.copyWith(error: message);
        case FleetUnreachable(:final message):
        case FleetBadReply(:final message):
          _failStreak += 1;
          state = state.copyWith(error: message);
      }
    } finally {
      _refreshing = false;
      if (mounted) state = state.copyWith(loading: false);
    }
  }

  /// 安排下一次轮询（统一退避策略 [pollBackoff]）。
  void _schedulePoll() {
    _pollTimer?.cancel();
    if (_paused) return;
    _pollTimer = Timer(pollBackoff(_failStreak), () async {
      if (!mounted || _paused) return;
      await refresh();
      if (mounted) _schedulePoll();
    });
  }

  /// 改本机在服务器上的设备名（B2 多设备管理）。
  Future<void> renameDevice(String name) async {
    final config = state.config;
    final trimmed = name.trim();
    if (config == null || trimmed.isEmpty) return;
    final next = config.copyWith(deviceName: trimmed);
    await _store.save(next);
    if (!mounted) return;
    state = state.copyWith(config: next);
  }

  /// 用完整配对码（扫码/粘贴的 qianxun://pair 或 /qx-pair 链接）配对。
  ///
  /// 成功 = 写入 `qx.server.v1` 并立刻拉一次舰队。
  Future<OpResult> pairWithCode(QrPairCode code, {String? deviceName}) async {
    if (isPairCodeExpired(code)) {
      return const OpResult.fail(
          '配对码已过期');
    }
    if (state.pairing) return const OpResult.fail('正在配对，请稍候。');
    state = state.copyWith(pairing: true);
    try {
      final result = await _client.pairSubmit(
        server: code.server,
        code: code.code,
        name: (deviceName ?? '').trim().isEmpty ? '手机' : deviceName!.trim(),
      );
      if (!mounted) return const OpResult.fail('已取消。');
      switch (result) {
        case PairSubmitOk(:final deviceId, :final deviceToken):
          final config = QxServerConfig(
            server: code.server,
            deviceId: deviceId,
            deviceToken: deviceToken,
            deviceName: (deviceName ?? '').trim().isEmpty
                ? '手机'
                : deviceName!.trim(),
          );
          await _store.save(config);
          if (!mounted) return const OpResult.ok('已配对。');
          final replaced = state.config != null &&
              state.config!.server != code.server;
          state = state.copyWith(config: config, clearError: true);
          unawaited(refresh());
          _schedulePoll();
          return OpResult.ok(replaced
              ? '已配对并切换到新服务器。'
              : '已添加到服务器设备列表。');
        case PairSubmitRejected(:final message):
          return OpResult.fail('配对失败：$message');
        case PairSubmitUnreachable(:final message):
          return OpResult.fail(message);
      }
    } finally {
      if (mounted) state = state.copyWith(pairing: false);
    }
  }

  /// 裸码配对（无相机的回退路径）：只有**已配置服务器**时才可用——
  /// 裸码里没有 server，凭空猜一个就是安全漏洞。
  Future<OpResult> pairBareCode(String code, {String? deviceName}) async {
    final config = state.config;
    if (config == null) {
      return const OpResult.fail('还没有配对服务器');
    }
    return pairWithCode(
      QrPairCode(server: config.server, code: code.trim()),
      deviceName: deviceName,
    );
  }

  /// 移除服务器记录（不清服务器侧的设备注册——吊销走 console，超出 M1）。
  Future<void> clearServer() async {
    _pollTimer?.cancel();
    await _store.clear();
    if (!mounted) return;
    state = const ServerFleetState();
  }

  /// 判断 id 是否服务器条目（`srv:` 前缀）。
  bool isServerEntryId(String id) => id.startsWith(_serverIdPrefix);
}

const String _serverIdPrefix = 'srv:';

/// 舰队 → 临时 `Connection` 列表（服务器段显示 + 路由跳转共用）。
///
/// **不落盘**：舰队是服务器投影，每次轮询重建。id 稳定
/// （`srv:<iid>`），所以 DshPage 的 family/`==` 语义不抖。
final fleetConnectionsProvider = Provider<List<Connection>>((ref) {
  final state = ref.watch(serverFleetProvider);
  final config = state.config;
  if (config == null) return const [];
  return [
    for (final device in state.devices)
      Connection.serverInstance(
        server: config.server,
        iid: device.id,
        name: device.displayName,
        deviceToken: config.deviceToken,
      ),
  ];
});

/// 按 id 找连接：先 LAN 持久列表，后服务器临时列表。
///
/// 路由层（app.dart 的 deep link / 选中恢复）用这一个入口，别再各查各的。
final connectionByIdProvider = Provider.family<Connection?, String>((ref, id) {
  final connectionsState = ref.watch(connectionsControllerProvider);
  if (connectionsState is ConnectionsReady) {
    for (final c in connectionsState.list) {
      if (c.id == id) return c;
    }
  }
  for (final c in ref.watch(fleetConnectionsProvider)) {
    if (c.id == id) return c;
  }
  return null;
});
