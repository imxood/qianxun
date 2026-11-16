import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:qianxun_mobile/app/theme/qx_theme.dart';
import 'package:qianxun_mobile/shared/widgets/confirm_dialog.dart';

/// B0：破坏性操作二次确认原语（docs/34 §4.2/§4.4）。
void main() {
  /// 弹一个确认框，返回记录用户选择结果的闭包读取器。
  Future<bool? Function()> openDialog(
    WidgetTester tester, {
    bool destructive = true,
  }) async {
    bool? result;
    await tester.pumpWidget(MaterialApp(
      theme: QxTheme.dark(),
      home: Scaffold(
        body: Builder(
          builder: (context) => Center(
            child: ElevatedButton(
              onPressed: () async {
                result = await showConfirmDialog(
                  context,
                  title: '删除连接',
                  message: '配对信息将被删除，需重新配对。',
                  confirmLabel: '删除',
                  destructive: destructive,
                );
              },
              child: const Text('触发'),
            ),
          ),
        ),
      ),
    ));
    await tester.tap(find.text('触发'));
    await tester.pumpAndSettle();
    return () => result;
  }

  testWidgets('危险确认：红色按钮 + 初始焦点在取消', (tester) async {
    await openDialog(tester);

    final dialogTheme = Theme.of(tester.element(find.byType(ConfirmDialog)));
    final confirm = tester.widget<FilledButton>(find.byType(FilledButton));
    expect(
      confirm.style!.backgroundColor!.resolve({}),
      dialogTheme.colorScheme.error,
    );
    expect(
      confirm.style!.foregroundColor!.resolve({}),
      dialogTheme.colorScheme.onError,
    );

    // 误触回车不能直接执行危险动作：初始焦点必须落在「取消」。
    final focused = tester.binding.focusManager.primaryFocus;
    expect(focused, isNotNull);
    expect(
      focused!.context!.findAncestorWidgetOfExactType<ConfirmDialog>(),
      isNotNull,
    );
    final cancelWidget = tester.widget<TextButton>(
      find.ancestor(
        of: find.text('取消'),
        matching: find.byType(TextButton),
      ),
    );
    expect(cancelWidget.autofocus, isTrue);
  });

  testWidgets('焦点陷阱：Tab 循环不出弹窗', (tester) async {
    await openDialog(tester);
    for (var i = 0; i < 6; i++) {
      await tester.sendKeyEvent(LogicalKeyboardKey.tab);
      await tester.pump();
      final focused = tester.binding.focusManager.primaryFocus;
      expect(focused, isNotNull);
      expect(
        focused!.context!.findAncestorWidgetOfExactType<ConfirmDialog>(),
        isNotNull,
        reason: '第 $i 次 Tab 后焦点跑出了弹窗',
      );
    }
  });

  testWidgets('确认返回 true', (tester) async {
    final result = await openDialog(tester);
    await tester.tap(find.text('删除'));
    await tester.pumpAndSettle();
    expect(result(), isTrue);
    expect(find.byType(ConfirmDialog), findsNothing);
  });

  testWidgets('取消返回 false', (tester) async {
    final result = await openDialog(tester);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(result(), isFalse);
  });

  testWidgets('点遮罩返回 false', (tester) async {
    final result = await openDialog(tester);
    await tester.tapAt(const Offset(5, 5));
    await tester.pumpAndSettle();
    expect(result(), isFalse);
  });

  testWidgets('非危险确认：默认按钮色，不抢焦点到取消', (tester) async {
    await openDialog(tester, destructive: false);
    final confirm = tester.widget<FilledButton>(find.byType(FilledButton));
    expect(confirm.style, isNull);
    final cancelWidget = tester.widget<TextButton>(
      find.ancestor(
        of: find.text('取消'),
        matching: find.byType(TextButton),
      ),
    );
    expect(cancelWidget.autofocus, isFalse);
  });
}