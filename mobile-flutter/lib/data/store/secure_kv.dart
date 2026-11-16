import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../../core/qx_log.dart';

/// 键值存储抽象。安全侧走 Android Keystore；旧侧是明文 prefs，
/// 只作迁移源与 Keystore 失效时的降级兜底。
abstract interface class SecureKv {
  Future<String?> read(String key);
  Future<void> write(String key, String value);
  Future<void> delete(String key);
}

/// Keystore 不可用（恢复出厂/换机/密钥被吊销）。
class SecureStorageException implements Exception {
  const SecureStorageException(this.message);
  final String message;
  @override
  String toString() => 'SecureStorageException: $message';
}

/// 生产实现：flutter_secure_storage（Android EncryptedSharedPreferences）。
class FlutterSecureKv implements SecureKv {
  FlutterSecureKv()
      : _storage = const FlutterSecureStorage(
          aOptions: AndroidOptions(encryptedSharedPreferences: true),
        );

  final FlutterSecureStorage _storage;

  @override
  Future<String?> read(String key) async {
    try {
      return await _storage.read(key: key);
    } on PlatformException catch (e) {
      throw SecureStorageException('读失败 ${e.code}');
    } on MissingPluginException {
      // 测试环境/无插件平台：按「Keystore 不可用」降级，与密钥失效同路径。
      throw const SecureStorageException('插件不可用');
    }
  }

  @override
  Future<void> write(String key, String value) async {
    try {
      await _storage.write(key: key, value: value);
    } on PlatformException catch (e) {
      throw SecureStorageException('写失败 ${e.code}');
    } on MissingPluginException {
      throw const SecureStorageException('插件不可用');
    }
  }

  @override
  Future<void> delete(String key) async {
    try {
      await _storage.delete(key: key);
    } on PlatformException catch (e) {
      throw SecureStorageException('删失败 ${e.code}');
    } on MissingPluginException {
      throw const SecureStorageException('插件不可用');
    }
  }
}

/// 旧明文存储适配器（迁移源）。
class PrefsKv implements SecureKv {
  @override
  Future<String?> read(String key) async =>
      (await SharedPreferences.getInstance()).getString(key);

  @override
  Future<void> write(String key, String value) async =>
      (await SharedPreferences.getInstance()).setString(key, value);

  @override
  Future<void> delete(String key) async =>
      (await SharedPreferences.getInstance()).remove(key);
}

/// 测试用内存实现：可模拟 Keystore 失效与回读校验失败。
class MemorySecureKv implements SecureKv {
  final Map<String, String> data = {};

  /// 模拟密钥失效：读写删全部抛 [SecureStorageException]。
  bool broken = false;

  /// 模拟「写进去读出来不一样」（回读校验必须拦住这种情况）。
  bool Function(String key, String value)? corruptOnWrite;

  @override
  Future<String?> read(String key) async {
    if (broken) throw const SecureStorageException('密钥失效');
    return data[key];
  }

  @override
  Future<void> write(String key, String value) async {
    if (broken) throw const SecureStorageException('密钥失效');
    if (corruptOnWrite != null && corruptOnWrite!(key, value)) {
      data[key] = '$value#corrupt';
      return;
    }
    data[key] = value;
  }

  @override
  Future<void> delete(String key) async {
    if (broken) throw const SecureStorageException('密钥失效');
    data.remove(key);
  }
}

/// 凭据键（沿用旧 schema 名，迁移不改键名）。
const String kConnectionsKey = 'qx.connections.v1';
const String kServerKey = 'qx.server.v1';
const String kMigratedMarker = 'qx.migrated.v1';
const List<String> kCredentialKeys = [kConnectionsKey, kServerKey];

