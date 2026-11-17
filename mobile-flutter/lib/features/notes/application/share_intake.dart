/// 系统分享接入(B4 契约 6):文本/图片 → 新建笔记草稿。
///
/// 冷启动走 getInitialMedia(消费后 reset),热启动走 getMediaStream。
/// 纯解析函数与插件解耦,可单测;插件调用仅 Android(测试宿主跳过)。
library;

import 'dart:async';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:receive_sharing_intent/receive_sharing_intent.dart';

import '../../../core/qx_log.dart';
import 'blob_refs.dart';
import 'notes_controller.dart';

/// 中性分享条目(与插件类型解耦,纯函数单测用)。
class SharedItem {
  const SharedItem({this.text, this.imagePath});

  final String? text;
  final String? imagePath;
}

/// 分享草稿:标题/文本正文/待上传图片路径。
class ShareDraft {
  const ShareDraft({
    required this.title,
    required this.body,
    required this.imagePaths,
  });

  final String title;
  final String body;
  final List<String> imagePaths;
}

/// 纯函数:分享条目 → 草稿。标题=首段文本首个非空行(截 40);
/// 无文本有图片→「图片笔记」;全空→空草稿(调用方丢弃)。
ShareDraft buildShareDraft(List<SharedItem> items) {
  final texts = <String>[];
  final images = <String>[];
  for (final item in items) {
    final t = item.text?.trim();
    if (t != null && t.isNotEmpty) texts.add(t);
    final p = item.imagePath;
    if (p != null && p.isNotEmpty) images.add(p);
  }
  var title = '';
  if (texts.isNotEmpty) {
    for (final line in texts.first.split('\n')) {
      final trimmed = line.trim();
      if (trimmed.isNotEmpty) {
        title = trimmed.length > 40 ? trimmed.substring(0, 40) : trimmed;
        break;
      }
    }
  }
  if (title.isEmpty && images.isNotEmpty) title = '图片笔记';
  return ShareDraft(
    title: title,
    body: texts.join('\n\n'),
    imagePaths: images,
  );
}

/// 插件媒体列表 → 中性条目。text/url 收文本(message 优先),
/// image(含 mime 为 image/* 的 file)收图片路径;video/其它跳过。
List<SharedItem> sharedItemsFromMedia(List<SharedMediaFile> files) {
  final out = <SharedItem>[];
  for (final f in files) {
    switch (f.type) {
      case SharedMediaType.text:
      case SharedMediaType.url:
        out.add(SharedItem(text: f.message ?? f.path));
      case SharedMediaType.image:
        out.add(SharedItem(imagePath: f.path));
      case SharedMediaType.file:
        if (f.mimeType != null && f.mimeType!.startsWith('image/')) {
          out.add(SharedItem(imagePath: f.path));
        }
      case SharedMediaType.video:
        break;
    }
  }
  return out;
}

/// 分享接收器(单例)。NotesScreen initState 挂 [attach],
/// 草稿建好后回调 onDraft(noteId) 由 UI 打开编辑页。
class ShareIntake {
  ShareIntake._();

  static final ShareIntake instance = ShareIntake._();

  NotesController? _controller;
  void Function(String noteId)? _onDraft;
  StreamSubscription<List<SharedMediaFile>>? _sub;
  bool _attached = false;

  /// 幂等:重复 attach 只更新控制器/回调,不重复订阅。
  Future<void> attach(
    NotesController controller, {
    void Function(String noteId)? onDraft,
  }) async {
    _controller = controller;
    _onDraft = onDraft;
    // 仅 Android 真机接插件;测试宿主(Windows)/其它平台跳过,
    // 既有 widget 测试不受影响。
    if (!Platform.isAndroid || _attached) return;
    _attached = true;
    try {
      final initial = await ReceiveSharingIntent.instance.getInitialMedia();
      if (initial.isNotEmpty) {
        await _handle(initial);
        await ReceiveSharingIntent.instance.reset();
      }
      _sub = ReceiveSharingIntent.instance.getMediaStream().listen(
        (files) {
          if (files.isNotEmpty) unawaited(_handle(files));
        },
        onError: (Object e) {
          qxlog.warn('share', 'media stream error: $e');
        },
      );
    } on MissingPluginException {
      _attached = false;
      qxlog.warn('share', 'receive_sharing_intent 插件不可用');
    } catch (e) {
      _attached = false;
      qxlog.warn('share', 'attach failed: $e');
    }
  }

  Future<void> detach() async {
    await _sub?.cancel();
    _sub = null;
    _attached = false;
  }

  Future<void> _handle(List<SharedMediaFile> files) async {
    final controller = _controller;
    if (controller == null) return;
    // 等引导完成:store.load() 之前 upsert 会被装载冲掉(竞态)。
    await controller.ready;
    if (!controller.mounted) return;
    final draft = buildShareDraft(sharedItemsFromMedia(files));
    var body = draft.body;
    for (final path in draft.imagePaths) {
      try {
        final bytes = await File(path).readAsBytes();
        final sha = await controller.uploadImage(bytes);
        if (sha != null) {
          body += '${body.isEmpty ? '' : '\n\n'}${blobImageMarkdown(sha)}';
        }
      } catch (e) {
        qxlog.warn('share', 'image read failed: $e');
      }
    }
    if (draft.title.isEmpty && body.isEmpty) return;
    final entry = await controller.createNote(title: draft.title, body: body);
    _onDraft?.call(entry.id);
  }
}
