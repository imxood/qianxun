import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

void main() {
  test('polyfill 资产存在且登记进 pubspec', () {
    final file = File('assets/qx_webview_polyfill.js');
    expect(file.existsSync(), isTrue,
        reason: 'assets/qx_webview_polyfill.js 必须在仓库里');
    final pubspec = File('pubspec.yaml').readAsStringSync();
    expect(pubspec.contains('- assets/qx_webview_polyfill.js'), isTrue,
        reason: 'pubspec.yaml 必须登记 polyfill 资产,否则运行时加载失败');
  });

  test('polyfill 覆盖华为 114 内核缺失的三个 API 且幂等守卫在位', () {
    final src = File('assets/qx_webview_polyfill.js').readAsStringSync();
    expect(src.contains('__qxWebviewPolyfillInstalled'), isTrue,
        reason: '防重入守卫,重复注入必须 no-op');
    expect(src.contains('Promise.withResolvers'), isTrue);
    expect(src.contains('AbortSignal.any'), isTrue);
    expect(src.contains('URL.canParse'), isTrue);
    expect(src.contains('Object.defineProperty'), isTrue,
        reason: 'polyfill 必须走 defineProperty,可写可配置,别覆盖真实现');
  });
}
