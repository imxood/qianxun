import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:http/http.dart' as http;

import '../../core/qx_log.dart';
import '../dsh/pair_url.dart';
import 'qx_server_config.dart';

/// qx-server 自有路由（M1/M2/M3 客户端侧）。
///
/// 服务端实现在 `src-tauri/crates/qx-server/src/web.rs`：
/// - `/api/fleet`        设备鉴权 → `{instances:[…]}`（web.rs:408-419）
/// - `/api/pair/submit`  一次性码兑换设备凭据（web.rs:266-313）
/// - `/api/enter`        设备凭据换实例 cookie（web.rs:322-378）
/// - `/i/{iid}/`         实例数据面入口（web.rs:1016-1054）
abstract final class QxServerRoute {
  static const String fleet = '/api/fleet';
  static const String pairSubmit = '/api/pair/submit';
  static const String enter = '/api/enter';
  static const String instancePrefix = '/i/';
}

/// 舰队里的一台 PC。
///
/// 字段与 Rust `FleetInstance`（protocol.rs / hub.fleet()）对齐：
/// `{id, name, online, qianxun, dsh}`。`qianxun` = 桌面端进程在线；
/// `dsh` 是**版本声明字符串**（PC hello 的 `meta.dsh`，`online.rs` 的
/// PINNED_VERSION 常量，非空永真）——它不代表 DSH 当前是否真的活着，
/// 服务端 fleet 快照没有「DSH 存活」信号，真实信号是页面能否加载。
class FleetDevice {
  const FleetDevice({
    required this.id,
    required this.name,
    required this.online,
    this.qianxun = false,
    this.dshVersion,
  });

  /// 服务器侧实例 id（如 `pc-f5692e40`）。
  final String id;
  final String name;
  final bool online;
  final bool qianxun;

  /// DSH 版本声明字符串（如 `0.2.2-rc.2`）；缺失/空 → null。
  final String? dshVersion;

  factory FleetDevice.fromJson(Map<String, Object?> json) => FleetDevice(
        id: (json['id'] as String?) ?? '',
        name: (json['name'] as String?) ?? '',
        online: json['online'] == true,
        qianxun: json['qianxun'] == true,
        dshVersion: _parseDshVersion(json['dsh']),
      );

  /// `dsh` 历史上曾被客户端当成布尔；服务端实际发版本字符串，
  /// 兼容旧真值也不松懈：非字符串或空白一律 null。
  static String? _parseDshVersion(Object? raw) {
    if (raw is! String) return null;
    final v = raw.trim();
    return v.isEmpty ? null : v;
  }

  /// 展示名：服务器没给名字时退回实例 id。
  String get displayName => name.isNotEmpty ? name : id;
}

/// 解析 `/api/fleet` 的响应体。
///
/// 纯函数（可单测）。body 不是 JSON 对象或没有 `instances` 数组时抛
/// [FormatException]——那说明对面不是 qx-server 或版本不对。
List<FleetDevice> parseFleetBody(String body) {
  final decoded = tryDecodeJson(body);
  if (decoded is! Map) {
    throw const FormatException('fleet 响应不是 JSON 对象');
  }
  final instances = decoded['instances'];
  if (instances is! List) {
    throw const FormatException('fleet 响应缺 instances 数组');
  }
  final devices = <FleetDevice>[];
  for (final item in instances) {
    if (item is! Map) continue;
    final device =
        FleetDevice.fromJson(item.cast<String, Object?>());
    if (device.id.isNotEmpty) devices.add(device);
  }
  return devices;
}

/// 从全部 `Set-Cookie` 头里收集 `name → value`。
///
/// 纯函数（可单测）。`/api/enter` 一次回两条
/// （`qx_token` + `qx_iid`，后者 HttpOnly），Dart 的 http 包**没有**
/// cookie jar——不自己解析就等于白拿。
/// 只取每条头的 `name=value` 段（`;` 前的第一段），属性（Path/HttpOnly…）丢弃。
Map<String, String> collectSetCookies(Iterable<String> setCookieHeaders) {
  final result = <String, String>{};
  for (final header in setCookieHeaders) {
    final pair = header.split(';').first.trim();
    final eq = pair.indexOf('=');
    if (eq <= 0) continue;
    final name = pair.substring(0, eq).trim();
    final value = pair.substring(eq + 1).trim();
    if (name.isEmpty || value.isEmpty) continue;
    result[name] = value;
  }
  return result;
}

