import 'dart:async';

import 'package:flutter/material.dart';
import 'package:mobile_scanner/mobile_scanner.dart';

import '../../../app/theme/qx_tokens.dart';
import '../../../app/theme/qx_type.dart';

/// 扫码配对弹层（M2）。
///
/// 返回扫描到的原始文本（`Navigator.pop(context, raw)`）；用户关闭返回
/// null。解析与分派不在这里做——调用方（添加弹层的 `scanAndPair`）拿
/// 文本走同一条粘贴分派链，扫码与粘贴行为完全一致。
///
/// 相机不可用 / 权限被拒：`MobileScannerController.start()` 会抛异常
/// （autoStart:false 才能归我们接住），给出可读错误态，不白屏不崩。
/// 输入回退（粘贴配对码）由添加弹层负责，这里只管扫。
Future<String?> showQrPairScanSheet(BuildContext context) {
  return showModalBottomSheet<String>(
    context: context,
    isScrollControlled: true,
    useSafeArea: true,
    builder: (_) => const QrPairScanSheet(),
  );
}

class QrPairScanSheet extends StatefulWidget {
  const QrPairScanSheet({super.key});

  @override
  State<QrPairScanSheet> createState() => _QrPairScanSheetState();
}

class _QrPairScanSheetState extends State<QrPairScanSheet> {
  MobileScannerController? _controller;
  String? _error;
  // 防连扫：同一张码只会触发一次 pop（onDetect 是逐帧回调）。
  bool _done = false;

  @override
  void initState() {
    super.initState();
    _controller = MobileScannerController(autoStart: false);
    _start();
  }

  Future<void> _start() async {
    try {
      await _controller?.start();
      if (mounted) setState(() => _error = null);
    } catch (_) {
      // MobileScannerException：权限被拒 / 没有相机 / 相机被占用。
      if (mounted) {
        setState(() {
          _error = '相机没有启动。请在系统设置里允许千寻使用相机，'
              '或回到上一页直接粘贴配对码。';
        });
      }
    }
  }

  Future<void> _onDetect(BarcodeCapture capture) async {
    if (_done) return;
    for (final barcode in capture.barcodes) {
      final raw = barcode.rawValue;
      if (raw == null || raw.isEmpty) continue;
      _done = true;
      await _controller?.stop();
      if (mounted) Navigator.pop(context, raw);
      return;
    }
  }

  @override
  void dispose() {
    unawaited(_controller?.dispose());
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;

    return ClipRRect(
      borderRadius: const BorderRadius.vertical(top: Radius.circular(20)),
      child: SizedBox(
        height: MediaQuery.of(context).size.height * 0.85,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            // 头部：标题 + 取消。
            Padding(
              padding: const EdgeInsets.fromLTRB(
                QxSpace.l,
                QxSpace.l,
                QxSpace.s,
                QxSpace.m,
              ),
              child: Row(
                children: [
                  const Expanded(
                    child: Text('扫描电脑上的配对二维码', style: QxType.title),
                  ),
                  IconButton(
                    onPressed: () => Navigator.pop(context),
                    icon: const Icon(Icons.close, size: 22),
                    tooltip: '关闭',
                  ),
                ],
              ),
            ),
            Expanded(
              child: _error != null
                  ? _ScanError(message: _error!, onRetry: _start)
                  : MobileScanner(
                      controller: _controller,
                      onDetect: _onDetect,
                    ),
            ),
            Padding(
              padding: const EdgeInsets.fromLTRB(
                QxSpace.l,
                QxSpace.m,
                QxSpace.l,
                QxSpace.l,
              ),
              child: Text(
                '把二维码对准取景框即可，识别到会自动添加。'
                '没有相机时可在「添加电脑」里粘贴配对码。',
                style: QxType.caption.copyWith(
                  color: scheme.onSurfaceVariant,
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _ScanError extends StatelessWidget {
  const _ScanError({required this.message, required this.onRetry});

  final String message;
  final VoidCallback onRetry;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return Center(
      child: Padding(
        padding: const EdgeInsets.all(QxSpace.xl),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            Icon(Icons.videocam_off_outlined,
                size: 40, color: scheme.onSurfaceVariant),
            const SizedBox(height: QxSpace.m),
            Text(
              message,
              textAlign: TextAlign.center,
              style: QxType.body.copyWith(color: scheme.onSurfaceVariant),
            ),
            const SizedBox(height: QxSpace.l),
            OutlinedButton(onPressed: onRetry, child: const Text('重试')),
          ],
        ),
      ),
    );
  }
}
