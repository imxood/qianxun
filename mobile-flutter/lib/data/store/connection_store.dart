import '../dsh/pair_url.dart';
import 'secure_kv.dart';
import 'dart:convert';

/// 一条已保存的电脑连接。
///
/// 存储键沿用 RN 客户端的 `qx.connections.v1`，schema 一致——不是为了兼容
/// 旧客户端（两个 App 不共享沙箱），而是为了让 schema 本身有明确出处、
/// 便于人工核对。
///
/// ## 必须有值相等性
///
/// `dshConnectionProvider` 是 `Provider.family<DshConnection, Connection?>`，
/// family 用 `==` 定位条目。**没有 `==` 时它用的是对象身份**，而每次从
/// SharedPreferences 重新加载都会造出全新的 `Connection` 实例 —— 于是
/// family 每次都是「新条目」，`DshConnection` 被反复重建、WebSocket 被
/// 反复拆掉重连。
///
/// 实测症状（**只有真机/模拟器上才看得见**，widget 测试碰不到）：App 日志
/// 里连续出现多个 `link 发起连接 #N` 与 `★ 就绪 #N`，clientId 各不相同，
/// 而界面永远停在「正在连接电脑…」，会话列表永远拿不到数据。
///
/// 所以这里比的是**影响连接的那几个字段**：
/// - `id`：换机器
/// - `url`：改了地址
/// - `qxToken`：**同一台机器重新配对**（`copyWith` 保留 id，所以只有把
///   token 算进去，重新配对后才会重建连接用上新凭据）
///
/// `name` / `lastUsedAt` / `hostname` 只是展示信息，变了不该重建 socket。
/// 连接来源。
///
/// - `lan`：旧有形态，直连局域网网关（配对链接指向 `http://<ip>:23090/qx-gate`）。
/// - `server`：服务器舰队里的实例（M1），数据经 qx-server 反代
///   （`https://<域名>/i/{iid}/`）。**不持久化**——舰队是服务器投影，
///   每次轮询重建，存进 `qx.connections.v1` 只会造成两份真相。
abstract final class ConnSource {
  static const String lan = 'lan';
  static const String server = 'server';
}

class Connection {
  const Connection({
    required this.id,
    required this.name,
    required this.url,
    required this.addedAt,
    this.lastUsedAt = 0,
    this.qxToken,
    this.hostname,
    this.appVersion,
    this.source = ConnSource.lan,
    this.iid,
  });

  @override
  bool operator ==(Object other) =>
      other is Connection &&
      other.id == id &&
      other.url == url &&
      other.qxToken == qxToken;

  @override
  int get hashCode => Object.hash(id, url, qxToken);

  final String id;
  final String name;

  /// 配对链接（归一化后）。
  final String url;
  final int addedAt;
  final int lastUsedAt;

  /// 兑换得到的长期 `qx_token`。
  ///
  /// 存下来是因为 `?code=` 是一次性的：兑换一次之后，原始链接就废了。
  /// 不存就等于每次冷启动都要重新扫码。
  final String? qxToken;

  /// 最近一次探测拿到的电脑名。
  final String? hostname;
  final String? appVersion;

  /// 来源（[ConnSource]）。旧数据（JSON 里没有这个字段）一律 `lan`。
  final String source;

  /// 服务器实例 id（`pc-…`）。仅 `source == server` 有值。
  final String? iid;

  /// 服务器舰队实例的临时连接条目（M1）。
  ///
  /// `qxToken` 携带的是 **deviceToken**——DshPage 的服务器分支用它走
  /// `/api/enter` 换双 cookie，语义与 LAN 的 `qx_token` 不同但字段复用
  /// （讨论轮定案：不为一次性投影扩存储）。
  factory Connection.serverInstance({
    required String server,
    required String iid,
    required String name,
    required String deviceToken,
  }) {
    final base = Uri.parse(server);
    // 不用 `base.origin`：它对缺 host/非 http(s) 的 Uri 会**抛异常**，
    // 而 server 串来自扫码/存储，宁可慢一步防御。
    final origin =
        '${base.scheme}://${base.host}${base.hasPort ? ':${base.port}' : ''}';
    return Connection(
      // `srv:` 前缀保证与 LAN id（'c'+base36 时间戳）永不相撞。
      id: 'srv:$iid',
      name: name,
      url: '$origin/i/$iid/',
      addedAt: 0,
      qxToken: deviceToken,
      source: ConnSource.server,
      iid: iid,
    );
  }