/// 舰队拉取结果。
sealed class FleetResult {
  const FleetResult();
}

/// 成功（空舰队也是 Ok）。
final class FleetOk extends FleetResult {
  const FleetOk(this.devices);
  final List<FleetDevice> devices;
}

/// 设备凭据被拒（401/403：token 失效或设备已被服务器移除）。
final class FleetAuthFailed extends FleetResult {
  const FleetAuthFailed(this.message);
  final String message;
}

/// 网络不通 / 超时。
final class FleetUnreachable extends FleetResult {
  const FleetUnreachable(this.message);
  final String message;
}

/// 通了但回的不是 qx-server 该回的东西。
final class FleetBadReply extends FleetResult {
  const FleetBadReply(this.message);
  final String message;
}

/// 配对码提交结果。
sealed class PairSubmitResult {
  const PairSubmitResult();
}

final class PairSubmitOk extends PairSubmitResult {
  const PairSubmitOk({required this.deviceId, required this.deviceToken});
  final String deviceId;
  final String deviceToken;
}

/// 服务器明确拒绝（码无效/过期/被消费/限流）。
final class PairSubmitRejected extends PairSubmitResult {
  const PairSubmitRejected(this.message);
  final String message;
}

final class PairSubmitUnreachable extends PairSubmitResult {
  const PairSubmitUnreachable(this.message);
  final String message;
}

/// `/api/enter` 结果。成功带服务端下发的全部 cookie。
sealed class EnterResult {
  const EnterResult();
}

final class EnterOk extends EnterResult {
  const EnterOk({required this.cookies, this.deviceId});
  final Map<String, String> cookies;

  /// 服务器给的 deviceId（响应体 `{ok, deviceId}`），可空。
  final String? deviceId;
}

final class EnterRejected extends EnterResult {
  const EnterRejected(this.message);
  final String message;
}

final class EnterUnreachable extends EnterResult {
  const EnterUnreachable(this.message);
  final String message;
}

/// qx-server HTTP 客户端。
///
/// 只管 qx-server 自有的三条 JSON 路由 + 实例预热。
/// 鉴权模型（与 LAN 网关不同，别混）：
/// - `/api/fleet`：deviceToken 走 **query** `?token=`（web.rs:398-406 的
///   `device_auth` 同时接受 cookie 与 query，query 对纯 Dart 客户端最省事）；
/// - `/api/pair/submit`：无需鉴权（一次性码本身就是凭据，限流在服务端）；
/// - `/api/enter`：token 走 **body**（POST `{token, iid}`），凭据换成
///   `Set-Cookie`——那两条 cookie 是给 **WebView** 用的，见
///   `dsh_page.dart` 的服务器分支。
class QxServerClient {
  QxServerClient({http.Client? client}) : _client = client ?? http.Client();

  final http.Client _client;

  /// 公网链路（手机 → 运营商 → frps → 内网 qx-server）比 LAN 慢，
  /// 超时给到 10s（LAN 探测是 6s）。
  static const Duration _timeout = Duration(seconds: 10);

  void dispose() => _client.close();

  Map<String, String> get _headers => const {
        'Accept': 'application/json',
        'User-Agent': 'QianxunMobile/0.3.2 (Flutter)',
      };

  /// 拉舰队。`GET /api/fleet?token=<deviceToken>`。
  Future<FleetResult> fetchFleet(QxServerConfig config) async {
    final base = Uri.tryParse(config.server);
    if (base == null || base.host.isEmpty) {
      return const FleetBadReply('服务器地址不合法。');
    }
    final uri = base.replace(
      path: '${base.path}${QxServerRoute.fleet}',
      queryParameters: {'token': config.deviceToken},
    );
    final res = await _get(uri);
    return switch (res) {
      _Ok(:final body) => _fleetFromBody(body),
      _HttpFail(:final status, :final body) =>
        (status == 401 || status == 403)
            ? const FleetAuthFailed(
                '设备凭据无效或已被服务器移除，请重新扫码配对。')
            : FleetUnreachable(_statusText(status, body)),
      _NetFail(:final message) => FleetUnreachable(message),
    };
  }

  FleetResult _fleetFromBody(String body) {
    try {
      return FleetOk(parseFleetBody(body));
    } on FormatException catch (e) {
      return FleetBadReply('服务器响应不认识：${e.message}');
    }
  }

