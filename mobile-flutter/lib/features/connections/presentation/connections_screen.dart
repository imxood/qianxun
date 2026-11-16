import 'package:flutter/foundation.dart' show defaultTargetPlatform;
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../../app/theme/qx_tokens.dart';
import '../../../app/theme/qx_type.dart';
import '../../../app/theme/qx_semantic.dart';
import '../../../data/dsh/gateway_client.dart';
import '../../../data/dsh/pair_url.dart';
import '../../../data/server/pair_code.dart';
import '../../../data/server/qx_server_client.dart' show FleetDevice;
import '../../../data/store/connection_store.dart';
import '../../../shared/widgets/confirm_dialog.dart';
import '../../../shared/widgets/primitives.dart';
import '../../notes/application/notes_controller.dart';
import '../../server/application/server_fleet_controller.dart';
import '../../server/presentation/pair_scan_sheet.dart';
import '../../server/presentation/qr_image_decode.dart';
import '../application/connections_controller.dart';
import '../../../app/theme/qx_theme.dart';

/// 连接列表。
///
/// 这是「我的电脑」货架。设计目标：用户在地铁上掏出来，**1 秒内**知道
/// 哪台电脑现在能用。因此每行都带一个状态点 + 状态**文字** + 主机名，
/// 而不是让人去数色块。
class ConnectionsScreen extends ConsumerWidget {
  const ConnectionsScreen({super.key, required this.onOpen});

  final void Function(Connection conn) onOpen;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final state = ref.watch(connectionsControllerProvider);
    final controller = ref.read(connectionsControllerProvider.notifier);
    // 服务器舰队（M1）：配置 + 快照 + 临时 Connection 条目。
    final serverState = ref.watch(serverFleetProvider);
    final fleet = ref.watch(fleetConnectionsProvider);

    return Scaffold(
      body: SafeArea(
        bottom: false,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            _Header(
              onAdd: () => showAddConnectionSheet(context, ref),
            ),
            Expanded(
              child: switch (state) {
                ConnectionsLoading() => const Center(
                    child: SizedBox(
                      width: 22,
                      height: 22,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    ),
                  ),
                ConnectionsReady(:final list, :final notice, :final noticeIsError) =>
                  (list.isEmpty && fleet.isEmpty && !serverState.hasConfig)
                      ? EmptyHero(
                          title: '还没有连接任何电脑',
                          icon: Icons.qr_code_scanner_outlined,
                          action: FilledButton.icon(
                            onPressed: () => showAddConnectionSheet(context, ref),
                            icon: const Icon(Icons.add, size: 18),
                            label: const Text('添加电脑'),
                          ),
                        )
                      : RefreshIndicator(
                          onRefresh: () async {
                            await controller.refreshStatuses();
                            await ref.read(serverFleetProvider.notifier).refresh();
                          },
                          child: ListView(
                            padding: const EdgeInsets.fromLTRB(
                              QxSpace.l,
                              0,
                              QxSpace.l,
                              QxSpace.huge,
                            ),
                            children: [
                              const SizedBox(height: QxSpace.xs),
                              // ── 服务器段（M1）：云端舰队，经公网域名中转 ──
                              if (serverState.hasConfig) ...[
                                _ServerSectionHeader(
                                  serverHost: Uri.tryParse(
                                            serverState.config!.server,
                                          )?.host ??
                                          serverState.config!.server,
                                  lastSyncAt: serverState.lastSyncAt,
                                  onManage: () =>
                                      _showServerMenu(context, ref),
                                ),
                                if (serverState.error != null) ...[
                                  const SizedBox(height: QxSpace.s),
                                  InlineNotice(
                                    text: serverState.error!,
                                    isError: true,
                                  ),
                                ],
                                const SizedBox(height: QxSpace.s),
                                if (fleet.isEmpty)
                                  _ServerEmptyHint(loading: serverState.loading)
                                else ...[
                                  _ServerGroup(
                                    devices: serverState.devices,
                                    onOpen: (device) {
                                      final conn = fleet.firstWhere(
                                        (c) => c.iid == device.id,
                                        orElse: () => fleet.first,
                                      );
                                      onOpen(conn);
                                    },
                                  ),
                                ],
                                const SizedBox(height: QxSpace.xl),
                              ],
                              // ── LAN 段：直连局域网网关（原有形态） ──
                              if (list.isNotEmpty) ...[
                                _ConnectionGroup(
                                  connections: list,
                                  onOpen: (c) {
                                    controller.touch(c.id);
                                    onOpen(c);
                                  },
                                ),
                              ],
                              if (notice != null) ...[
                                const SizedBox(height: QxSpace.l),
                                InlineNotice(text: notice, isError: noticeIsError),
                              ],
                            ],
                          ),
                        ),
              },
            ),
          ],
        ),
      ),
    );
  }
}

