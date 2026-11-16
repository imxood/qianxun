import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:qianxun_mobile/data/server/qx_server_config.dart';
import 'package:qianxun_mobile/data/store/connection_store.dart';
import 'package:qianxun_mobile/data/store/secure_kv.dart';
import 'package:shared_preferences/shared_preferences.dart';

/// B2 任务4：凭据安全存储——幂等四步迁移 + Keystore 失效降级。
///
/// 杀进程重跑用「新 vault + 同一份存储」模拟：迁移状态全在存储里
/// （新库值 / 标记 / 旧键），进程内无缓存依赖，重跑必须收敛不丢凭据。
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  // RFC5737 占位地址，不入库真实端点。
  final connJson = jsonEncode([
    {
      'id': 'c1',
      'name': '测试电脑',
      'url': 'https://192.0.2.10:8443',
      'addedAt': 1700000000000,
    },
  ]);
  final serverJson = jsonEncode({
    'server': 'https://192.0.2.20:8443',
    'deviceId': 'd-1',
    'deviceToken': '0123456789abcdef0123456789abcdef',
    'deviceName': '我的手机',
  });

  setUp(() {
    SharedPreferences.setMockInitialValues({});
  });

  Future<void> seedLegacy() async {
    SharedPreferences.setMockInitialValues({
      kConnectionsKey: connJson,
      kServerKey: serverJson,
    });
  }

  group('幂等四步迁移', () {
    test('首次：读旧明文→写新库回读校验→写标记→删旧键', () async {
      await seedLegacy();
      final secure = MemorySecureKv();
      await migrateCredentials(secure, PrefsKv());

      expect(secure.data[kConnectionsKey], connJson);
      expect(secure.data[kServerKey], serverJson);
      expect(secure.data[kMigratedMarker], '1');
      final prefs = await SharedPreferences.getInstance();
      expect(prefs.getString(kConnectionsKey), isNull);
      expect(prefs.getString(kServerKey), isNull);
    });

    test('杀进程重跑：新 vault 同一份存储，凭据不丢', () async {
      await seedLegacy();
      final secure = MemorySecureKv();
      final first = CredentialVault(secure: secure, legacy: PrefsKv());
      expect(await first.read(kServerKey), serverJson);

      // 进程被杀：vault 对象没了，存储还在。新实例重跑迁移。
      final second = CredentialVault(secure: secure, legacy: PrefsKv());
      expect(await second.read(kServerKey), serverJson);
      expect(await second.read(kConnectionsKey), connJson);
      expect(secure.data[kMigratedMarker], '1');
      final prefs = await SharedPreferences.getInstance();
      expect(prefs.getString(kServerKey), isNull);
    });

    test('打断在「标记已写、旧键未删」：重跑补删', () async {
      await seedLegacy();
      final secure = MemorySecureKv();
      // 模拟上次跑到写标记后被杀：新库与标记都在，旧键还在。
      secure.data[kConnectionsKey] = connJson;
      secure.data[kServerKey] = serverJson;
      secure.data[kMigratedMarker] = '1';

      await migrateCredentials(secure, PrefsKv());

      final prefs = await SharedPreferences.getInstance();
      expect(prefs.getString(kConnectionsKey), isNull);
      expect(prefs.getString(kServerKey), isNull);
      expect(secure.data[kServerKey], serverJson);
    });

    test('打断在「写了一半」：重跑续迁另一个键', () async {
      await seedLegacy();
      final secure = MemorySecureKv();
      secure.data[kConnectionsKey] = connJson; // 只迁了连接，服务器还没写

      await migrateCredentials(secure, PrefsKv());

      expect(secure.data[kServerKey], serverJson);
      expect(secure.data[kMigratedMarker], '1');
      final prefs = await SharedPreferences.getInstance();
      expect(prefs.getString(kConnectionsKey), isNull);
      expect(prefs.getString(kServerKey), isNull);
    });

    test('回读校验失败：保留旧键、不写标记，下次重试', () async {
      await seedLegacy();
      final secure = MemorySecureKv();
      secure.corruptOnWrite = (key, _) => key == kServerKey;

      await migrateCredentials(secure, PrefsKv());

      final prefs = await SharedPreferences.getInstance();
      // 校验不过：两个旧键都原样保留（删旧键在标记之后）。
      expect(prefs.getString(kConnectionsKey), connJson);
      expect(prefs.getString(kServerKey), serverJson);
      expect(secure.data[kMigratedMarker], isNull);

      // 损坏条目被清掉（Keystore 重置/修复）后重跑：续迁收敛，旧键才删。
      // 注：若损坏值原样留在新库，重跑按「新库已有值」为准（保护
      // 迁移失败后重新配对写入的新凭据），不会拿旧明文覆盖。
      secure.data.remove(kServerKey);
      secure.corruptOnWrite = null;
      await migrateCredentials(secure, PrefsKv());
      expect(secure.data[kServerKey], serverJson);
      expect(secure.data[kMigratedMarker], '1');
      expect(prefs.getString(kConnectionsKey), isNull);
      expect(prefs.getString(kServerKey), isNull);
    });

    test('空旧库：只写标记，不碰任何键', () async {
      final secure = MemorySecureKv();
      await migrateCredentials(secure, PrefsKv());
      expect(secure.data[kMigratedMarker], '1');
      expect(secure.data.containsKey(kConnectionsKey), isFalse);
      expect(secure.data.containsKey(kServerKey), isFalse);
    });
  });

  group('Keystore 失效降级', () {
    test('读失败：invalid 标记 + 降级读旧明文', () async {
      await seedLegacy();
      final secure = MemorySecureKv()..broken = true;
      final vault = CredentialVault(secure: secure, legacy: PrefsKv());

      expect(await vault.read(kServerKey), serverJson);
      expect(vault.invalid.value, isTrue);
    });

    test('写失败降级明文；Keystore 恢复后写成功清除 invalid', () async {
      await seedLegacy();
      final secure = MemorySecureKv()..broken = true;
      final vault = CredentialVault(secure: secure, legacy: PrefsKv());

      await vault.write(kServerKey, serverJson);
      expect(vault.invalid.value, isTrue);
      final prefs = await SharedPreferences.getInstance();
      expect(prefs.getString(kServerKey), serverJson);

      // Keystore 恢复（如重新配对后系统重建密钥）：重试迁移自愈。
      secure.broken = false;
      await vault.write(kServerKey, serverJson);
      expect(vault.invalid.value, isFalse);
      expect(secure.data[kServerKey], serverJson);
      expect(await vault.read(kServerKey), serverJson);
    });

    test('delete 双侧都删', () async {
      await seedLegacy();
      final secure = MemorySecureKv();
      final vault = CredentialVault(secure: secure, legacy: PrefsKv());
      await vault.read(kServerKey); // 触发迁移

      await vault.delete(kServerKey);

      expect(secure.data.containsKey(kServerKey), isFalse);
      final prefs = await SharedPreferences.getInstance();
      expect(prefs.getString(kServerKey), isNull);
    });
  });

  group('仓库集成（旧明文 JSON 经 vault 读出）', () {
    test('ConnectionStore 迁移后读到连接，旧键被清', () async {
      await seedLegacy();
      final secure = MemorySecureKv();
      final vault = CredentialVault(secure: secure, legacy: PrefsKv());

      final list = await ConnectionStore(vault: vault).load();

      expect(list, hasLength(1));
      expect(list.single.id, 'c1');
      expect(list.single.url, 'https://192.0.2.10:8443');
      final prefs = await SharedPreferences.getInstance();
      expect(prefs.getString(kConnectionsKey), isNull);
    });

    test('QxServerStore 迁移后读到配置，旧键被清', () async {
      await seedLegacy();
      final secure = MemorySecureKv();
      final vault = CredentialVault(secure: secure, legacy: PrefsKv());

      final config = await QxServerStore(vault: vault).load();

      expect(config, isNotNull);
      expect(config!.deviceId, 'd-1');
      expect(config.deviceName, '我的手机');
      final prefs = await SharedPreferences.getInstance();
      expect(prefs.getString(kServerKey), isNull);
    });
  });
}