  /// 提交配对码。`POST /api/pair/submit {code, name}`。
  Future<PairSubmitResult> pairSubmit({
    required String server,
    required String code,
    String name = '',
  }) async {
    final base = Uri.tryParse(server);
    if (base == null || base.host.isEmpty) {
      return const PairSubmitRejected('服务器地址不合法。');
    }
    final uri = base.replace(path: '${base.path}${QxServerRoute.pairSubmit}');
    final res = await _post(uri, {
      'code': code,
      'name': name,
    });
    return switch (res) {
      _Ok(:final body) => _pairFromBody(body),
      _HttpFail(:final status, :final body) => PairSubmitRejected(
          _rejectText(body) ?? _statusText(status, body)),
      _NetFail(:final message) => PairSubmitUnreachable(message),
    };
  }

  PairSubmitResult _pairFromBody(String body) {
    final decoded = tryDecodeJson(body);
    if (decoded is! Map) {
      return const PairSubmitRejected('服务器响应不认识（非 JSON）。');
    }
    final deviceId = decoded['deviceId'];
    final token = decoded['token'];
    if (deviceId is! String || deviceId.isEmpty) {
      return const PairSubmitRejected('服务器没有返回设备 id。');
    }
    if (token is! String || token.isEmpty) {
      return const PairSubmitRejected('服务器没有返回设备凭据。');
    }
    return PairSubmitOk(deviceId: deviceId, deviceToken: token);
  }

  /// 设备凭据换实例 cookie。`POST /api/enter {token, iid}`。
  ///
  /// 成功时服务端 `Set-Cookie: qx_token=…(HttpOnly)` + `qx_iid=…`。
  /// ⚠️ 这两条 cookie **只存在于响应头**——必须由调用方转交给
  /// `WebViewCookieManager`，Dart 侧的 http.Client 不会替 WebView 存。
  Future<EnterResult> enter({
    required String server,
    required String token,
    required String iid,
  }) async {
    final base = Uri.tryParse(server);
    if (base == null || base.host.isEmpty) {
      return const EnterRejected('服务器地址不合法。');
    }
    final uri = base.replace(path: '${base.path}${QxServerRoute.enter}');
    final res = await _post(uri, {'token': token, 'iid': iid});
    return switch (res) {
      _Ok(:final body, :final headers) => _enterFromBody(body, headers),
      _HttpFail(:final status, :final body) =>
        (status == 401 || status == 403)
            ? EnterRejected(_rejectText(body) ?? '设备凭据无效，请重新扫码配对。')
            : EnterUnreachable(_statusText(status, body)),
      _NetFail(:final message) => EnterUnreachable(message),
    };
  }

  EnterResult _enterFromBody(String body, List<String> setCookies) {
    final cookies = collectSetCookies(setCookies);
    if (!cookies.containsKey('qx_token')) {
      return const EnterRejected('服务器没有下发 qx_token（登录态缺失）。');
    }
    final decoded = tryDecodeJson(body);
    final deviceId =
        decoded is Map ? decoded['deviceId'] as String? : null;
    return EnterOk(cookies: cookies, deviceId: deviceId);
  }

  /// 预热实例入口：`GET /i/{iid}/`。
  ///
  /// 目的有二（讨论轮 T3 定案）：
  /// 1. 部分服务端行为里 `qx_iid` 由实例入口下发而非 `/api/enter`——
  ///    这里把漏掉的 cookie 捡回来；
  /// 2. 提前验证「设备 → 实例」反代链路通不通，把失败翻译成人话。
  ///
  /// 不跟 302：无 qx_iid 时服务端会 302 去 `/qx-fleet`（web.rs:1016-1054），
  /// 跟过去只会拿到一个对手机无意义的页面。把 3xx 原样报给调用方判断。
  Future<FleetResult> warmInstance({
    required String server,
    required String iid,
    required String cookie,
  }) async {
    final base = Uri.tryParse(server);
    if (base == null || base.host.isEmpty) {
      return const FleetBadReply('服务器地址不合法。');
    }
    final uri = base.replace(
        path: '${base.path}${QxServerRoute.instancePrefix}$iid/');
    final res = await _get(uri, cookie: cookie);
    return switch (res) {
      _Ok() => const FleetOk([]), // 预热成功即可，body 无意义
      _HttpFail(:final status, :final body) =>
        (status == 401 || status == 403)
            ? const FleetAuthFailed('服务器拒绝了这台设备的实例访问。')
            : FleetUnreachable(_statusText(status, body)),
      _NetFail(:final message) => FleetUnreachable(message),
    };
  }