class _Header extends StatelessWidget {
  const _Header({required this.onAdd});
  final VoidCallback onAdd;

  @override
  Widget build(BuildContext context) {
    return Padding(
      padding: const EdgeInsets.fromLTRB(
        QxSpace.l,
        QxSpace.l,
        QxSpace.l,
        QxSpace.m,
      ),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.center,
        children: [
          const Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text('连接', style: QxType.display),
              ],
            ),
          ),
          // 笔记/日志已移入底部导航（B2），头部只留添加入口。
          _IconAction(
            icon: Icons.add,
            tooltip: '添加电脑',
            onPressed: onAdd,
          ),
        ],
      ),
    );
  }
}

/// 圆形图标按钮。
class _IconAction extends StatelessWidget {
  const _IconAction({
    required this.icon,
    required this.onPressed,
    this.tooltip,
  });

  final IconData icon;
  final VoidCallback onPressed;
  final String? tooltip;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final button = Material(
      color: context.qx.surfaceRaised,
      borderRadius: BorderRadius.circular(22),
      child: InkWell(
        onTap: () {
          HapticFeedback.selectionClick();
          onPressed();
        },
        customBorder: const CircleBorder(),
        child: SizedBox(
          width: 44,
          height: 44,
          child: Icon(icon, size: 21, color: theme.colorScheme.onSurface),
        ),
      ),
    );
    return tooltip == null ? button : Tooltip(message: tooltip!, child: button);
  }
}

/// 连接分组卡片。
///
/// 用一个共享容器 + 分隔线，而不是每行一张卡：这是一个**列表**，不是
/// 一组互相独立的物体。逐行加卡会让长列表变成搓衣板。
class _ConnectionGroup extends StatelessWidget {
  const _ConnectionGroup({required this.connections, required this.onOpen});

  final List<Connection> connections;
  final void Function(Connection conn) onOpen;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);

    return DecoratedBox(
      decoration: theme.groupBox,
      child: ClipRRect(
        borderRadius: QxRadius.cardAll,
        child: Column(
          children: [
            for (var i = 0; i < connections.length; i++) ...[
              if (i > 0) Divider(height: 1, color: context.qx.hairline),
              _ConnectionRow(
                conn: connections[i],
                onOpen: () => onOpen(connections[i]),
                onMenu: () => _showRowMenu(context, connections[i]),
              ),
            ],
          ],
        ),
      ),
    );
  }
}

class _ConnectionRow extends ConsumerWidget {
  const _ConnectionRow({
    required this.conn,
    required this.onOpen,
    required this.onMenu,
  });

  final Connection conn;
  final VoidCallback onOpen;
  final VoidCallback onMenu;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final theme = Theme.of(context);
    final probe = ref.watch(connectionsControllerProvider.notifier).probeOf(conn.id);

    // 连接态与会话态是**两套词表**：连接只分「通不通」，不管 agent 在干嘛。
    // 所以这里用「在线 / DSH 未运行 / 离线」而不是会话的五态。
    final (connColor, statusText, pulsing) = switch (probe) {
      ProbeOk(:final info) => (
          info.dshReady ? context.qx.running : context.qx.waiting,
          info.dshReady ? '在线' : 'DSH 未启动',
          info.dshReady,
        ),
      ProbeUnreachable() => (context.qx.detached, '离线', false),
      ProbeUpstreamDown() => (context.qx.waiting, 'DSH 未运行', false),
      ProbeUnauthorized() => (context.qx.failed, '凭据失效', false),
      ProbeBadUrl() => (context.qx.failed, '链接无效', false),
      null => (theme.colorScheme.onSurfaceVariant, '检测中…', false),
    };

