import 'package:flutter/material.dart';

/// 破坏性操作二次确认（docs/34 §4.2）。
///
/// 焦点陷阱（§4.4）由 [showDialog] 的 ModalRoute 自带 FocusScope 提供：
/// Tab/Shift+Tab 只在弹窗内循环，不会跑到背后的页面。
///
/// [destructive] 时确认按钮用 error 红色、初始焦点落在「取消」——
/// 误触回车/空格不会直接执行危险动作。
class ConfirmDialog extends StatelessWidget {
  const ConfirmDialog({
    super.key,
    required this.title,
    this.message,
    this.confirmLabel = '确认',
    this.cancelLabel = '取消',
    this.destructive = false,
  });

  final String title;
  final String? message;
  final String confirmLabel;
  final String cancelLabel;
  final bool destructive;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return AlertDialog(
      title: Text(title),
      content: message == null ? null : Text(message!),
      actions: [
        TextButton(
          autofocus: destructive,
          onPressed: () => Navigator.of(context).pop(false),
          child: Text(cancelLabel),
        ),
        FilledButton(
          style: destructive
              ? FilledButton.styleFrom(
                  backgroundColor: scheme.error,
                  foregroundColor: scheme.onError,
                )
              : null,
          onPressed: () => Navigator.of(context).pop(true),
          child: Text(confirmLabel),
        ),
      ],
    );
  }
}

/// 弹确认框；用户点确认返回 true，取消/点遮罩返回 false。
Future<bool> showConfirmDialog(
  BuildContext context, {
  required String title,
  String? message,
  String confirmLabel = '确认',
  String cancelLabel = '取消',
  bool destructive = false,
}) async {
  final ok = await showDialog<bool>(
    context: context,
    builder: (_) => ConfirmDialog(
      title: title,
      message: message,
      confirmLabel: confirmLabel,
      cancelLabel: cancelLabel,
      destructive: destructive,
    ),
  );
  return ok == true;
}