/// 幂等四步迁移（B2，杀进程重跑不丢凭据）：
/// 1. 读新库——已有值则以新库为准（旧键可删）；
/// 2. 新库为空才读旧明文键；
/// 3. 写入新库后**回读校验**，不一致则保留旧键、下次启动重试；
/// 4. 全部校验通过 → 写标记 `qx.migrated.v1` → 标记回读通过才删旧键。
///
/// 任何一步被杀进程打断，重跑都收敛：新库已有值走步骤 1，
/// 写了一半走步骤 3 重写，标记写了旧键没删走步骤 1 补删。
/// [SecureStorageException] 向上抛，由 [CredentialVault] 落降级。
Future<void> migrateCredentials(SecureKv secure, SecureKv legacy) async {
  final verified = <String>[];
  var failed = false;
  for (final key in kCredentialKeys) {
    final cur = await secure.read(key);
    if (cur != null) {
      verified.add(key);
      continue;
    }
    final old = await legacy.read(key);
    if (old == null || old.isEmpty) continue;
    await secure.write(key, old);
    final back = await secure.read(key);
    if (back == old) {
      verified.add(key);
    } else {
      failed = true;
    }
  }
  if (failed) return; // 校验不过：旧键原样保留，不写标记
  await secure.write(kMigratedMarker, '1');
  if (await secure.read(kMigratedMarker) != '1') return;
  for (final key in verified) {
    await legacy.delete(key);
  }
}

/// 凭据保管库：安全存储 + 幂等迁移 + 密钥失效降级。
///
/// 密钥失效（[invalid] = true）时读写降级到旧明文存储——凭据丢了
/// 可以重新配对，但 App 不能因此变砖；设置页据 [invalid] 显示
/// 「凭据已失效，请重新配对」出口。
class CredentialVault {
  CredentialVault({SecureKv? secure, SecureKv? legacy})
      : secure = secure ?? FlutterSecureKv(),
        legacy = legacy ?? PrefsKv();

  static final CredentialVault instance = CredentialVault();

  final SecureKv secure;
  final SecureKv legacy;

  /// Keystore 是否已失效（设置页监听它出重新配对出口）。
  final ValueNotifier<bool> invalid = ValueNotifier<bool>(false);

  bool _migrated = false;
  Future<void>? _migration;

  Future<void> _ensureMigrated() async {
    // 完成后只留 bool 标记、释放 future：跨 FakeAsync 测试区 await
    // 上一个区创建并完成的 future 会挂死（微任务排进已死的区）。
    // 生产单 zone 无此问题，但标记式缓存同样更省。
    if (_migrated) return;
    final pending = _migration ??= migrateCredentials(secure, legacy);
    try {
      await pending;
      _migrated = true;
      _migration = null;
    } on SecureStorageException {
      // 密钥失效不缓存失败：下次操作重试迁移，Keystore 恢复后自愈。
      _migration = null;
      rethrow;
    }
  }

  Future<String?> read(String key) async {
    try {
      await _ensureMigrated();
      return await secure.read(key);
    } on SecureStorageException catch (e) {
      invalid.value = true;
      qxlog.warn('cred', 'Keystore 不可用，降级明文存储：$e');
      try {
        return await legacy.read(key);
      } catch (_) {
        return null;
      }
    } catch (_) {
      return null;
    }
  }

  Future<void> write(String key, String value) async {
    try {
      await _ensureMigrated();
      await secure.write(key, value);
      invalid.value = false;
    } on SecureStorageException {
      invalid.value = true;
      try {
        await legacy.write(key, value);
      } catch (_) {
        // 两侧都写不进：不能崩，重新配对时再试。
      }
    } catch (_) {
      // 存储损坏不该让界面崩。
    }
  }

  Future<void> delete(String key) async {
    try {
      await secure.delete(key);
    } on SecureStorageException {
      invalid.value = true;
    } catch (_) {}
    try {
      await legacy.delete(key);
    } catch (_) {}
  }
}

/// 测试可 override 注入内存实现。
final credentialVaultProvider =
    Provider<CredentialVault>((ref) => CredentialVault.instance);