    return Semantics(
      button: true,
      label: '${conn.name}，$statusText，${conn.displayHost}',
      child: InkWell(
        onTap: onOpen,
        child: Padding(
          padding: const EdgeInsets.fromLTRB(
            QxSpace.l,
            QxSpace.m,
            QxSpace.s,
            QxSpace.m,
          ),
          child: Row(
            children: [
              StateDot.colored(color: connColor, animate: pulsing),
              const SizedBox(width: QxSpace.m),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      conn.name,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: QxType.body.copyWith(color: theme.colorScheme.onSurface),
                    ),
                    const SizedBox(height: 3),
                    Row(
                      children: [
                        Flexible(
                          child: Text(
                            conn.displayHost,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: QxType.ident.copyWith(
                              color: theme.colorScheme.onSurfaceVariant,
                            ),
                          ),
                        ),
                        Text(
                          '  ·  ',
                          style: QxType.caption.copyWith(
                            color: theme.colorScheme.onSurfaceVariant.withValues(alpha: 0.5),
                          ),
                        ),
                        // 状态用**文字**表达，颜色只是辅助——色觉障碍用户
                        // 必须能读到同样的信息。
                        Text(
                          statusText,
                          style: QxType.caption.copyWith(color: connColor),
                        ),
                      ],
                    ),
                  ],
                ),
              ),
              IconButton(
                onPressed: onMenu,
                icon: const Icon(Icons.more_horiz, size: 20),
                color: theme.colorScheme.onSurfaceVariant,
                tooltip: '更多操作',
                visualDensity: VisualDensity.compact,
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// 行内操作菜单。重命名 / 更新链接 / 删除。
Future<void> _showRowMenu(
  BuildContext context,
  Connection conn,
) {
  final controller = ProviderScope.containerOf(context, listen: false)
      .read(connectionsControllerProvider.notifier);
  return showModalBottomSheet<void>(
    context: context,
    builder: (sheetContext) => SafeArea(
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Padding(
            padding: const EdgeInsets.fromLTRB(
              QxSpace.xl,
              0,
              QxSpace.xl,
              QxSpace.m,
            ),
            child: Column(
              children: [
                Text(
                  conn.name,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: QxType.body.copyWith(
                    color: Theme.of(sheetContext).colorScheme.onSurface,
                  ),
                ),
                const SizedBox(height: 2),
                Text(
                  conn.displayHost,
                  style: QxType.ident.copyWith(
                    color: Theme.of(sheetContext).colorScheme.onSurfaceVariant,
                  ),
                ),
              ],
            ),
          ),
          const Divider(height: 1),
          _SheetAction(
            label: '重命名',
            icon: Icons.drive_file_rename_outline,
            onTap: () {
              Navigator.pop(sheetContext);
              _promptRename(context, controller, conn);
            },
          ),
          _SheetAction(
            label: '更新配对链接',
            icon: Icons.link,
            onTap: () {
              Navigator.pop(sheetContext);
              _promptUpdateUrl(context, controller, conn);
            },
          ),
          _SheetAction(
            label: '删除连接',
            icon: Icons.delete_outline,
            destructive: true,
            onTap: () async {
              Navigator.pop(sheetContext);
              if (!context.mounted) return;
              final ok = await showConfirmDialog(
                context,
                title: '删除连接',
                message: '「${conn.name}」的配对信息将被删除，需重新配对才能连接。',
                confirmLabel: '删除',
                destructive: true,
              );
              if (ok) controller.remove(conn.id);
            },
          ),
          const SizedBox(height: QxSpace.s),
        ],
      ),
    ),
  );
}

class _SheetAction extends StatelessWidget {
  const _SheetAction({
    required this.label,
    required this.icon,
    required this.onTap,
    this.destructive = false,
  });

  final String label;
  final IconData icon;
  final VoidCallback onTap;
  final bool destructive;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final color = destructive ? theme.colorScheme.error : theme.colorScheme.onSurface;
    return ListTile(
      onTap: () {
        HapticFeedback.selectionClick();
        onTap();
      },
      leading: Icon(icon, size: 20, color: color),
      title: Text(label, style: QxType.body.copyWith(color: color)),
      contentPadding: const EdgeInsets.symmetric(horizontal: QxSpace.xl),
      shape: const RoundedRectangleBorder(),
    );
  }
}

