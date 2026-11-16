import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:url_launcher/url_launcher.dart';

import '../../../core/qx_log.dart';

/// 交给系统处理的外链 scheme。其余（javascript:、file:、自定义协议）
/// 不打开——WebView 侧已 prevent，这里再挡一道。
const Set<String> externalLinkSchemes = {'http', 'https', 'mailto', 'tel'};

/// 真正打开外链（docs/34 §5 B0：此前只写日志，点了没反应）。
///
/// canLaunchUrl 只是提示：Android 11+ 包可见性限制下，系统明明能处理
/// 也可能返回 false。所以 false 时仍直试 launchUrl，失败才提示用户。
Future<void> openExternalLink(BuildContext context, String url) async {
  final messenger = ScaffoldMessenger.of(context);
  final target = Uri.tryParse(url);
  if (target == null || !externalLinkSchemes.contains(target.scheme)) {
    qxlog.warn('dsh', '不支持的外链 scheme：$url');
    _showLinkFailure(messenger, url);
    return;
  }
  qxlog.info('dsh', '外部链接交系统浏览器：$url');
  try {
    if (!await canLaunchUrl(target)) {
      qxlog.warn('dsh', 'canLaunchUrl=false，仍尝试直接打开：$url');
    }
    final ok = await launchUrl(target, mode: LaunchMode.externalApplication);
    if (!ok) _showLinkFailure(messenger, url);
  } catch (e, st) {
    // 测试环境无平台插件时抛 MissingPluginException，同样走失败提示。
    qxlog.error('dsh', '打开外链失败', e, st);
    _showLinkFailure(messenger, url);
  }
}

void _showLinkFailure(ScaffoldMessengerState messenger, String url) {
  messenger.showSnackBar(SnackBar(
    content: const Text('打不开这个链接'),
    action: SnackBarAction(
      label: '复制',
      onPressed: () => Clipboard.setData(ClipboardData(text: url)),
    ),
  ));
}