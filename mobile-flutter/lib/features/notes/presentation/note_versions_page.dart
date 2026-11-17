import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';

import '../../../app/theme/qx_semantic.dart';
import '../../../app/theme/qx_tokens.dart';
import '../../../app/theme/qx_type.dart';
import '../../../data/server/sync_client.dart';
import '../../../shared/widgets/confirm_dialog.dart';
import '../../../shared/widgets/primitives.dart';
import '../application/notes_controller.dart';
import 'widgets/sync_status_badge.dart';

/// `/notes/versions/:id` — 版本历史页(B4 契约 3)。
///
/// 列表来自 `GET /api/notes/{id}/versions`;恢复走
/// `POST …/versions/{rev}/restore`(服务端生成新 rev,既有 CAS/冲突流程)。
/// 离线/未配对:列表不可得,恢复禁用,一句原因。
class NoteVersionsPage extends ConsumerStatefulWidget {
  const NoteVersionsPage({super.key, required this.noteId});

  final String noteId;

  @override
  ConsumerState<NoteVersionsPage> createState() => _NoteVersionsPageState();
}

class _NoteVersionsPageState extends ConsumerState<NoteVersionsPage> {
  late final NotesController _controller;
  List<NoteVersion>? _versions;
  String? _error;
  bool _loading = true;
  bool _restoring = false;

  @override
  void initState() {
    super.initState();
    _controller = ref.read(notesControllerProvider.notifier);
    _load();
  }

  Future<void> _load() async {
    setState(() => _loading = true);
    final result = await _controller.fetchVersions(widget.noteId);
    if (!mounted) return;
    setState(() {
      _loading = false;
      switch (result) {
        case VersionsOk(:final versions):
          _versions = versions.toList()
            ..sort((a, b) => b.rev.compareTo(a.rev));
          _error = null;
        case VersionsRejected(:final message):
          _error = message;
        case VersionsUnreachable(:final message):
          _error = message;
      }
    });
  }

  Future<void> _restore(NoteVersion version) async {
    final ok = await showConfirmDialog(
      context,
      title: '恢复版本',
      message: '将以该版本内容生成新版本。',
      confirmLabel: '恢复',
    );
    if (!ok || !mounted) return;
    setState(() => _restoring = true);
    final done = await _controller.restoreVersion(widget.noteId, version.rev);
    if (!mounted) return;
    setState(() => _restoring = false);
    if (done) {
      await _load();
    } else {
      setState(() => _error = ref.read(notesControllerProvider).error);
    }
  }

  @override
  Widget build(BuildContext context) {
    final qx = context.qx;
    final entry = ref.read(notesStoreProvider).entry(widget.noteId);
    NoteConflictPair? conflict;
    for (final p in _controller.conflictPairs()) {
      if (p.copy.id == widget.noteId || p.original?.id == widget.noteId) {
        conflict = p;
        break;
      }
    }
    // 离线/未配对(列表拉取失败)时恢复禁用。
    final offline = _error != null;

    return Scaffold(
      backgroundColor: qx.canvas,
      appBar: AppBar(title: const Text('版本历史')),
      body: Column(
        children: [
          if (entry != null)
            SyncStatusBadge.bar(
              entry: entry,
              conflict: conflict,
              onConflictAction: conflict == null
                  ? null
                  : () => context.push(
                      '/notes/conflict/${Uri.encodeComponent(conflict!.copy.id)}'),
            ),
          if (_error != null)
            Padding(
              padding: const EdgeInsets.fromLTRB(
                  QxSpace.l, QxSpace.s, QxSpace.l, 0),
              child: InlineNotice(text: _error!, isError: true),
            ),
          Expanded(
            child: _loading
                ? const Center(child: CircularProgressIndicator())
                : (_versions == null || _versions!.isEmpty)
                    ? Center(
                        child: Text(
                          offline ? '无法获取版本历史' : '暂无历史版本',
                          style: QxType.caption
                              .copyWith(color: qx.textTertiary),
                        ),
                      )
                    : ListView.separated(
                        padding: const EdgeInsets.all(QxSpace.l),
                        itemCount: _versions!.length,
                        separatorBuilder: (_, __) =>
                            const SizedBox(height: QxSpace.s),
                        itemBuilder: (context, i) {
                          final v = _versions![i];
                          final t = DateTime.fromMillisecondsSinceEpoch(
                              v.createdAt);
                          String two(int n) => n.toString().padLeft(2, '0');
                          final timeText = '${t.year}-${two(t.month)}-'
                              '${two(t.day)} ${two(t.hour)}:${two(t.minute)}';
                          return Material(
                            color: qx.surface,
                            borderRadius: QxRadius.cardAll,
                            child: Padding(
                              padding: const EdgeInsets.symmetric(
                                  horizontal: QxSpace.l,
                                  vertical: QxSpace.m),
                              child: Row(
                                children: [
                                  Expanded(
                                    child: Column(
                                      crossAxisAlignment:
                                          CrossAxisAlignment.start,
                                      children: [
                                        Text(
                                          'rev ${v.rev}'
                                          '${v.title.isEmpty ? '' : ' · ${v.title}'}',
                                          maxLines: 1,
                                          overflow: TextOverflow.ellipsis,
                                          style: QxType.body.copyWith(
                                              color: qx.textPrimary),
                                        ),
                                        const SizedBox(height: QxSpace.xxs),
                                        Text(timeText,
                                            style: QxType.micro.copyWith(
                                                color: qx.textTertiary)),
                                      ],
                                    ),
                                  ),
                                  TextButton(
                                    onPressed: offline || _restoring
                                        ? null
                                        : () => _restore(v),
                                    child: const Text('恢复'),
                                  ),
                                ],
                              ),
                            ),
                          );
                        },
                      ),
          ),
        ],
      ),
    );
  }
}