/// ── 服务器段（M1）─────────────────────────────────────────
///
/// 舰队条目与 LAN 行**刻意分开画**：LAN 行的状态来自本地探测
/// （GatewayClient.probe），服务器条目的状态来自 `/api/fleet` 快照
/// （online/qianxun/dsh 三个布尔），数据源不同，五态词表也不同。

class _ServerSectionHeader extends StatelessWidget {
  const _ServerSectionHeader({
    required this.serverHost,
    required this.lastSyncAt,
    required this.onManage,
  });

  final String serverHost;
  final DateTime? lastSyncAt;
  final VoidCallback onManage;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final sync = lastSyncAt == null
        ? ''
        : '同步于 ${lastSyncAt!.hour.toString().padLeft(2, '0')}:'
            '${lastSyncAt!.minute.toString().padLeft(2, '0')}';
    return Padding(
      padding: const EdgeInsets.fromLTRB(QxSpace.xs, QxSpace.s, QxSpace.xs, 0),
      child: Row(
        children: [
          Icon(
            Icons.cloud_outlined,
            size: 15,
            color: theme.colorScheme.onSurfaceVariant,
          ),
          const SizedBox(width: QxSpace.xs),
          Text(
            '服务器',
            style: QxType.caption.copyWith(
              color: theme.colorScheme.onSurfaceVariant,
            ),
          ),
          const SizedBox(width: QxSpace.s),
          Expanded(
            child: Text(
              serverHost,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: QxType.micro.copyWith(
                color:
                    theme.colorScheme.onSurfaceVariant.withValues(alpha: 0.7),
              ),
            ),
          ),
          if (sync.isNotEmpty)
            Text(
              sync,
              style: QxType.micro.copyWith(
                color:
                    theme.colorScheme.onSurfaceVariant.withValues(alpha: 0.6),
              ),
            ),
          const SizedBox(width: QxSpace.xs),
          IconButton(
            onPressed: onManage,
            icon: const Icon(Icons.tune, size: 17),
            color: theme.colorScheme.onSurfaceVariant,
            tooltip: '服务器管理',
            visualDensity: VisualDensity.compact,
          ),
        ],
      ),
    );
  }
}

/// 服务器舰队卡片（结构与 [_ConnectionGroup] 同款：共享容器 + 分隔线）。
class _ServerGroup extends StatelessWidget {
  const _ServerGroup({
    required this.devices,
    required this.onOpen,
  });

  final List<FleetDevice> devices;
  final void Function(FleetDevice device) onOpen;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return DecoratedBox(
      decoration: theme.groupBox,
      child: ClipRRect(
        borderRadius: QxRadius.cardAll,
        child: Column(
          children: [
            for (var i = 0; i < devices.length; i++) ...[
              if (i > 0) Divider(height: 1, color: context.qx.hairline),
              _ServerDeviceRow(
                device: devices[i],
                onOpen: () => onOpen(devices[i]),
              ),
            ],
          ],
        ),
      ),
    );
  }
}

class _ServerDeviceRow extends StatelessWidget {
  const _ServerDeviceRow({
    required this.device,
    required this.onOpen,
  });

  final FleetDevice device;
  final VoidCallback onOpen;

  /// 在线时的状态文案：带版本声明时显示「在线 · DSH v0.2.2-rc.2」。
  static String _onlineStatusText(FleetDevice device) {
    final v = device.dshVersion;
    return v == null ? '在线' : '在线 · DSH v$v';
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    // 服务端 fleet 快照没有「DSH 是否活着」的信号——`dsh` 字段是版本
    // 声明字符串（PC hello 的 meta.dsh 常量，非空永真；曾因按布尔解析
    // 恒 false 而误报「DSH 未启动」）。真实信号是页面能否加载，所以只
    // 分两档：online → 在线（脉冲）；!online → 离线。在线时顺带亮出
    // 版本声明（有滞后，轮询快照）。
    final (connColor, statusText, pulsing) = device.online
        ? (context.qx.running, _onlineStatusText(device), true)
        : (context.qx.detached, '离线', false);

    return Semantics(
      button: true,
      label: '${device.displayName}，$statusText',
      child: InkWell(
        onTap: onOpen,
        child: Padding(
          padding: const EdgeInsets.fromLTRB(
            QxSpace.l,
            QxSpace.m,
            QxSpace.s,
            QxSpace.m,
          ),
          child: Row(
            children: [
              StateDot.colored(color: connColor, animate: pulsing),
              const SizedBox(width: QxSpace.m),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      device.displayName,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style:
                          QxType.body.copyWith(color: theme.colorScheme.onSurface),
                    ),
                    const SizedBox(height: 3),
                    Text(
                      statusText,
                      style: QxType.caption.copyWith(color: connColor),
                    ),
                  ],
                ),
              ),
              // 服务器条目不可在手机侧删除/改名——那是服务器侧的注册
              // 信息（console 管），这里只展示。
            ],
          ),
        ),
      ),
    );
  }
}

