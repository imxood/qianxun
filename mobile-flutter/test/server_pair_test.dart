import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:qianxun_mobile/data/dsh/pair_url.dart';
import 'package:qianxun_mobile/data/server/pair_code.dart';
import 'package:qianxun_mobile/data/server/qx_server_client.dart';
import 'package:qianxun_mobile/data/server/qx_server_config.dart';
import 'package:qianxun_mobile/data/store/connection_store.dart';

/// M1/M2/M3 纯 Dart 逻辑单测：服务端配置、配对码解析、fleet 解析、
/// Set-Cookie 收集、双 cookie 头、服务器实例条目。
///
/// 这些是「扫码 → 列表 → 打开」链路上的全部无 UI 决策点；UI 不在
/// flutter_test 里覆盖（真机行为差异大），协议错误必须在这里拦住。

void main() {
  group('normalizeServerUrl', () {
    test('无 scheme 补 https', () {
      expect(normalizeServerUrl('agent.auto.iotim.com'),
          'https://agent.auto.iotim.com');
    });
    test('去尾斜杠与 query/fragment', () {
      expect(normalizeServerUrl('https://agent.auto.iotim.com/'),
          'https://agent.auto.iotim.com');
      expect(normalizeServerUrl('https://agent.auto.iotim.com/?x=1#frag'),
          'https://agent.auto.iotim.com');
    });
    test('保留端口与路径前缀', () {
      expect(normalizeServerUrl('http://192.0.2.10:8443/base'),
          'http://192.0.2.10:8443/base');
    });
    test('非法 scheme 与空串拒绝', () {
      expect(normalizeServerUrl('ftp://agent.auto.iotim.com'), isNull);
      expect(normalizeServerUrl('   '), isNull);
      expect(normalizeServerUrl('https://'), isNull);
    });
  });

  group('QxServerConfig', () {
    test('json roundtrip', () {
      const config = QxServerConfig(
        server: 'https://agent.auto.iotim.com',
        deviceId: 'd-1',
        deviceToken: '0123456789abcdef0123456789abcdef',
        deviceName: '手机',
      );
      final restored = QxServerConfig.fromJson(
          (jsonDecode(jsonEncode(config)) as Map).cast<String, Object?>());
      expect(restored.server, config.server);
      expect(restored.deviceId, config.deviceId);
      expect(restored.deviceToken, config.deviceToken);
      expect(restored.deviceName, config.deviceName);
    });
    test('isComplete 三缺一都不算', () {
      expect(
        const QxServerConfig(server: 's', deviceId: 'd', deviceToken: 't')
            .isComplete,
        isTrue,
      );
      expect(
        const QxServerConfig(server: '', deviceId: 'd', deviceToken: 't')
            .isComplete,
        isFalse,
      );
    });
  });

  group('parseFleetBody', () {
    test('解析 instances 并跳过坏条目', () {
      final devices = parseFleetBody(jsonEncode({
        'instances': [
          {
            'id': 'pc-f5692e40',
            'name': '开发机',
            'online': true,
            'qianxun': true,
            'dsh': '0.2.2-rc.2',
          },
          {'id': '', 'name': '坏条目'},
          'not-a-map',
        ],
      }));
      expect(devices, hasLength(1));
      expect(devices.single.id, 'pc-f5692e40');
      expect(devices.single.online, isTrue);
      // dsh 是版本声明字符串（服务端 hello meta.dsh 常量）；
      // 曾因按布尔解析恒 false 误报「DSH 未启动」。
      expect(devices.single.dshVersion, '0.2.2-rc.2');
    });
    test('dsh 缺失/布尔/空白 → dshVersion null', () {
      final devices = parseFleetBody(jsonEncode({
        'instances': [
          {'id': 'a', 'online': false},
          {'id': 'b', 'online': false, 'dsh': true},
          {'id': 'c', 'online': false, 'dsh': '  '},
        ],
      }));
      expect(devices.map((d) => d.dshVersion), [null, null, null]);
    });
    test('缺 instances 抛 FormatException', () {
      expect(() => parseFleetBody('{"other":1}'), throwsFormatException);
      expect(() => parseFleetBody('[]'), throwsFormatException);
      expect(() => parseFleetBody('not json'), throwsFormatException);
    });
    test('displayName 回退到 id', () {
      expect(
        const FleetDevice(id: 'pc-x', name: '', online: true).displayName,
        'pc-x',
      );
    });
  });

  group('collectSetCookies', () {
    test('多条头去属性、保 name=value', () {
      final cookies = collectSetCookies([
        'qx_token=abc123; Path=/; HttpOnly; SameSite=Lax; Max-Age=15552000',
        'qx_iid=pc-f5692e40; Path=/; SameSite=Lax; Max-Age=31536000',
      ]);
      expect(cookies['qx_token'], 'abc123');
      expect(cookies['qx_iid'], 'pc-f5692e40');
    });
    test('坏段跳过、后写覆盖', () {
      final cookies = collectSetCookies(['garbage', 'a=1', 'a=2', '=x']);
      expect(cookies, {'a': '2'});
    });
  });

  group('tryParsePairCode', () {
    test('深链格式 qianxun://pair', () {
      final code = tryParsePairCode(
        'qianxun://pair?v=1&server=agent.auto.iotim.com&code=abc123'
        '&name=%E5%BC%80%E5%8F%91%E6%9C%BA&exp=1893456000',
      );
      expect(code, isNotNull);
      expect(code!.server, 'https://agent.auto.iotim.com');
      expect(code.code, 'abc123');
      expect(code.name, '开发机');
      expect(code.expiresAt, DateTime.fromMillisecondsSinceEpoch(1893456000 * 1000));
    });
    test('PC 配对页链接 https://…/qx-pair?code=…', () {
      final code = tryParsePairCode(
          'https://agent.auto.iotim.com/qx-pair?code=deadbeef01');
      expect(code, isNotNull);
      expect(code!.server, 'https://agent.auto.iotim.com');
      expect(code.code, 'deadbeef01');
    });
    test('exp 毫秒与秒自动区分', () {
      final ms = tryParsePairCode('qianxun://pair?server=s.example&code=abc123'
          '&exp=1893456000000');
      expect(ms!.expiresAt!.millisecondsSinceEpoch, 1893456000000);
    });
    test('LAN 网关链接不是服务器码', () {
      expect(
        tryParsePairCode('http://192.0.2.10:23090/qx-gate?code=${'a' * 16}'),
        isNull,
      );
    });
    test('短码/无码/坏 scheme 拒绝', () {
      expect(tryParsePairCode('qianxun://pair?server=s.example&code=ab'),
          isNull);
      expect(tryParsePairCode('qianxun://pair?server=s.example'), isNull);
      expect(tryParsePairCode('ftp://pair?code=abc123'), isNull);
      expect(tryParsePairCode('https://agent.auto.iotim.com/other?code=abc123'),
          isNull);
    });
    test('isPairCodeExpired', () {
      final now = DateTime.fromMillisecondsSinceEpoch(1893456000000);
      final alive = tryParsePairCode('qianxun://pair?server=s.example'
          '&code=abc123&exp=1893542400')!;
      final dead = tryParsePairCode('qianxun://pair?server=s.example'
          '&code=abc123&exp=1893370000')!;
      expect(isPairCodeExpired(alive, now: now), isFalse);
      expect(isPairCodeExpired(dead, now: now), isTrue);
    });
  });

  group('Connection.serverInstance', () {
    test('id 前缀 / url 形状 / token 携带', () {
      final conn = Connection.serverInstance(
        server: 'https://agent.auto.iotim.com',
        iid: 'pc-f5692e40',
        name: '开发机',
        deviceToken: 'devicetoken',
      );
      expect(conn.id, 'srv:pc-f5692e40');
      expect(conn.url, 'https://agent.auto.iotim.com/i/pc-f5692e40/');
      expect(conn.qxToken, 'devicetoken');
      expect(conn.source, ConnSource.server);
      expect(conn.iid, 'pc-f5692e40');
    });
    test('带端口的 server', () {
      final conn = Connection.serverInstance(
        server: 'http://192.0.2.10:8443',
        iid: 'pc-1',
        name: 'n',
        deviceToken: 't',
      );
      expect(conn.url, 'http://192.0.2.10:8443/i/pc-1/');
    });
    test('json roundtrip：source/iid 存取、旧数据回退 lan', () {
      final conn = Connection.serverInstance(
        server: 'https://agent.auto.iotim.com',
        iid: 'pc-f5692e40',
        name: '开发机',
        deviceToken: 'devicetoken',
      );
      final restored = Connection.fromJson(
          (jsonDecode(jsonEncode(conn)) as Map).cast<String, Object?>());
      expect(restored, conn);
      expect(restored.source, ConnSource.server);
      expect(restored.iid, 'pc-f5692e40');

      // 旧 schema（无 source/iid 字段）→ lan。
      final legacy = Connection.fromJson({
        'id': 'c1',
        'name': 'n',
        'url': 'http://192.0.2.10:23090/qx-gate?token=abc',
        'addedAt': 1,
      });
      expect(legacy.source, ConnSource.lan);
      expect(legacy.iid, isNull);
    });
  });

  group('cookieHeader 双 cookie', () {
    test('只有 qx_token', () {
      expect(cookieHeader('tok'), 'qx_token=tok');
    });
    test('双 cookie 同带', () {
      expect(cookieHeader('tok', qxIid: 'pc-1'),
          'qx_token=tok; qx_iid=pc-1');
    });
    test('空 token → null', () {
      expect(cookieHeader(null), isNull);
      expect(cookieHeader(''), isNull);
    });
    test('parseSetCookieValue 找回双 cookie', () {
      const headers = [
        'qx_token=abc; Path=/; HttpOnly',
        'qx_iid=pc-1; Path=/',
      ];
      expect(parseQxTokenCookie(headers), 'abc');
      expect(parseSetCookieValue(headers, 'qx_iid'), 'pc-1');
    });
  });

  group('QxServerClient（MockClient）', () {
    test('fetchFleet 成功', () async {
      final client = QxServerClient(
        client: MockClient((req) async {
          expect(req.url.path, '/api/fleet');
          expect(req.url.queryParameters['token'], 'devtoken');
          return http.Response(
            jsonEncode({
              'instances': [
                {'id': 'pc-1', 'name': 'n', 'online': true, 'dsh': '0.2.2'},
              ],
            }),
            200,
            headers: {'content-type': 'application/json'},
          );
        }),
      );
      final res = await client.fetchFleet(const QxServerConfig(
        server: 'https://agent.auto.iotim.com',
        deviceId: 'd-1',
        deviceToken: 'devtoken',
      ));
      expect(res, isA<FleetOk>());
      expect((res as FleetOk).devices.single.id, 'pc-1');
      client.dispose();
    });
    test('fetchFleet 401 → FleetAuthFailed', () async {
      final client = QxServerClient(
        client: MockClient((_) async => http.Response('unauthorized', 401)),
      );
      final res = await client.fetchFleet(const QxServerConfig(
        server: 'https://agent.auto.iotim.com',
        deviceId: 'd-1',
        deviceToken: 'expired',
      ));
      expect(res, isA<FleetAuthFailed>());
      client.dispose();
    });
    test('pairSubmit 成功与业务拒绝', () async {
      late http.Request captured;
      final ok = QxServerClient(
        client: MockClient((req) async {
          captured = req;
          return http.Response(
            jsonEncode({'deviceId': 'd-9', 'token': 'tok9'}),
            200,
          );
        }),
      );
      final okRes = await ok.pairSubmit(
          server: 'https://agent.auto.iotim.com', code: 'abcdef');
      expect(okRes, isA<PairSubmitOk>());
      expect((okRes as PairSubmitOk).deviceId, 'd-9');
      expect(captured.url.path, '/api/pair/submit');
      expect(jsonDecode(captured.body), {'code': 'abcdef', 'name': ''});
      ok.dispose();

      final rejected = QxServerClient(
        client: MockClient((_) async => http.Response(
              jsonEncode({'error': '配对码已过期'}),
              403,
              // http.Response 默认 latin1 编码，中文必须声明 charset=utf-8
              headers: {'content-type': 'application/json; charset=utf-8'},
            )),
      );
      final rejRes = await rejected.pairSubmit(
          server: 'https://agent.auto.iotim.com', code: 'abcdef');
      expect(rejRes, isA<PairSubmitRejected>());
      expect((rejRes as PairSubmitRejected).message, '配对码已过期');
      rejected.dispose();
    });
    test('enter 双 Set-Cookie（逗号折叠形态）→ EnterOk', () async {
      final client = QxServerClient(
        client: MockClient((req) async {
          expect(req.url.path, '/api/enter');
          return http.Response(
            jsonEncode({'ok': true, 'deviceId': 'd-1'}),
            200,
            headers: {
              // package:http 在 dart:io 下会把多条 Set-Cookie 折叠成
              // 逗号串——_extractSetCookies 必须拆得开。
              'set-cookie':
                  'qx_token=abc123; Path=/; HttpOnly; SameSite=Lax, '
                      'qx_iid=pc-1; Path=/; SameSite=Lax',
            },
          );
        }),
      );
      final res = await client.enter(
          server: 'https://agent.auto.iotim.com', token: 't', iid: 'pc-1');
      expect(res, isA<EnterOk>());
      final cookies = (res as EnterOk).cookies;
      expect(cookies['qx_token'], 'abc123');
      expect(cookies['qx_iid'], 'pc-1');
      client.dispose();
    });
    test('enter 缺 qx_token → EnterRejected', () async {
      final client = QxServerClient(
        client: MockClient((_) async =>
            http.Response(jsonEncode({'ok': true}), 200)),
      );
      final res = await client.enter(
          server: 'https://agent.auto.iotim.com', token: 't', iid: 'pc-1');
      expect(res, isA<EnterRejected>());
      client.dispose();
    });
    test('warmInstance：200 → FleetOk；401 → FleetAuthFailed', () async {
      final ok = QxServerClient(
        client: MockClient((req) async {
          expect(req.url.path, '/i/pc-1/');
          expect(req.headers['cookie'], 'qx_token=abc');
          return http.Response('<html>', 200);
        }),
      );
      expect(
        await ok.warmInstance(
            server: 'https://agent.auto.iotim.com',
            iid: 'pc-1',
            cookie: 'qx_token=abc'),
        isA<FleetOk>(),
      );
      ok.dispose();

      final denied = QxServerClient(
        client: MockClient((_) async => http.Response('denied', 401)),
      );
      expect(
        await denied.warmInstance(
            server: 'https://agent.auto.iotim.com',
            iid: 'pc-1',
            cookie: 'qx_token=abc'),
        isA<FleetAuthFailed>(),
      );
      denied.dispose();
    });
  });
}
