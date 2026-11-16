import 'package:package_info_plus/package_info_plus.dart';

/// 版本串单一来源（B2，docs/34 §5）。
///
/// 此前 `main.dart` 日志写死 v0.2.0、各 HTTP 客户端 UA 各写各的
/// （0.2 / 0.3.2），与 pubspec 漂移——排查时自欺。现在启动时读一次
/// [PackageInfo]，日志与 UA 都从这里取。
class QxAppInfo {
  QxAppInfo._();

  /// pubspec `version:` 的 X.Y.Z 部分。平台通道不可用（widget 测试）
  /// 时保持 `dev`，不阻塞启动。
  static String version = 'dev';

  /// pubspec `+N` 构建序号（Android versionCode 来源）。
  static String buildNumber = '';

  /// 必须在 `runApp` 前调用一次。
  static Future<void> init() async {
    try {
      final info = await PackageInfo.fromPlatform();
      version = info.version;
      buildNumber = info.buildNumber;
    } catch (_) {
      // 测试环境无平台通道：保持 dev。
    }
  }

  /// 所有对外 HTTP 请求的统一 User-Agent。
  static String get userAgent => 'QianxunMobile/$version (Flutter)';

  /// 设置页展示用：`v0.3.9+30022`。
  static String get displayVersion =>
      buildNumber.isEmpty ? 'v$version' : 'v$version+$buildNumber';
}