/// 服务器段空态/加载中。空态给一个动作（docs/34 §4.1）。
class _ServerEmptyHint extends ConsumerWidget {
  const _ServerEmptyHint({required this.loading});

  final bool loading;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final theme = Theme.of(context);
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: QxSpace.l),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              if (loading) ...[
                const SizedBox(
                  width: 14,
                  height: 14,
                  child: CircularProgressIndicator(strokeWidth: 2),
                ),
                const SizedBox(width: QxSpace.s),
              ],
              Expanded(
                child: Text(
                  loading ? '正在从服务器同步设备…' : '服务器上还没有设备',
                  style: QxType.caption.copyWith(
                    color: theme.colorScheme.onSurfaceVariant
                        .withValues(alpha: 0.7),
                  ),
                ),
              ),
            ],
          ),
          if (!loading) ...[
            const SizedBox(height: QxSpace.s),
            TextButton.icon(
              onPressed: () => showAddConnectionSheet(context, ref),
              icon: const Icon(Icons.add, size: 18),
              label: const Text('添加设备'),
            ),
          ],
        ],
      ),
    );
  }
}

/// 服务器管理菜单。
Future<void> _showServerMenu(BuildContext context, WidgetRef ref) {
  final fleetController = ref.read(serverFleetProvider.notifier);
  final config = ref.read(serverFleetProvider).config;
  final host =
      Uri.tryParse(config?.server ?? '')?.host ?? (config?.server ?? '未知');
  return showModalBottomSheet<void>(
    context: context,
    builder: (sheetContext) => SafeArea(
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Padding(
            padding: const EdgeInsets.fromLTRB(
              QxSpace.xl,
              0,
              QxSpace.xl,
              QxSpace.m,
            ),
            child: Column(
              children: [
                Text(
                  host,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: QxType.body.copyWith(
                    color: Theme.of(sheetContext).colorScheme.onSurface,
                  ),
                ),
                const SizedBox(height: 2),
                Text(
                  config?.deviceName == null || config!.deviceName.isEmpty
                      ? '已配对'
                      : '以「${config.deviceName}」配对',
                  style: QxType.caption.copyWith(
                    color: Theme.of(sheetContext).colorScheme.onSurfaceVariant,
                  ),
                ),
              ],
            ),
          ),
          const Divider(height: 1),
          _SheetAction(
            label: '添加设备（扫码 / 粘贴配对码）',
            icon: Icons.qr_code_scanner_outlined,
            onTap: () {
              Navigator.pop(sheetContext);
              showAddConnectionSheet(context, ref);
            },
          ),
          _SheetAction(
            label: '设备改名',
            icon: Icons.drive_file_rename_outline,
            onTap: () async {
              Navigator.pop(sheetContext);
              if (!context.mounted) return;
              final name = await promptText(
                context,
                title: '设备改名',
                initial: config?.deviceName ?? '',
                hint: '本机在服务器上的名字',
              );
              if (name == null || !context.mounted) return;
              await fleetController.renameDevice(name);
            },
          ),
          _SheetAction(
            label: '移除此服务器',
            icon: Icons.cloud_off_outlined,
            destructive: true,
            onTap: () async {
              Navigator.pop(sheetContext);
              if (!context.mounted) return;
              final ok = await showConfirmDialog(
                context,
                title: '移除此服务器',
                message: '将删除本机的服务器配对记录，服务器侧注册不受影响。',
                confirmLabel: '移除',
                destructive: true,
              );
              if (!ok || !context.mounted) return;
              await clearServerAndNotify(context, ref);
            },
          ),
          const SizedBox(height: QxSpace.s),
        ],
      ),
    ),
  );
}

