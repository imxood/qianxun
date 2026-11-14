import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'package:qianxun_mobile/data/server/qx_server_client.dart';
import 'package:qianxun_mobile/data/server/qx_server_config.dart';
import 'package:qianxun_mobile/data/store/connection_store.dart';
import 'package:qianxun_mobile/features/connections/application/connections_controller.dart';
import 'package:qianxun_mobile/features/connections/presentation/connections_screen.dart'
    show performPairSubmit;
import 'package:qianxun_mobile/features/server/application/server_fleet_controller.dart';
import 'package:qianxun_mobile/features/server/presentation/qr_image_decode.dart';

/// 带 charset=utf-8 的响应（教训 round1-④/round2 复踩：无 charset 时
/// package:http 按 latin1 解码，中文响应体直接抛 invalid characters）。
http.Response jsonRes(String body, int status) => http.Response(
      body,
      status,
      headers: {'content-type': 'application/json; charset=utf-8'},
    );

class Shot {
  const Shot(this.method, this.url, this.body, this.headers);
  final String method;
  final Uri url;
  final String body;
  final Map<String, String> headers;
}

/// 抓请求的 QxServerClient：/api/pair/submit 恒 200，/api/fleet 空舰队。
class PairHarness {
  PairHarness() {
    client = MockClient((req) async {
      shots.add(Shot(req.method, req.url, req.body, Map.of(req.headers)));
      if (req.method == 'POST' && req.url.path == '/api/pair/submit') {
        return jsonRes('{"deviceId":"pc-1","token":"${'b' * 64}"}', 200);
      }
      if (req.method == 'GET' && req.url.path == '/api/fleet') {
        return jsonRes('{"instances":[]}', 200);
      }
      return jsonRes('{"error":"not found"}', 404);
    });
    fleet = ServerFleetController(
      store: QxServerStore(),
      client: QxServerClient(client: client),
    );
  }

  final shots = <Shot>[];
  late final MockClient client;
  late final ServerFleetController fleet;

  Shot? get pairSubmit => shots.firstWhereOrNull(
        (s) => s.method == 'POST' && s.url.path == '/api/pair/submit',
      );
}

extension _FirstWhereOrNull<T> on Iterable<T> {
  T? firstWhereOrNull(bool Function(T) test) {
    for (final item in where(test)) {
      return item;
    }
    return null;
  }
}

