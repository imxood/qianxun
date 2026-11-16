import 'package:flutter/material.dart';

/// WebView 加载进度条（docs/34 §5 B0：此前加载全程无反馈）。
///
/// 0 = 不定长（刚开始，还没拿到进度）；1–99 显示实际进度；≥100 隐藏。
/// 以 overlay 叠在 WebView 顶部，不占布局——WebView 尺寸变化会牵连
/// 软键盘策略（见 dsh_page.dart 渲染模式注释）。
class DshProgressBar extends StatelessWidget {
  const DshProgressBar({super.key, required this.progress});

  /// 0–100，来自 NavigationDelegate.onProgressChanged。
  final int progress;

  @override
  Widget build(BuildContext context) {
    if (progress >= 100) return const SizedBox.shrink();
    return LinearProgressIndicator(
      value: progress <= 0 ? null : progress / 100,
      minHeight: 2,
    );
  }
}