/// 移除服务器记录 + 笔记解绑 + 提示（连接页与设置页共用，B2）。
Future<void> clearServerAndNotify(BuildContext context, WidgetRef ref) async {
  final container = ProviderScope.containerOf(context, listen: false);
  await ref.read(serverFleetProvider.notifier).clearServer();
  await resetNotesForServerChange(container);
  if (!context.mounted) return;
  ScaffoldMessenger.of(context).showSnackBar(
    const SnackBar(content: Text('已移除服务器记录（服务器侧注册不受影响）。')),
  );
}

/// 单行文本输入弹框（改名用）。取消返回 null。
Future<String?> promptText(
  BuildContext context, {
  required String title,
  String initial = '',
  String hint = '',
}) {
  final controller = TextEditingController(text: initial);
  return showDialog<String>(
    context: context,
    builder: (dialogContext) => AlertDialog(
      title: Text(title),
      content: TextField(
        controller: controller,
        autofocus: true,
        maxLength: 30,
        style: QxType.body,
        decoration: InputDecoration(hintText: hint),
        onSubmitted: (v) => Navigator.pop(dialogContext, v.trim()),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.pop(dialogContext),
          child: const Text('取消'),
        ),
        FilledButton(
          onPressed: () => Navigator.pop(dialogContext, controller.text.trim()),
          child: const Text('保存'),
        ),
      ],
    ),
  );
}

/// 添加连接的底部弹层。
///
/// 输入分派（[submitPairInput]）：**先服务器码、后 LAN 链接、最后裸码**
/// ——同一文本框吃三种格式，不逼用户选模式（讨论轮定案：UI 一个入口）。
Future<void> showAddConnectionSheet(BuildContext context, WidgetRef ref) {
  return showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    builder: (_) => const _AddConnectionSheet(),
  );
}

/// 扫码 → 解析 → 配对。扫码结果与粘贴走同一条分派逻辑。
///
/// ⚠️ 控制器必须**在弹层还在树上时**捕获（参数传入）——弹层 pop 之后
/// 它的 WidgetRef 已卸载，再用会抛「ref after dispose」。
Future<void> scanAndPair(
  BuildContext context,
  ServerFleetController fleet,
  ConnectionsController connections, {
  Future<void> Function()? onServerChanged,
}) async {
  final raw = await showQrPairScanSheet(context);
  if (raw == null || raw.trim().isEmpty) return;
  final result = await performPairSubmit(
    fleet,
    connections,
    raw,
    onServerChanged: onServerChanged,
  );
  if (!context.mounted) return;
  ScaffoldMessenger.of(context).showSnackBar(
    SnackBar(
      content: Text(result.isOk ? (result.message ?? '已添加。') : result.error!),
    ),
  );
}

/// 配对输入分派核心（纯控制器操作，可测）。返回 [OpResult]
/// （ok 带成功文案 / fail 带原因）。
///
/// [onServerChanged]：服务器**换绑**（配到另一台服务器）成功后回调，
/// 调用方用来让笔记解绑重拉（B2）。同服务器重复配对不触发。
Future<OpResult> performPairSubmit(
  ServerFleetController fleet,
  ConnectionsController connections,
  String raw, {
  String manualName = '',
  Future<void> Function()? onServerChanged,
}) async {
  final text = raw.trim();
  if (text.isEmpty) {
    return const OpResult.fail('先粘贴配对链接或配对码。');
  }
  // 1) 服务器配对码（qianxun://pair… 或 https://…/qx-pair?code=…）。
  final serverCode = tryParsePairCode(text);
  if (serverCode != null) {
    final oldServer = fleet.snapshot.config?.server;
    final result = await fleet.pairWithCode(serverCode);
    if (result.isOk &&
        onServerChanged != null &&
        fleet.snapshot.config?.server != oldServer) {
      await onServerChanged();
    }
    return result;
  }
  // 2) LAN 网关配对链接（http://…/qx-gate?code=…，原有形态）。
  if (PairUrl.tryParse(text) != null) {
    return connections.add(text, manualName: manualName);
  }
  // 3) 裸码回退：只配过服务器才可用（裸码里没有 server，凭空猜就是漏洞）。
  if (RegExp(r'^[A-Za-z0-9_-]{6,}$').hasMatch(text)) {
    return fleet.pairBareCode(text);
  }
  return const OpResult.fail('没认出这是配对链接，请粘贴完整链接或重新扫码。');
}

