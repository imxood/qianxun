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
import 'note_editor_page.dart';

/// `/notes` — 笔记列表(全屏导航页,非弹层)。
///
/// 布局定案(讨论轮):mtime 倒序(本地编辑中的排最前,由控制器排序)、
/// 每行=时间+标题+首行摘要;FAB 新建,新建即进编辑页。
/// 绑定当前激活的服务端连接(未配对服务器时显示引导态)。
class NotesScreen extends ConsumerWidget {
  const NotesScreen({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final notes = ref.watch(visibleNotesProvider);
    final state = ref.watch(notesControllerProvider);
    final hasServer = state.boundServer;
    final qx = context.qx;

    return Scaffold(
      backgroundColor: qx.canvas,
      appBar: AppBar(
        title: const Text('笔记'),
        actions: [
          if (state.syncing)
            const Padding(
              padding: EdgeInsets.only(right: QxSpace.l),
              child: Center(
                child: SizedBox(
                  width: 16,
                  height: 16,
                  child: CircularProgressIndicator(strokeWidth: 2),
                ),
              ),
            ),
          IconButton(
            tooltip: '立即同步',
            icon: const Icon(Icons.sync),
            onPressed: () => ref.read(notesControllerProvider.notifier).sync(),
          ),
        ],
      ),
      floatingActionButton: hasServer
          ? FloatingActionButton(
              onPressed: () async {
                final controller = ref.read(notesControllerProvider.notifier);
                final entry = await controller.createNote();
                if (context.mounted) {
                  await NoteEditorPage.open(context, entry.id);
                }
              },
              child: const Icon(Icons.add),
            )
          : null,
      body: !hasServer
          ? const _NoServerHint()
          : notes.isEmpty && state.loading
              ? const Center(child: CircularProgressIndicator())
              : notes.isEmpty
                  ? _EmptyNotes(error: state.error)
                  : RefreshIndicator(
                      onRefresh: () =>
                          ref.read(notesControllerProvider.notifier).sync(),
                      child: ListView.separated(
                        physics: const AlwaysScrollableScrollPhysics(),
                        padding: const EdgeInsets.fromLTRB(
                          QxSpace.l, QxSpace.s, QxSpace.l, QxSpace.huge * 2),
                        itemCount: notes.length,
                        separatorBuilder: (_, __) =>
                            const SizedBox(height: QxSpace.s),
                        itemBuilder: (context, i) => _NoteRow(note: notes[i]),
                      ),
                    ),
    );
  }
}

/// 未绑定服务器:笔记是服务端数据,没有服务器就没有列表。
/// 空态给一个动作(docs/34 §4.1):去连接页配对。
class _NoServerHint extends StatelessWidget {
  const _NoServerHint();

  @override
  Widget build(BuildContext context) {
    return EmptyHero(
      title: '还没有连接服务器',
      icon: Icons.cloud_off_outlined,
      action: FilledButton.icon(
        onPressed: () => context.go('/'),
        icon: const Icon(Icons.link, size: 18),
        label: const Text('去连接'),
      ),
    );
  }
}

class _EmptyNotes extends ConsumerWidget {
  const _EmptyNotes({this.error});
  final String? error;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    return Column(
      children: [
        if (error != null)
          Padding(
            padding:
                const EdgeInsets.fromLTRB(QxSpace.l, QxSpace.s, QxSpace.l, 0),
            child: InlineNotice(text: error!, isError: true),
          ),
        Expanded(
          child: EmptyHero(
            title: '还没有笔记',
            icon: Icons.sticky_note_2_outlined,
            action: FilledButton.icon(
              onPressed: () async {
                final controller = ref.read(notesControllerProvider.notifier);
                final entry = await controller.createNote();
                if (context.mounted) {
                  await NoteEditorPage.open(context, entry.id);
                }
              },
              icon: const Icon(Icons.add, size: 18),
              label: const Text('新建'),
            ),
          ),
        ),
      ],
    );
  }
}

class _NoteRow extends ConsumerWidget {
  const _NoteRow({required this.note});

  final NoteEntry note;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final qx = context.qx;
    final theme = Theme.of(context);
    final time = DateTime.fromMillisecondsSinceEpoch(
      note.updatedAt > 0 ? note.updatedAt : note.mtimeMs,
    );
    final timeText =
        '${time.month.toString().padLeft(2, '0')}-'
        '${time.day.toString().padLeft(2, '0')} '
        '${time.hour.toString().padLeft(2, '0')}:'
        '${time.minute.toString().padLeft(2, '0')}';

    return Material(
      color: qx.surface,
      borderRadius: QxRadius.cardAll,
      child: InkWell(
        borderRadius: QxRadius.cardAll,
        onTap: () => NoteEditorPage.open(context, note.id),
        onLongPress: () => _confirmDelete(context, ref),
        child: Padding(
          padding: const EdgeInsets.symmetric(
              horizontal: QxSpace.l, vertical: QxSpace.m),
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
                    Text(
                      note.summary,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style:
                          QxType.caption.copyWith(color: qx.textSecondary),
                    ),
                  ],
                ),
              ),
              const SizedBox(width: QxSpace.s),
              Column(
                crossAxisAlignment: CrossAxisAlignment.end,
                children: [
                  Text(timeText,
                      style: QxType.micro
                          .copyWith(color: qx.textTertiary)),
                  if (note.dirty)
                    Padding(
                      padding: const EdgeInsets.only(top: QxSpace.xxs),
                      child: Text('待同步',
                          style: QxType.micro.copyWith(color: qx.waiting)),
                    ),
                ],
              ),
              Icon(Icons.chevron_right,
                  size: 18,
                  color: theme.colorScheme.onSurfaceVariant),
            ],
          ),
        ),
      ),
    );
  }

  Future<void> _confirmDelete(BuildContext context, WidgetRef ref) async {
    final controller = ref.read(notesControllerProvider.notifier);
    final ok = await showConfirmDialog(
      context,
      title: '删除笔记',
      message: '「${note.title.isEmpty ? '未命名' : note.title}」将从服务器删除。',
      confirmLabel: '删除',
      destructive: true,
    );
    if (ok) await controller.deleteNote(note.id);
  }
}