Future<ConnectionsController> newConnections() async {
  final controller = ConnectionsController(ConnectionStore());
  // 等 _bootstrap 落到 ConnectionsReady（mock prefs 即时完成）。
  await pumpEventQueue();
  return controller;
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  group('decodeQrFromImage（选图缝 + 解码缝注入）', () {
    test('用户取消选图：静默，raw 与 error 皆空', () async {
      final result = await decodeQrFromImage(
        pickPath: () async => null,
        decode: (path) async => 'qianxun://pair?server=https://x.test&code=abc123',
      );
      expect(result.cancelled, isTrue);
      expect(result.raw, isNull);
      expect(result.error, isNull);
    });

    test('选图器抛异常：收敛为可读失败文案，不抛', () async {
      final result = await decodeQrFromImage(
        pickPath: () async => throw StateError('no gallery'),
        decode: (path) async => 'anything',
      );
      expect(result.cancelled, isFalse);
      expect(result.raw, isNull);
      expect(result.error, '打不开图片选择器，请改用粘贴。');
    });

    test('图片里没有二维码：给出换图/粘贴提示', () async {
      final result = await decodeQrFromImage(
        pickPath: () async => '/sdcard/Download/shot.png',
        decode: (path) async => null,
      );
      expect(result.raw, isNull);
      expect(result.error, '图片里没识别到二维码，换一张或改用粘贴。');
    });

    test('解码器抛异常（坏图/不支持的平台）：可读失败文案，不抛', () async {
      final result = await decodeQrFromImage(
        pickPath: () async => '/sdcard/Download/broken.png',
        decode: (path) async => throw UnsupportedError('platform'),
      );
      expect(result.raw, isNull);
      expect(result.error, '二维码识别失败，换一张图片或改用粘贴。');
    });

    test('识别成功：raw 原样返回并去首尾空白', () async {
      const raw = 'qianxun://pair?v=1&server=https://pair.example.test&code=ABC123';
      final result = await decodeQrFromImage(
        pickPath: () async => '/sdcard/Download/qr.png',
        decode: (path) async => '  $raw\n',
      );
      expect(result.raw, raw);
      expect(result.error, isNull);
    });
  });

  group('图片解码 raw → performPairSubmit 分派（三分支）', () {
    tearDown(() {
      SharedPreferences.setMockInitialValues(<String, Object>{});
    });

    Future<(QrImageDecodeResult, PairHarness, ConnectionsController)>
        decodeAndDispatch(String barcodeRaw) async {
      SharedPreferences.setMockInitialValues(<String, Object>{});
      final harness = PairHarness();
      final connections = await newConnections();
      final picked = await decodeQrFromImage(
        pickPath: () async => '/sdcard/Download/qr.png',
        decode: (path) async => barcodeRaw,
      );
      return (picked, harness, connections);
    }

    test('分支1 serverCode：qianxun://pair 深链 → POST /api/pair/submit', () async {
      final (picked, harness, connections) = await decodeAndDispatch(
        'qianxun://pair?v=1&server=https://pair.example.test&code=ABCDEF123456&name=%E6%B5%8B%E8%AF%95PC',
      );
      expect(picked.error, isNull);
      final result = await performPairSubmit(harness.fleet, connections, picked.raw!);
      expect(result.isOk, isTrue, reason: result.error);
      final shot = harness.pairSubmit;
      expect(shot, isNotNull);
      expect(shot!.url.host, 'pair.example.test');
      final body = jsonDecode(shot.body) as Map<String, dynamic>;
      expect(body['code'], 'ABCDEF123456');
      expect(harness.fleet.state.config?.server, 'https://pair.example.test');
      harness.fleet.dispose();
      connections.dispose();
    });

    test('分支2 LAN：qx-gate 配对链接 → 不打服务端，进本地列表（离线也保存）', () async {
      const lanUrl =
          'http://127.0.0.1:1/qx-gate?code=0123456789abcdef0123456789abcdef';
      final (picked, harness, connections) = await decodeAndDispatch(lanUrl);
      expect(picked.error, isNull);
      final result = await performPairSubmit(harness.fleet, connections, picked.raw!);
      expect(result.isOk, isTrue, reason: result.error);
      // LAN 分支不该发任何服务端请求。
      expect(harness.pairSubmit, isNull);
      expect(connections.state, isA<ConnectionsReady>());
      final list = (connections.state as ConnectionsReady).list;
      expect(list, hasLength(1));
      expect(list.single.url, contains('/qx-gate?code='));
      harness.fleet.dispose();
      connections.dispose();
    });

    test('分支3 裸码：已配对过服务器才可用 → POST /api/pair/submit {code}', () async {
      SharedPreferences.setMockInitialValues(<String, Object>{});
      await QxServerStore().save(QxServerConfig(
        server: 'https://pair.example.test',
        deviceId: 'dev-1',
        deviceToken: 'a' * 64,
        deviceName: '测试手机',
      ));
      final harness = PairHarness();
      await pumpEventQueue(); // 等 _bootstrap 读出 config
      expect(harness.fleet.state.config, isNotNull);
      final connections = await newConnections();
      final picked = await decodeQrFromImage(
        pickPath: () async => '/sdcard/Download/qr.png',
        decode: (path) async => 'ABCDEF123456',
      );
      final result = await performPairSubmit(harness.fleet, connections, picked.raw!);
      expect(result.isOk, isTrue, reason: result.error);
      final shot = harness.pairSubmit;
      expect(shot, isNotNull);
      final body = jsonDecode(shot!.body) as Map<String, dynamic>;
      expect(body['code'], 'ABCDEF123456');
      harness.fleet.dispose();
      connections.dispose();
    });

    test('认不出的文本：fail 带可读原因', () async {
      final (picked, harness, connections) =
          await decodeAndDispatch('随便一张截图里的文字 not-a-code');
      final result = await performPairSubmit(harness.fleet, connections, picked.raw!);
      expect(result.isOk, isFalse);
      expect(result.error, contains('没认出'));
      harness.fleet.dispose();
      connections.dispose();
    });
  });
}
