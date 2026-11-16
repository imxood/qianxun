import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:qianxun_mobile/features/dsh/presentation/external_link.dart';
import 'package:qianxun_mobile/features/dsh/presentation/webview_progress.dart';

/// B0：WebView 加载进度 + 外链真正可点（docs/34 §5）。
void main() {
  group('DshProgressBar', () {
    Future<void> pumpBar(WidgetTester tester, int progress) async {
      await tester.pumpWidget(MaterialApp(
        home: Scaffold(body: DshProgressBar(progress: progress)),
      ));
    }

    testWidgets('0 = 不定长进度', (tester) async {
      await pumpBar(tester, 0);
      final bar = tester.widget<LinearProgressIndicator>(
        find.byType(LinearProgressIndicator),
      );
      expect(bar.value, isNull);
    });

    testWidgets('1–99 显示实际进度', (tester) async {
      await pumpBar(tester, 42);
      final bar = tester.widget<LinearProgressIndicator>(
        find.byType(LinearProgressIndicator),
      );
      expect(bar.value, closeTo(0.42, 1e-9));
    });

    testWidgets('100 隐藏', (tester) async {
      await pumpBar(tester, 100);
      expect(find.byType(LinearProgressIndicator), findsNothing);
    });

    testWidgets('超过 100 也隐藏', (tester) async {
      await pumpBar(tester, 120);
      expect(find.byType(LinearProgressIndicator), findsNothing);
    });
  });

  group('openExternalLink', () {
    test('scheme 白名单只放 http/https/mailto/tel', () {
      expect(externalLinkSchemes, {'http', 'https', 'mailto', 'tel'});
    });

    Future<void> pumpOpener(WidgetTester tester, String url) async {
      // 测试环境没有平台插件：给 url_launcher 通道挂 mock，
      // canLaunch/launch 一律 false，确定性走失败分支。
      const channel = MethodChannel('plugins.flutter.io/url_launcher');
      tester.binding.defaultBinaryMessenger
          .setMockMethodCallHandler(channel, (call) async => false);
      addTearDown(() => tester.binding.defaultBinaryMessenger
          .setMockMethodCallHandler(channel, null));
      await tester.pumpWidget(MaterialApp(
        home: Scaffold(
          body: Builder(
            builder: (context) => Center(
              child: ElevatedButton(
                onPressed: () => openExternalLink(context, url),
                child: const Text('打开'),
              ),
            ),
          ),
        ),
      ));
      await tester.tap(find.text('打开'));
      // 两次平台通道 await 先落地，再 settle SnackBar 入场动画。
      await tester.pump();
      await tester.pump();
      await tester.pumpAndSettle();
    }

    testWidgets('不支持的 scheme 不尝试打开，直接提示', (tester) async {
      await pumpOpener(tester, 'javascript:alert(1)');
      expect(find.text('打不开这个链接'), findsOneWidget);
      expect(find.text('复制'), findsOneWidget);
    });

    testWidgets('打开失败给提示 + 复制兜底', (tester) async {
      // 测试环境没有平台插件：canLaunchUrl/launchUrl 走失败分支，
      // 必须落到 SnackBar 而不是静默（修复前只写日志）。
      await pumpOpener(tester, 'https://example.com/page');
      expect(find.text('打不开这个链接'), findsOneWidget);

      // 「复制」把链接放进剪贴板，用户可手动粘贴到浏览器。
      final calls = <MethodCall>[];
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform,
        (call) async {
          calls.add(call);
          return null;
        },
      );
      addTearDown(() => tester.binding.defaultBinaryMessenger
          .setMockMethodCallHandler(SystemChannels.platform, null));
      await tester.tap(find.text('复制'));
      await tester.pump();
      expect(
        calls.where((c) => c.method == 'Clipboard.setData').single.arguments,
        {'text': 'https://example.com/page'},
      );
    });
  });
}