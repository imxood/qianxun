import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:qianxun_mobile/app/theme/qx_theme.dart';
import 'package:qianxun_mobile/core/qx_log.dart';
import 'package:qianxun_mobile/features/logs/presentation/logs_screen.dart';

/// B0：日志实时刷新 + 条件贴底（docs/34 §5）。
///
/// 修复前：stream listener 无 setState（新行不显示）；贴底是 final 常量
/// （上翻阅读也被拽回底部）。
void main() {
  setUp(() async {
    await QxLog.instance.clear();
    QxLog.instance.minLevel = QxLevel.trace;
  });

  tearDown(() async {
    await QxLog.instance.clear();
  });

  Future<void> pumpScreen(WidgetTester tester) async {
    await tester.pumpWidget(MaterialApp(
      theme: QxTheme.dark(),
      home: const LogsScreen(),
    ));
    await tester.pump();
  }

  // 级别 chips 也是横向 ListView；只认带 controller 的主列表。
  ScrollController scrollOf(WidgetTester tester) => tester
      .widget<ListView>(
          find.byWidgetPredicate((w) => w is ListView && w.controller != null))
      .controller!;

  testWidgets('新日志行实时显示（不用重进页面）', (tester) async {
    QxLog.instance.info('t', '第一行');
    await pumpScreen(tester);
    // 消息体是 Text.rich，textContaining 要显式搜 RichText。
    expect(find.textContaining('第一行', findRichText: true), findsOneWidget);

    QxLog.instance.info('t', '实时新行');
    // 第一帧落地 stream 事件并 setState；无其他帧调度时 pump 不会
    // 顺手绘制，需要第二帧才把新行画出来（真机有 vsync，不存在此问题）。
    await tester.pump();
    await tester.pump();
    expect(find.textContaining('实时新行', findRichText: true), findsOneWidget);
    expect(find.textContaining('2 条'), findsOneWidget);
  });

  testWidgets('上翻阅读时新行不把人拽回底部', (tester) async {
    for (var i = 0; i < 80; i++) {
      QxLog.instance.info('bulk', '第 $i 行日志内容，足够长以撑出滚动范围');
    }
    await pumpScreen(tester);
    final scroll = scrollOf(tester);
    expect(scroll.position.maxScrollExtent, greaterThan(0));

    // 先贴底再上翻，模拟用户回看历史。
    scroll.jumpTo(scroll.position.maxScrollExtent);
    await tester.pump();
    scroll.jumpTo(0);
    await tester.pump();

    QxLog.instance.info('t', '上翻时来的新行');
    await tester.pump();
    expect(scroll.offset, 0, reason: '上翻阅读时被自动拽回了底部');
    // 新行仍然实时渲染（列表顶部可见）。
    expect(find.textContaining('上翻时来的新行', findRichText: true),
        findsOneWidget);
  });

  testWidgets('贴底时新行自动跟随', (tester) async {
    for (var i = 0; i < 80; i++) {
      QxLog.instance.info('bulk', '第 $i 行日志内容，足够长以撑出滚动范围');
    }
    await pumpScreen(tester);
    final scroll = scrollOf(tester);
    scroll.jumpTo(scroll.position.maxScrollExtent);
    await tester.pump();
    final maxBefore = scroll.position.maxScrollExtent;

    QxLog.instance.info('t', '贴底时来的新行');
    await tester.pump();
    expect(scroll.position.maxScrollExtent, greaterThan(maxBefore));
    expect(scroll.offset, scroll.position.maxScrollExtent,
        reason: '贴底状态下新行没有自动跟随');
  });

  testWidgets('清空需二次确认：取消保留，确认才清', (tester) async {
    QxLog.instance
      ..info('t', '甲')
      ..info('t', '乙');
    await pumpScreen(tester);

    Future<void> openClearMenu() async {
      await tester.tap(find.byTooltip('更多'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('清空日志'));
      await tester.pumpAndSettle();
    }

    await openClearMenu();
    expect(find.text('清空日志？'), findsOneWidget);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(QxLog.instance.entries.length, 2);
    expect(find.textContaining('2 条'), findsOneWidget);

    await openClearMenu();
    await tester.tap(find.text('清空'));
    await tester.pumpAndSettle();
    expect(QxLog.instance.entries, isEmpty);
    expect(find.text('还没有日志'), findsOneWidget);
  });
}