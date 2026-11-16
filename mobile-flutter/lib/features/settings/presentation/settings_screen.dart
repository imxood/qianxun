import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../../app/theme/qx_semantic.dart';
import '../../../app/theme/qx_tokens.dart';
import '../../../app/theme/qx_type.dart';
import '../../../core/app_info.dart';
import '../../../core/qx_log.dart';
import '../../../data/store/secure_kv.dart';
import '../../../shared/widgets/confirm_dialog.dart';
import '../../../shared/widgets/primitives.dart';
import '../../connections/application/connections_controller.dart';
import '../../connections/presentation/connections_screen.dart';
import '../../notes/application/notes_controller.dart';
import '../../server/application/server_fleet_controller.dart';

/// 设置页（B2）：服务器与凭据、日志级别、版本与关于。
///
/// 凭据失效（Keystore 密钥丢失/存储不可用）时顶部给出自助出口：
/// 「凭据已失效，请重新配对」+ 重新配对按钮。
class SettingsScreen extends ConsumerStatefulWidget {
  const SettingsScreen({super.key});

  @override
  ConsumerState<SettingsScreen> createState() => _SettingsScreenState();
}

class _SettingsScreenState extends ConsumerState<SettingsScreen> {
  Future<void> _clearCredentials() async {
    final ok = await showConfirmDialog(
      context,
      title: '清除凭据',
      message: '将清除本机保存的全部连接与服务器凭据，需重新配对。',
      confirmLabel: '清除',
      destructive: true,
    );
    if (!ok || !mounted) return;
    final container = ProviderScope.containerOf(context, listen: false);
    ref.read(connectionsControllerProvider.notifier).clearAll();
    await ref.read(serverFleetProvider.notifier).clearServer();
    await resetNotesForServerChange(container);
    if (!mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(
      const SnackBar(content: Text('凭据已清除，请重新配对。')),
    );
  }

  Future<void> _renameDevice() async {
    final config = ref.read(serverFleetProvider).config;
    if (config == null) return;
    final name = await promptText(
      context,
      title: '设备改名',
      initial: config.deviceName,
      hint: '本机在服务器上的名字',
    );
    if (name == null || !mounted) return;
    await ref.read(serverFleetProvider.notifier).renameDevice(name);
  }

  Future<void> _removeServer() async {
    final ok = await showConfirmDialog(
      context,
      title: '移除此服务器',
      message: '将删除本机的服务器配对记录，服务器侧注册不受影响。',
      confirmLabel: '移除',
      destructive: true,
    );
    if (!ok || !mounted) return;
    await clearServerAndNotify(context, ref);
  }

  @override
  Widget build(BuildContext context) {
    final fleet = ref.watch(serverFleetProvider);
    final vault = ref.watch(credentialVaultProvider);
    final config = fleet.config;
    final qx = context.qx;

    return Scaffold(
      appBar: AppBar(title: const Text('设置')),
      body: ValueListenableBuilder<bool>(
        valueListenable: vault.invalid,
        builder: (context, invalid, _) {
          return ListView(
            children: [
              if (invalid)
                Padding(
                  padding: const EdgeInsets.fromLTRB(
                    QxSpace.m, QxSpace.m, QxSpace.m, 0,
                  ),
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      const InlineNotice(
                        text: '凭据已失效，请重新配对',
                        isError: true,
                      ),
                      const SizedBox(height: QxSpace.s),
                      FilledButton.icon(
                        onPressed: () => showAddConnectionSheet(context, ref),
                        icon: const Icon(Icons.qr_code_scanner, size: 18),
                        label: const Text('重新配对'),
                      ),
                    ],
                  ),
                ),
              const SectionHeader('服务器'),
              if (config != null) ...[
                ListTile(
                  leading: const Icon(Icons.cloud_outlined),
                  title: Text(
                    Uri.tryParse(config.server)?.host ?? config.server,
                    style: QxType.code,
                  ),
                  subtitle: Text(
                    config.deviceName.isEmpty ? '未命名设备' : config.deviceName,
                    style: QxType.caption,
                  ),
                ),
                ListTile(
                  leading: const Icon(Icons.qr_code_scanner_outlined),
                  title: const Text('重新配对'),
                  onTap: () => showAddConnectionSheet(context, ref),
                ),
                ListTile(
                  leading: const Icon(Icons.drive_file_rename_outline),
                  title: const Text('设备改名'),
                  onTap: _renameDevice,
                ),
                ListTile(
                  leading: Icon(Icons.cloud_off_outlined, color: qx.failed),
                  title: Text('移除此服务器', style: TextStyle(color: qx.failed)),
                  onTap: _removeServer,
                ),
              ] else
                ListTile(
                  leading: const Icon(Icons.cloud_off_outlined),
                  title: const Text('未配对服务器'),
                  trailing: FilledButton(
                    onPressed: () => showAddConnectionSheet(context, ref),
                    child: const Text('配对'),
                  ),
                ),
              const SectionHeader('凭据'),
              ListTile(
                leading: Icon(Icons.delete_outline, color: qx.failed),
                title: Text('清除凭据', style: TextStyle(color: qx.failed)),
                subtitle: Text(
                  invalid ? '加密存储不可用' : '已加密保存',
                  style: QxType.caption,
                ),
                onTap: _clearCredentials,
              ),
              const SectionHeader('日志'),
              ListTile(
                leading: const Icon(Icons.tune_outlined),
                title: const Text('日志级别'),
                trailing: DropdownButton<QxLevel>(
                  value: qxlog.minLevel,
                  underline: const SizedBox.shrink(),
                  items: [
                    for (final level in QxLevel.values)
                      DropdownMenuItem(
                        value: level,
                        child: Text(level.label, style: QxType.code),
                      ),
                  ],
                  onChanged: (level) async {
                    if (level == null) return;
                    await qxlog.setLevel(level);
                    if (mounted) setState(() {});
                  },
                ),
              ),
              const SectionHeader('关于'),
              ListTile(
                leading: const Icon(Icons.info_outline),
                title: const Text('千寻'),
                subtitle: Text(
                  '个人代码工作台 · ${QxAppInfo.displayVersion}',
                  style: QxType.caption,
                ),
              ),
              const SizedBox(height: QxSpace.xl),
            ],
          );
        },
      ),
    );
  }
}