// BUG-A/BUG-B 配套测试:键盘兜底资产守卫 + decodeJsBool。
//
// 资产守卫是「防手滑」性质的测试:dsh_page.dart 在运行时
// rootBundle.loadString('assets/qx_keyboard_fallback.js'),资产没登记
// 进 pubspec 的 flutter.assets 时这一句会抛(表现为键盘兜底静默失效)。
// 这里把「资产文件存在 + pubspec 已登记 + JS 含关键符号」钉死,
// 改名/挪目录会立刻被测试抓住,而不是等真机才发现。
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:qianxun_mobile/features/dsh/presentation/webview_host_state.dart';

void main() {
  group('decodeJsBool(BUG-A 探测结果的平台差异)', () {
    test('bool 直通(Android pigeon 通道)', () {
      expect(decodeJsBool(true), isTrue);
      expect(decodeJsBool(false), isFalse);
    });
    test('字符串 true/false(iOS/老通道)', () {
      expect(decodeJsBool('true'), isTrue);
      expect(decodeJsBool('TRUE'), isTrue);
      expect(decodeJsBool('false'), isFalse);
      expect(decodeJsBool('FALSE'), isFalse);
    });
    test('num 0/非 0', () {
      expect(decodeJsBool(0), isFalse);
      expect(decodeJsBool(1), isTrue);
    });
    test('垃圾值兜底为 false(判错会双份补偿叠加)', () {
      expect(decodeJsBool(null), isFalse);
      expect(decodeJsBool(''), isFalse);
      expect(decodeJsBool('undefined'), isFalse);
    });
  });

  group('qx_keyboard_fallback.js 资产守卫', () {
    const assetPath = 'assets/qx_keyboard_fallback.js';

    test('资产文件存在', () {
      expect(File(assetPath).existsSync(), isTrue, reason: '$assetPath 缺失');
    });

    test('pubspec.yaml 已登记该资产', () {
      final pubspec = File('pubspec.yaml').readAsStringSync();
      expect(pubspec.contains('- $assetPath'), isTrue,
          reason: 'flutter.assets 未登记 $assetPath');
    });

    test('JS 定义 __qxKb 通道并带座位推导/模式 a-b 关键符号', () {
      final js = File(assetPath).readAsStringSync();
      // 壳桥接的唯一入口(dsh_page build() 的逐帧转发调它)。
      expect(js.contains('window.__qxKb ='), isTrue);
      expect(js.contains('__qxKbHeight'), isTrue);
      // 防重复注入(custom.js 定制层部署后双份补偿的闸门之一)。
      expect(js.contains('__qxKbFallbackInstalled'), isTrue);
      // 座位推导的三代 data-slot 候选。
      expect(js.contains("conversation.composer'"), isTrue);
      expect(js.contains('conversation.composer.dock'), isTrue);
      expect(js.contains('conversation.composer.bar'), isTrue);
      // 主路径是聚焦元素+定位祖先 walk(lead 情报:现 DSH build 无
      // conversation.composer data-slot,composer 多为 fixed 停靠)。
      expect(js.contains("position === 'fixed'"), isTrue);
      expect(js.contains("document.activeElement"), isTrue);
      // 模式 a/b(kbPadKey)是「hide 首帧上跳」修复的核心。
      expect(js.contains('kbPadKey'), isTrue);
    });
  });
}
