import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter_markdown/flutter_markdown.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../../../app/theme/qx_semantic.dart';
import '../../../../app/theme/qx_tokens.dart';
import '../../../../app/theme/qx_type.dart';
import '../../../../data/notes/sha256.dart';
import '../../../../data/server/sync_client.dart';
import '../../../server/application/server_fleet_controller.dart';
import '../../application/blob_refs.dart';
import '../../application/notes_controller.dart';

/// 笔记 markdown 预览(编辑器眼睛切换 / 冲突对照共用)。
/// 样式与 workspace transcript 的 _MarkdownBody 对齐:紧凑工具风,
/// 不是文档阅读风。
///
/// B4 契约 2:`qx-blob:<sha256>` 图片引用经设备面
/// `GET /api/sync/blobs/{sha256}` 拉取转内存 image 渲染(引用形式不变)。
class NoteMarkdownPreview extends ConsumerWidget {
  const NoteMarkdownPreview({super.key, required this.text});

  final String text;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final theme = Theme.of(context);
    final on = context.qx.textPrimary;
    final dim = context.qx.textSecondary;
    if (text.trim().isEmpty) {
      return Text('(空)', style: QxType.caption.copyWith(color: dim));
    }
    return MarkdownBody(
      data: text,
      selectable: false,
      sizedImageBuilder: (config) {
        final uri = config.uri;
        final sha = blobShaFromUri(uri);
        if (sha != null) return _BlobImage(sha256: sha);
        if (uri.scheme == 'http' || uri.scheme == 'https') {
          return Image.network(
            uri.toString(),
            width: config.width,
            height: config.height,
            errorBuilder: (_, __, ___) => Text('图片加载失败',
                style: QxType.caption.copyWith(color: context.qx.failed)),
          );
        }
        return Text(config.alt ?? uri.toString(),
            style: QxType.caption.copyWith(color: dim));
      },
      styleSheet: MarkdownStyleSheet(
        p: QxType.prose.copyWith(color: on),
        h1: QxType.title.copyWith(color: on),
        h2: QxType.title.copyWith(fontSize: 17, color: on),
        h3: QxType.body.copyWith(fontWeight: FontWeight.w700, color: on),
        h4: QxType.body.copyWith(fontWeight: FontWeight.w700, color: on),
        h5: QxType.body.copyWith(color: dim),
        h6: QxType.caption.copyWith(color: dim),
        em: const TextStyle(fontStyle: FontStyle.italic),
        strong: const TextStyle(fontWeight: FontWeight.w700),
        listBullet: QxType.prose.copyWith(color: on),
        code: QxType.code.copyWith(
          color: dim,
          decoration: TextDecoration.underline,
          decorationColor: dim,
        ),
        codeblockDecoration: BoxDecoration(
          color: context.qx.surfaceSunken,
          borderRadius: QxRadius.controlAll,
          border: Border.all(color: context.qx.hairline),
        ),
        blockquoteDecoration: BoxDecoration(
          color: dim.withValues(alpha: 0.07),
          border: Border(
            left: BorderSide(color: theme.colorScheme.primary, width: 2.5),
          ),
        ),
        blockquote: QxType.prose.copyWith(color: dim),
        blockquotePadding: const EdgeInsets.fromLTRB(
            QxSpace.m, QxSpace.s, QxSpace.m, QxSpace.s),
        horizontalRuleDecoration: BoxDecoration(
          border: Border(top: BorderSide(color: context.qx.hairline)),
        ),
        tableBorder: TableBorder.all(color: context.qx.hairline, width: 1),
        tableHead: QxType.caption.copyWith(fontWeight: FontWeight.w700, color: on),
        tableBody: QxType.caption.copyWith(color: on),
        tableCellsPadding: const EdgeInsets.all(QxSpace.s),
        a: QxType.prose.copyWith(
          color: theme.colorScheme.primary,
          decoration: TextDecoration.underline,
          decorationColor: theme.colorScheme.primary,
        ),
      ),
    );
  }
}

/// qx-blob 图片:设备面拉取 + sha256 校验 + 进程内缓存(同 hash 只拉一次)。
class _BlobImage extends ConsumerStatefulWidget {
  const _BlobImage({required this.sha256});

  final String sha256;

  /// 内存缓存与在途去重(预览反复重建不重复拉取)。
  static final Map<String, Uint8List> _cache = {};
  static final Map<String, Future<Uint8List?>> _inflight = {};

  @override
  ConsumerState<_BlobImage> createState() => _BlobImageState();
}

class _BlobImageState extends ConsumerState<_BlobImage> {
  Uint8List? _bytes;
  String? _error;
  bool _loading = false;

  @override
  void initState() {
    super.initState();
    _load();
  }

  Future<void> _load() async {
    final cached = _BlobImage._cache[widget.sha256];
    if (cached != null) {
      setState(() {
        _bytes = cached;
        _error = null;
      });
      return;
    }
    setState(() {
      _loading = true;
      _error = null;
    });
    final bytes = await _fetch();
    if (!mounted) return;
    setState(() {
      _loading = false;
      _bytes = bytes;
      _error = bytes == null ? (_error ?? '图片加载失败') : null;
    });
  }

  Future<Uint8List?> _fetch() async {
    final existing = _BlobImage._inflight[widget.sha256];
    if (existing != null) return existing;
    final future = _fetchOnce();
    _BlobImage._inflight[widget.sha256] = future;
    try {
      return await future;
    } finally {
      _BlobImage._inflight.remove(widget.sha256);
    }
  }

  Future<Uint8List?> _fetchOnce() async {
    final config = await ref.read(serverStoreProvider).load();
    if (config == null) {
      _error = '未连接服务器,无法加载图片。';
      return null;
    }
    final result = await ref
        .read(syncClientProvider)
        .fetchBlob(config.server, config.deviceToken, widget.sha256);
    switch (result) {
      case BlobOk(:final bytes):
        if (sha256Hex(bytes) != widget.sha256) {
          _error = '图片校验失败';
          return null;
        }
        _BlobImage._cache[widget.sha256] = bytes;
        return bytes;
      case BlobMissing():
        _error = '图片不存在';
        return null;
      case BlobUnreachable(:final message):
        _error = '图片加载失败,$message。';
        return null;
    }
  }

  @override
  Widget build(BuildContext context) {
    final qx = context.qx;
    if (_bytes != null) {
      return Padding(
        padding: const EdgeInsets.symmetric(vertical: QxSpace.xs),
        child: Image.memory(_bytes!, fit: BoxFit.contain),
      );
    }
    if (_loading) {
      return const Padding(
        padding: EdgeInsets.symmetric(vertical: QxSpace.s),
        child: SizedBox(
          width: 16,
          height: 16,
          child: CircularProgressIndicator(strokeWidth: 2),
        ),
      );
    }
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: QxSpace.xs),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Flexible(
            child: Text(_error ?? '图片加载失败',
                style: QxType.caption.copyWith(color: qx.failed)),
          ),
          TextButton(
            onPressed: _load,
            style: TextButton.styleFrom(
              visualDensity: VisualDensity.compact,
              tapTargetSize: MaterialTapTargetSize.shrinkWrap,
              minimumSize: Size.zero,
              padding: const EdgeInsets.symmetric(horizontal: QxSpace.s),
            ),
            child: const Text('重试'),
          ),
        ],
      ),
    );
  }
}
