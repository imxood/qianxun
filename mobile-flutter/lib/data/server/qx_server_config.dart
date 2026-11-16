import 'dart:convert';

import '../store/secure_kv.dart';

/// 服务器模式配置（M1）。
///
/// 存储键 `qx.server.v1`，一条记录 = 一台 qx-server：
/// ```json
/// {
///   "server": "https://agent.auto.iotim.com",
///   "deviceId": "d-…",
///   "deviceToken": "…",
///   "deviceName": "我的手机"
/// }
/// ```
///
/// 与 `qx.connections.v1`（LAN 配对）刻意**分开存**：
/// - 生命周期不同：deviceToken 是长期凭据，LAN 配对链接是一次性的；
/// - 语义不同：服务器是「舰队入口」，连接是「一台电脑」；
/// - 互不迁移（讨论轮定案）：列表页两段式共存，同一条 PC 双侧出现
///   不做自动合并——没有稳定关联键。
class QxServerConfig {
  const QxServerConfig({
    required this.server,
    required this.deviceId,
    required this.deviceToken,
    this.deviceName = '',
  });

  /// 服务器基址（归一化，无尾斜杠）。公网走 frps 域名（https）。
  final String server;

  /// 配对成功后服务器分配的设备 id。
  final String deviceId;

  /// 设备长期凭据，级别等同 LAN 的 `qx_token`。
  ///
  /// B2 起经 [CredentialVault] 存 Android Keystore（flutter_secure_storage），
  /// 旧明文键幂等迁移；密钥失效降级明文并亮「重新配对」出口。
  final String deviceToken;

  /// 配对时自报的设备名（手机名）。
  final String deviceName;

  factory QxServerConfig.fromJson(Map<String, Object?> json) => QxServerConfig(
        server: (json['server'] as String?) ?? '',
        deviceId: (json['deviceId'] as String?) ?? '',
        deviceToken: (json['deviceToken'] as String?) ?? '',
        deviceName: (json['deviceName'] as String?) ?? '',
      );

  Map<String, Object?> toJson() => {
        'server': server,
        'deviceId': deviceId,
        'deviceToken': deviceToken,
        'deviceName': deviceName,
      };

  bool get isComplete =>
      server.isNotEmpty && deviceId.isNotEmpty && deviceToken.isNotEmpty;

  QxServerConfig copyWith({
    String? server,
    String? deviceId,
    String? deviceToken,
    String? deviceName,
  }) =>
      QxServerConfig(
        server: server ?? this.server,
        deviceId: deviceId ?? this.deviceId,
        deviceToken: deviceToken ?? this.deviceToken,
        deviceName: deviceName ?? this.deviceName,
      );
}

/// 服务器基址归一化。
///
/// 接受三种输入（都来自扫码/粘贴）：
/// - `agent.auto.iotim.com` —— 无 scheme，补 `https://`
/// - `https://agent.auto.iotim.com/` —— 去尾斜杠
/// - `https://agent.auto.iotim.com:8443/base` —— 保留端口与路径前缀
///
/// scheme 白名单：`https` 为主，`http` 放行（自托管/内网调试用），
/// 其余（ftp/file/…）一律拒绝。返回 null 表示不可用。
String? normalizeServerUrl(String raw) {
  var text = raw.trim();
  if (text.isEmpty) return null;
  if (!text.contains('://')) text = 'https://$text';
  final Uri uri;
  try {
    uri = Uri.parse(text);
  } on FormatException {
    return null;
  }
  if (uri.scheme != 'https' && uri.scheme != 'http') return null;
  if (uri.host.isEmpty) return null;
  // 基址不带 query/fragment——那些属于具体路由，不属于服务器身份。
  // 不能用 `replace(query: null)`：Dart 的 Uri.replace 语义是
  // 「null = 保留原值」，空串 = 「存在但为空」，toString 会带出 `?#` 尾巴。
  // 用构造器重建（不传 query/fragment）才是真正的剥除。
  var path = uri.path;
  if (path.endsWith('/')) {
    path = path.substring(0, path.length - 1); // 根 '/' → ''，一样去尾斜杠
  }
  final base = Uri(
    scheme: uri.scheme,
    userInfo: uri.userInfo,
    host: uri.host,
    port: uri.port,
    path: path,
  );
  return base.toString();
}

/// `qx.server.v1` 仓库。凭据经 [CredentialVault] 存 Keystore（B2）。
class QxServerStore {
  QxServerStore({CredentialVault? vault})
      : _vault = vault ?? CredentialVault.instance;

  final CredentialVault _vault;
  static const String _key = kServerKey;

  Future<QxServerConfig?> load() async {
    try {
      final raw = await _vault.read(_key);
      if (raw == null || raw.isEmpty) return null;
      final decoded = jsonDecode(raw);
      if (decoded is! Map) return null;
      final config =
          QxServerConfig.fromJson(decoded.cast<String, Object?>());
      return config.isComplete ? config : null;
    } catch (_) {
      // 存储损坏不该让 App 起不来；服务器模式退化为「未配置」。
      return null;
    }
  }

  Future<void> save(QxServerConfig config) async {
    try {
      await _vault.write(_key, jsonEncode(config.toJson()));
    } catch (_) {
      // 存不进去也不能崩；下次配对会再写一次。
    }
  }

  Future<void> clear() async {
    try {
      await _vault.delete(_key);
    } catch (_) {}
  }
}