/// 配对输入分派（ref 包装层，弹层内粘贴提交用）。
Future<OpResult> submitPairInput(
  WidgetRef ref,
  String raw, {
  String manualName = '',
  Future<void> Function()? onServerChanged,
}) {
  return performPairSubmit(
    ref.read(serverFleetProvider.notifier),
    ref.read(connectionsControllerProvider.notifier),
    raw,
    manualName: manualName,
    onServerChanged: onServerChanged,
  );
}

/// 当前平台是否可以拉起相机扫码（桌面/测试环境没有相机）。
bool get scanAvailable =>
    defaultTargetPlatform == TargetPlatform.android ||
    defaultTargetPlatform == TargetPlatform.iOS;

class _AddConnectionSheet extends ConsumerStatefulWidget {
  const _AddConnectionSheet();

  @override
  ConsumerState<_AddConnectionSheet> createState() => _AddConnectionSheetState();
}

class _AddConnectionSheetState extends ConsumerState<_AddConnectionSheet> {
  final _url = TextEditingController();
  final _name = TextEditingController();
  String? _error;
  bool _busy = false;

  @override
  void dispose() {
    _url.dispose();
    _name.dispose();
    super.dispose();
  }

  Future<void> _submit() async {
    if (_busy) return;
    setState(() {
      _busy = true;
      _error = null;
    });
    // container 在 pop 后仍有效（WidgetRef 会卸载，见 scanAndPair 注释）。
    final container = ProviderScope.containerOf(context, listen: false);
    final result = await submitPairInput(
      ref,
      _url.text,
      manualName: _name.text,
      onServerChanged: () => resetNotesForServerChange(container),
    );
    if (!mounted) return;
    setState(() {
      _busy = false;
      if (result.isOk) {
        Navigator.pop(context);
      } else {
        _error = result.error;
      }
    });
  }