  Future<_SRes> _get(Uri uri, {String? cookie}) async {
    qxlog.debug('server', 'GET $uri');
    try {
      final res = await _client.get(uri, headers: {
        ..._headers,
        if (cookie != null && cookie.isNotEmpty) 'Cookie': cookie,
      }).timeout(_timeout);
      return _wrap(res);
    } on TimeoutException {
      return const _NetFail('连接服务器超时（公网链路可能拥塞）。');
    } on SocketException catch (e) {
      return _NetFail('无法连接服务器（${e.osError?.message ?? e.message}）。');
    } on http.ClientException catch (e) {
      return _NetFail('网络错误：${e.message}');
    }
  }

  Future<_SRes> _post(Uri uri, Map<String, Object?> body) async {
    qxlog.debug('server', 'POST $uri');
    try {
      final res = await _client
          .post(uri,
              headers: {..._headers, 'Content-Type': 'application/json'},
              // 必须 jsonEncode 成字符串再交出去——直接传 Map 时 package:http
              // 会走 Request.bodyFields=，与 application/json 冲突直接抛
              // 「Cannot set the body fields」。
              body: jsonEncode(body))
          .timeout(_timeout);
      return _wrap(res);
    } on TimeoutException {
      return const _NetFail('连接服务器超时（公网链路可能拥塞）。');
    } on SocketException catch (e) {
      return _NetFail('无法连接服务器（${e.osError?.message ?? e.message}）。');
    } on http.ClientException catch (e) {
      return _NetFail('网络错误：${e.message}');
    }
  }

  _SRes _wrap(http.Response res) {
    if (res.statusCode >= 200 && res.statusCode < 300) {
      return _Ok(res.body, _extractSetCookies(res.headers['set-cookie']));
    }
    qxlog.warn('server', '← ${res.statusCode}  ${_clip(res.body, 200)}');
    return _HttpFail(res.statusCode, res.body);
  }
}

/// 从 http 响应头里取全部 `Set-Cookie`，统一收敛成 `List<String>`。
///
/// package:http 的 headers 是 `Map<String, String>`：dart:io 下多条
/// Set-Cookie 会被折叠成一条**逗号串**，其他平台可能是 List 或单条 String。
/// qx-server 下发的 cookie 值都是 hex/alnum（无逗号、无带逗号的 Expires
/// 日期），按逗号拆安全；有 '; Path=…' 属性段留给 `collectSetCookies` 处理。
List<String> _extractSetCookies(Object? raw) {
  if (raw == null) return const <String>[];
  if (raw is List) {
    return raw.whereType<String>().where((s) => s.isNotEmpty).toList();
  }
  final text = raw.toString().trim();
  if (text.isEmpty) return const <String>[];
  return text
      .split(',')
      .map((s) => s.trim())
      .where((s) => s.isNotEmpty)
      .toList();
}

/// 服务器拒绝时的可读文本：优先 JSON `error/message` 字段，退回原文。
String? _rejectText(String body) {
  final decoded = tryDecodeJson(body);
  if (decoded is Map) {
    for (final key in ['error', 'message']) {
      final v = decoded[key];
      if (v is String && v.trim().isNotEmpty) return v.trim();
    }
  }
  final text = body.trim();
  return text.isEmpty ? null : _clip(text, 120);
}

String _statusText(int status, String body) {
  final text = body.trim();
  return text.isEmpty ? 'HTTP $status' : _clip(text, 120);
}

String _clip(String s, int max) =>
    s.length <= max ? s : '${s.substring(0, max)}…';

/// 内部三态。
sealed class _SRes {
  const _SRes();
}

final class _Ok extends _SRes {
  const _Ok(this.body, this.headers);
  final String body;

  /// 全部 `Set-Cookie` 头（`/api/enter` 的双 cookie 在这里）。
  final List<String> headers;
}

final class _HttpFail extends _SRes {
  const _HttpFail(this.status, this.body);
  final int status;
  final String body;
}

final class _NetFail extends _SRes {
  const _NetFail(this.message);
  final String message;
}