  factory Connection.fromJson(Map<String, Object?> json) => Connection(
        id: (json['id'] as String?) ?? '',
        name: (json['name'] as String?) ?? '未命名',
        url: (json['url'] as String?) ?? '',
        addedAt: (json['addedAt'] as num?)?.toInt() ?? 0,
        lastUsedAt: (json['lastUsedAt'] as num?)?.toInt() ?? 0,
        qxToken: json['qxToken'] as String?,
        hostname: json['hostname'] as String?,
        appVersion: json['appVersion'] as String?,
        source: (json['source'] as String?) ?? ConnSource.lan,
        iid: json['iid'] as String?,
      );

  Map<String, Object?> toJson() => {
        'id': id,
        'name': name,
        'url': url,
        'addedAt': addedAt,
        'lastUsedAt': lastUsedAt,
        'qxToken': qxToken,
        'hostname': hostname,
        'appVersion': appVersion,
        // source 只在非默认时写出，保持旧 schema 的 JSON 形状可人工核对。
        if (source != ConnSource.lan) 'source': source,
        if (iid != null) 'iid': iid,
      };

  Connection copyWith({
    String? name,
    String? url,
    int? lastUsedAt,
    String? qxToken,
    String? hostname,
    String? appVersion,
    String? source,
    String? iid,
    bool clearToken = false,
  }) =>
      Connection(
        id: id,
        name: name ?? this.name,
        url: url ?? this.url,
        addedAt: addedAt,
        lastUsedAt: lastUsedAt ?? this.lastUsedAt,
        qxToken: clearToken ? null : (qxToken ?? this.qxToken),
        hostname: hostname ?? this.hostname,
        appVersion: appVersion ?? this.appVersion,
        source: source ?? this.source,
        iid: iid ?? this.iid,
      );

  /// 配对链接解析结果。存的是归一化形式，解析应当总是成功。
  /// 服务器条目的 url 是 `/i/{iid}/`，不是配对链接，恒为 null。
  PairUrl? get pair => PairUrl.tryParse(url);

  /// 鉴权用 token：优先存下来的兑换结果。
  String? get effectiveToken => qxToken ?? pair?.token;

  /// 展示用主机。服务器条目展示服务器域名。
  String get displayHost =>
      source == ConnSource.server
          ? (Uri.tryParse(url)?.host ?? url)
          : (pair?.displayHost ?? url);

  /// 列表排序用：最近用过优先，其次最近添加。
  static int compareFresh(Connection a, Connection b) {
    final byUsed = (b.lastUsedAt).compareTo(a.lastUsedAt);
    if (byUsed != 0) return byUsed;
    return b.addedAt.compareTo(a.addedAt);
  }
}

/// 一次操作的结果（成功带提示语，失败带可展示的原因）。
class OpResult {
  const OpResult.ok(this.message) : error = null;
  const OpResult.fail(this.error) : message = null;

  final String? message;
  final String? error;

  bool get isOk => error == null;
}

/// 连接仓库。凭据经 [CredentialVault] 存 Keystore（B2），
/// 旧明文键由 vault 幂等迁移；密钥失效时降级明文并亮重新配对出口。
class ConnectionStore {
  ConnectionStore({CredentialVault? vault})
      : _vault = vault ?? CredentialVault.instance;

  final CredentialVault _vault;
  static const String _key = kConnectionsKey;

  Future<List<Connection>> load() async {
    try {
      final raw = await _vault.read(_key);
      if (raw == null || raw.isEmpty) return const [];
      final decoded = jsonDecode(raw);
      if (decoded is! List) return const [];
      return decoded
          .whereType<Map>()
          .map((e) => Connection.fromJson(e.cast<String, Object?>()))
          .where((c) => c.id.isNotEmpty && c.url.isNotEmpty)
          .toList();
    } catch (_) {
      // 存储损坏不该让 App 起不来。
      return const [];
    }
  }

  Future<void> save(List<Connection> connections) async {
    try {
      await _vault.write(
        _key,
        jsonEncode(connections.map((c) => c.toJson()).toList()),
      );
    } catch (_) {
      // 存不进去也不能让界面崩。
    }
  }

  /// 生成一个新 id。
  static String newId() => 'c${DateTime.now().millisecondsSinceEpoch.toRadixString(36)}';
}
