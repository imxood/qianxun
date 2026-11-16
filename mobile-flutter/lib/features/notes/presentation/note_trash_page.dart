import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';

import '../../../app/theme/qx_semantic.dart';
import '../../../app/theme/qx_tokens.dart';
import '../../../app/theme/qx_type.dart';
import '../../../data/notes/notes_store.dart';
import '../../../shared/widgets/confirm_dialog.dart';
import '../../../shared/widgets/primitives.dart';
import '../application/notes_controller.dart';

/// 回收站:本地墓碑的恢复 / 彻底删除。
/// 路由 `/notes/trash`（B2：GoRouter 注册，替换 Navigator.push）。
class NoteTrashPage extends ConsumerWidget {
  const NoteTrashPage({super.key});

  Future<void> _purge(BuildContext context, WidgetRef ref, NoteEntry note) async {
    final ok = await showConfirmDialog(
      context,
      title: '彻底删除',
      message: '「${note.title.isEmpty ? '未命名' : note.title}」将永久删除,不可恢复。',
      confirmLabel: '彻底删除',
      destructive: true,
    );
    if (!ok || !context.mounted) return;
    await ref.read(notesControllerProvider.notifier).purgeNote(note.id);
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final state = ref.watch(notesControllerProvider);
    final controller = ref.read(notesControllerProvider.notifier);
    final notes = controller.trashNotes();
    return Scaffold(
      appBar: AppBar(title: const Text('回收站')),
      body: Column(
        children: [
          if (state.error != null)
            Padding(
              padding: const EdgeInsets.fromLTRB(
                  QxSpace.l, QxSpace.s, QxSpace.l, 0),
              child: InlineNotice(text: state.error!, isError: true),
            ),
          Expanded(
            child: notes.isEmpty
                ? EmptyHero(
                    title: '回收站是空的',
                    icon: Icons.delete_outline,
                    action: FilledButton(
                      onPressed: () => context.canPop()
                          ? context.pop()
                          : context.go('/notes'),
                      child: const Text('返回笔记'),
                    ),
                  )
                : ListView.separated(
                    padding: const EdgeInsets.all(QxSpace.l),
                    itemCount: notes.length,
                    separatorBuilder: (_, __) =>
                        const SizedBox(height: QxSpace.s),
                    itemBuilder: (context, i) => _TrashRow(
                      note: notes[i],
                      onRestore: () => controller.restoreNote(notes[i].id),
                      onPurge: () => _purge(context, ref, notes[i]),
                    ),
                  ),
          ),
        ],
      ),
    );
  }
}

class _TrashRow extends StatelessWidget {
  const _TrashRow({
    required this.note,
    required this.onRestore,
    required this.onPurge,
  });

  final NoteEntry note;
  final VoidCallback onRestore;
  final VoidCallback onPurge;

  @override
  Widget build(BuildContext context) {
    final qx = context.qx;
    final t = DateTime.fromMillisecondsSinceEpoch(note.updatedAt);
    String two(int n) => n.toString().padLeft(2, '0');
    final timeText = '${two(t.month)}-${two(t.day)} ${two(t.hour)}:${two(t.minute)}';
    return Material(
      color: qx.surface,
      borderRadius: QxRadius.cardAll,
      child: Padding(
        padding: const EdgeInsets.fromLTRB(
            QxSpace.m, QxSpace.s, QxSpace.s, QxSpace.s),
        child: Row(
          children: [
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    note.title.isEmpty ? '未命名' : note.title,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: QxType.body.copyWith(color: qx.textPrimary),
                  ),
                  const SizedBox(height: QxSpace.xxs),
                  Row(
                    children: [
                      Text(timeText,
                          style:
                              QxType.micro.copyWith(color: qx.textTertiary)),
                      if (note.dirty) ...[
                        const SizedBox(width: QxSpace.s),
                        Text('待同步',
                            style: QxType.micro.copyWith(color: qx.waiting)),
                      ],
                    ],
                  ),
                ],
              ),
            ),
            TextButton(onPressed: onRestore, child: const Text('恢复')),
            TextButton(
              onPressed: onPurge,
              style: TextButton.styleFrom(foregroundColor: qx.failed),
              child: const Text('彻底删除'),
            ),
          ],
        ),
      ),
    );
  }
}