  /// 从图片识别二维码 → 走与扫码/粘贴同一条 [performPairSubmit] 分派链。
  /// 取消：静默留在弹层；识别失败/配对失败：InlineNotice 可读错误，不崩。
  Future<void> _pickImageAndPair() async {
    if (_busy) return;
    setState(() {
      _busy = true;
      _error = null;
    });
    // ⚠️ 控制器必须在弹层还在树上时捕获——pop 之后
    // 这个 State 的 WidgetRef 已卸载，再 read 会抛。
    final fleet = ref.read(serverFleetProvider.notifier);
    final connections = ref.read(connectionsControllerProvider.notifier);
    final container = ProviderScope.containerOf(context, listen: false);
    final picked = await decodeQrFromImage();
    if (!mounted) return;
    if (picked.cancelled) {
      // 用户取消选图：静默，恢复按钮。
      setState(() => _busy = false);
      return;
    }
    if (picked.raw == null) {
      setState(() {
        _busy = false;
        _error = picked.error;
      });
      return;
    }
    final result = await performPairSubmit(
      fleet,
      connections,
      picked.raw!,
      onServerChanged: () => resetNotesForServerChange(container),
    );
    if (!mounted) return;
    if (result.isOk) {
      Navigator.pop(context);
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text(result.message ?? '已添加。')),
      );
      return;
    }
    setState(() {
      _busy = false;
      _error = result.error;
    });
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final inset = MediaQuery.of(context).viewInsets.bottom;

    return Padding(
      padding: EdgeInsets.fromLTRB(
        QxSpace.l,
        0,
        QxSpace.l,
        QxSpace.l + inset,
      ),
      child: SingleChildScrollView(
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          mainAxisSize: MainAxisSize.min,
          children: [
            const Text('添加电脑', style: QxType.title),
            const SizedBox(height: QxSpace.xs),
            Text(
              '电脑端「设置 → 远程访问」生成二维码',
              style: QxType.caption.copyWith(color: theme.colorScheme.onSurfaceVariant),
            ),
            const SizedBox(height: QxSpace.l),
            if (scanAvailable) ...[
              FilledButton.icon(
                onPressed: _busy
                    ? null
                    : () async {
                        // ⚠️ 控制器必须在弹层还在树上时捕获——pop 之后
                        // 这个 State 的 WidgetRef 已卸载，再 read 会抛。
                        final fleet = ref.read(serverFleetProvider.notifier);
                        final connections =
                            ref.read(connectionsControllerProvider.notifier);
                        final container =
                            ProviderScope.containerOf(context, listen: false);
                        Navigator.pop(context);
                        await scanAndPair(
                          context,
                          fleet,
                          connections,
                          onServerChanged: () =>
                              resetNotesForServerChange(container),
                        );
                      },
                icon: const Icon(Icons.qr_code_scanner, size: 20),
                label: const Text('扫描二维码'),
              ),
              const SizedBox(height: QxSpace.m),
              OutlinedButton.icon(
                onPressed: _busy ? null : _pickImageAndPair,
                icon: const Icon(Icons.image_outlined, size: 20),
                label: const Text('从图片识别二维码'),
              ),
              const SizedBox(height: QxSpace.m),
              Row(
                children: [
                  const Expanded(child: Divider()),
                  Padding(
                    padding: const EdgeInsets.symmetric(horizontal: QxSpace.m),
                    child: Text(
                      '或粘贴',
                      style: QxType.micro.copyWith(
                        color: theme.colorScheme.onSurfaceVariant,
                      ),
                    ),
                  ),
                  const Expanded(child: Divider()),
                ],
              ),
              const SizedBox(height: QxSpace.m),
            ],
            TextField(
              controller: _url,
              autofocus: !scanAvailable,
              minLines: 1,
              maxLines: 3,
              keyboardType: TextInputType.url,
              autocorrect: false,
              enableSuggestions: false,
              style: QxType.code,
              decoration: const InputDecoration(
                hintText: '配对链接或配对码',
                prefixIcon: Icon(Icons.link, size: 20),
              ),
              onChanged: (_) {
                if (_error != null) setState(() => _error = null);
              },
            ),
            const SizedBox(height: QxSpace.m),
            TextField(
              controller: _name,
              style: QxType.body,
              textInputAction: TextInputAction.done,
              decoration: const InputDecoration(
                hintText: '名称',
                prefixIcon: Icon(Icons.badge_outlined, size: 20),
              ),
              onSubmitted: (_) => _submit(),
            ),
            if (_error != null) ...[
              const SizedBox(height: QxSpace.m),
              InlineNotice(text: _error!, isError: true),
            ],
            const SizedBox(height: QxSpace.xl),
            FilledButton(
              onPressed: _busy ? null : _submit,
              child: _busy
                  ? const SizedBox(
                      width: 18,
                      height: 18,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    )
                  : const Text('连接'),
            ),
            const SizedBox(height: QxSpace.s),
          ],
        ),
      ),
    );
  }
}

Future<void> _promptRename(
  BuildContext context,
  ConnectionsController connections,
  Connection conn,
) async {
  final name = await promptText(
    context,
    title: '重命名',
    initial: conn.name,
    hint: '名称',
  );
  if (name == null || name.isEmpty) return;
  connections.rename(conn.id, name);
}

Future<void> _promptUpdateUrl(
  BuildContext context,
  ConnectionsController connections,
  Connection conn,
) {
  final field = TextEditingController(text: conn.url);
  String? error;
  return showDialog<void>(
    context: context,
    builder: (dialogContext) => StatefulBuilder(
      builder: (ctx, setState) => AlertDialog(
        title: const Text('更新配对链接'),
        content: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            TextField(
              controller: field,
              autofocus: true,
              minLines: 2,
              maxLines: 4,
              keyboardType: TextInputType.url,
              autocorrect: false,
              style: QxType.code,
              decoration: const InputDecoration(hintText: 'http://…/qx-gate?code=…'),
            ),
            if (error != null) ...[
              const SizedBox(height: QxSpace.m),
              InlineNotice(text: error!, isError: true),
            ],
          ],
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(dialogContext),
            child: const Text('取消'),
          ),
          TextButton(
            onPressed: () {
              final result = connections.updateUrl(conn.id, field.text);
              if (result.isOk) {
                Navigator.pop(dialogContext);
              } else {
                setState(() => error = result.error);
              }
            },
            child: const Text('保存'),
          ),
        ],
      ),
    ),
  );
}
