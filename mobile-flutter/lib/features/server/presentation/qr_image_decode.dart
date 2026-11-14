import 'package:file_picker/file_picker.dart';
import 'package:mobile_scanner/mobile_scanner.dart';

/// 「从图片识别二维码」：选一张图片 → 解码出二维码原始文本。
///
/// 解码与配对分派解耦——解出的 raw 交给 `performPairSubmit`
/// （connections_screen.dart）走与扫码/粘贴完全相同的分派链。
/// [ImagePickPath] / [ImageQrDecoder] 是测试注入缝：测试里
/// mock 掉选图与解码，不依赖真机相册与 ML Kit。
typedef ImagePickPath = Future<String?> Function();
typedef ImageQrDecoder = Future<String?> Function(String path);

/// 图片识别结果：取消（raw/error 皆空，静默）/识别到 raw/失败（带可读 error）。
class QrImageDecodeResult {
  const QrImageDecodeResult.ok(this.raw) : error = null;

  const QrImageDecodeResult.cancelled()
      : raw = null,
        error = null;

  const QrImageDecodeResult.failure(this.error) : raw = null;

  final String? raw;
  final String? error;

  bool get cancelled => raw == null && error == null;
}

/// 选图（系统相册/文件选择器）→ 解码。
/// 用户取消返回 [QrImageDecodeResult.cancelled]；
/// 无二维码 / 解码器异常 都收敛成带可读文案的 failure，绝不抛出。
Future<QrImageDecodeResult> decodeQrFromImage({
  ImagePickPath? pickPath,
  ImageQrDecoder? decode,
}) async {
  final pick = pickPath ?? _pickImagePath;
  final decoder = decode ?? _decodeWithMobileScanner;
  String? path;
  try {
    path = await pick();
  } catch (_) {
    // 选图器自身异常（权限/平台问题）：按失败提示，不崩。
    return const QrImageDecodeResult.failure('打不开图片选择器，请改用粘贴。');
  }
  if (path == null || path.isEmpty) {
    return const QrImageDecodeResult.cancelled();
  }
  String? raw;
  try {
    raw = await decoder(path);
  } catch (_) {
    return const QrImageDecodeResult.failure('二维码识别失败，换一张图片或改用粘贴。');
  }
  final text = raw?.trim();
  if (text == null || text.isEmpty) {
    return const QrImageDecodeResult.failure('图片里没识别到二维码，换一张或改用粘贴。');
  }
  return QrImageDecodeResult.ok(text);
}

Future<String?> _pickImagePath() async {
  // file_picker 11.x 起为静态 API（旧版是 FilePicker.platform.pickFiles）。
  final picked = await FilePicker.pickFiles(type: FileType.image);
  final files = picked?.files;
  if (files == null || files.isEmpty) return null;
  return files.first.path;
}

/// mobile_scanner 的静态图片识别。平台支持：Android、真机 iOS、macOS
/// （iOS 模拟器不支持；桌面端 UnsupportedError）——入口按钮按
/// scanAvailable（android/iOS）显隐，桌面端走粘贴。
/// 用 autoStart:false 的临时 controller：只做解码不碰相机，用完即弃。
Future<String?> _decodeWithMobileScanner(String path) async {
  final controller = MobileScannerController(autoStart: false);
  try {
    final capture = await controller.analyzeImage(path);
    for (final barcode in capture?.barcodes ?? const <Barcode>[]) {
      final value = barcode.rawValue;
      if (value != null && value.trim().isNotEmpty) return value;
    }
    return null;
  } finally {
    // dispose 幂等且不抛；再兜一层防止吞掉上面的解码异常。
    try {
      await controller.dispose();
    } catch (_) {}
  }
}
