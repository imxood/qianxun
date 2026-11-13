/// 服务器配对二维码/链接的解析（M2）。
///
/// PC 端「服务端配对」出码已经存在（RemotePage.svelte `createServerPair`），
/// 手机侧只负责认得它们。两种形态，**都要认**：
///
/// 1. 深链（讨论轮定稿格式）：
///    `qianxun://pair?v=1&server=<域名>&code=<一次性码>&name=<PC名>&exp=<过期>&lan=<可选内网>`
/// 2. PC 端配对页链接（出码组件按 `settings.server.url` 拼出来的那种）：
///    `https://<域名>/qx-pair?code=<一次性码>&name=…&exp=…`
///
/// 旧式 LAN 配对链接（`http://<ip>:23090/qx-gate?code=…`）**不在这里**：
/// 那是 `PairUrl.tryParse` 的地盘，两个解析器在 UI 层按序调用
/// （先服务器、后 LAN），谁认得谁接管。
library;

/// 服务端配对码解析结果。
class QrPairCode {
  const QrPairCode({
    required this.server,
    required this.code,
    this.name,
    this.expiresAt,
    this.lan,
  });

  /// 服务器基址（归一化，无尾斜杠，https 优先）。
  final String server;

  /// 一次性配对码（pair.offered.code）。
  final String code;

  /// PC 自报名（可空——服务器端配对页有，深链格式可能有）。
  final String? name;

  /// 码过期时刻（`exp`）。缺省 = 服务端兜底判过期。
  final DateTime? expiresAt;

  /// 可选内网直连地址（`lan=192.168.x.x:23100`），暂仅展示，未接直连。
  final String? lan;
}

/// 解析配对码输入。返回 null 表示**不是**服务器配对码。
///
/// 刻意宽松的地方：
/// - `server` 可以不带 scheme（补 `https://`——二维码里的服务器是公网域名，
///   默认就该走 https）；
/// - `exp` 兼容秒/毫秒（>1e12 视为毫秒）。
///
/// 刻意严格的地方：
/// - `code` 非空且无空白（长度下限 6——比真实码短的一律当垃圾输入）；
/// - scheme 白名单只放 `qianxun`（深链）与 `http/https`（配对页）。
QrPairCode? tryParsePairCode(String raw) {
  final text = raw.trim();
  if (text.isEmpty) return null;

  final Uri uri;
  try {
    uri = Uri.parse(text);
  } on FormatException {
    return null;
  }

  Map<String, String> params;
  String? serverRaw;

  switch (uri.scheme) {
    case 'qianxun':
      // 深链格式：qianxun://pair?…
      if (uri.host.isNotEmpty && uri.host != 'pair') return null;
      params = uri.queryParameters;
      serverRaw = params['server'];
      break;
    case 'http':
    case 'https':
      // PC 配对页链接：path 以 /qx-pair 开头且带 code。
      final path = uri.path;
      if (!(path == '/qx-pair' || path.startsWith('/qx-pair/') || path.endsWith('/qx-pair'))) {
        return null;
      }
      params = uri.queryParameters;
      serverRaw = '${uri.scheme}://${uri.host}${uri.hasPort ? ':${uri.port}' : ''}';
      break;
    default:
      return null;
  }

  final code = (params['code'] ?? '').trim();
  if (code.length < 6 || RegExp(r'\s').hasMatch(code)) return null;

  final server = _normalizeServer(serverRaw);
  if (server == null) return null;

  return QrPairCode(
    server: server,
    code: code,
    name: _clean(params['name']),
    expiresAt: _parseExp(params['exp']),
    lan: _clean(params['lan']),
  );
}

/// `exp` → 过期时刻。缺省/非法返回 null（交给服务端判）。
DateTime? _parseExp(String? raw) {
  final text = raw?.trim();
  if (text == null || text.isEmpty) return null;
  final value = int.tryParse(text);
  if (value == null || value <= 0) return null;
  // 秒 vs 毫秒：> 1e12 只能是毫秒（秒级时间戳到 2286 年才到 1e10）。
  final ms = value > 1000000000000 ? value : value * 1000;
  return DateTime.fromMillisecondsSinceEpoch(ms);
}

String? _clean(String? raw) {
  final text = raw?.trim();
  return (text == null || text.isEmpty) ? null : text;
}

String? _normalizeServer(String? raw) {
  var text = raw?.trim() ?? '';
  if (text.isEmpty) return null;
  if (!text.contains('://')) text = 'https://$text';
  final Uri uri;
  try {
    uri = Uri.parse(text);
  } on FormatException {
    return null;
  }
  if ((uri.scheme != 'https' && uri.scheme != 'http') || uri.host.isEmpty) {
    return null;
  }
  // 只留 origin+路径前缀：配对码不属于任何具体路由。
  final path = uri.path == '/' ? '' : uri.path;
  return '${uri.scheme}://${uri.host}${uri.hasPort ? ':${uri.port}' : ''}$path';
}

/// 码是否已过期（本地时钟判断；手机时钟错乱时会误判——服务端还有一道兜底）。
bool isPairCodeExpired(QrPairCode code, {DateTime? now}) {
  final exp = code.expiresAt;
  if (exp == null) return false;
  return exp.isBefore(now ?? DateTime.now());
}
