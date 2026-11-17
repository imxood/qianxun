import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';

import '../../../app/theme/qx_semantic.dart';
import '../../../app/theme/qx_tokens.dart';
import '../../../app/theme/qx_type.dart';
import '../../../data/notes/notes_store.dart';
import '../../../shared/widgets/confirm_dialog.dart';
import '../../../shared/widgets/primitives.dart';
import '../application/folder_tree.dart';
import '../application/notes_controller.dart';
import '../application/share_intake.dart';
import 'note_editor_page.dart';
import 'widgets/folder_tree_sheet.dart';
import 'widgets/sync_status_badge.dart';

/// `/notes` — 笔记列表(全屏导航页,非弹层)。
///
/// 布局定案(讨论轮 + docs/34 §5):搜索置顶(title+tags+body 客户端过滤)、
/// 标签横滑过滤、卡片流(mtime 倒序,本地编辑中的排最前)、FAB 新建。
/// 删除=滑动/长按(二次确认,移入回收站)+多选批量;冲突行带徽标进合并页。
/// 绑定当前激活的服务端连接(未配对服务器时显示引导态)。
class NotesScreen extends ConsumerStatefulWidget {
  const NotesScreen({super.key});

  @override
  ConsumerState<NotesScreen> createState() => _NotesScreenState();
}

class _NotesScreenState extends ConsumerState<NotesScreen> {
  final TextEditingController _search = TextEditingController();
  String _query = '';
  String? _activeTag;
  String? _folderFilter;
  bool _selecting = false;
  final Set<String> _selected = {};

  @override
  void initState() {
    super.initState();
    // B4 契约 6:分享接入。IndexedStack 启动即构建本页,冷启动分享
    // 在这里接;热启动由插件 stream 接管(单例幂等)。
    unawaited(ShareIntake.instance.attach(
      ref.read(notesControllerProvider.notifier),
      onDraft: (id) {
        if (mounted) NoteEditorPage.open(context, id);
      },
    ));
  }

  @override
  void dispose() {
    _search.dispose();
    super.dispose();
  }

  void _exitSelection() {
    setState(() {
      _selecting = false;
      _selected.clear();
    });
  }

  bool _matches(NoteEntry n) {
    if (_folderFilter != null &&
        !folderMatchesPrefix(n.folder, _folderFilter!)) {
      return false;
    }
    if (_activeTag != null && !n.tags.contains(_activeTag)) return false;
    final q = _query.trim().toLowerCase();
    if (q.isEmpty) return true;
    return n.title.toLowerCase().contains(q) ||
        n.body.toLowerCase().contains(q) ||
        n.tags.any((t) => t.toLowerCase().contains(q));
  }

  /// 长按菜单(B4):置顶/移动到文件夹/版本历史/删除。
  Future<void> _noteMenu(BuildContext context, NoteEntry note) async {
    final qx = context.qx;
    final action = await showModalBottomSheet<String>(
      context: context,
      builder: (ctx) => SafeArea(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            ListTile(
              leading: Icon(
                  note.pinned ? Icons.push_pin : Icons.push_pin_outlined),
              title: Text(note.pinned ? '取消置顶' : '置顶'),
              onTap: () => Navigator.pop(ctx, 'pin'),
            ),
            ListTile(
              leading: const Icon(Icons.folder_outlined),
              title: const Text('移动到文件夹'),
              onTap: () => Navigator.pop(ctx, 'move'),
            ),
            ListTile(
              leading: const Icon(Icons.history),
              title: const Text('版本历史'),
              onTap: () => Navigator.pop(ctx, 'versions'),
            ),
            ListTile(
              leading: Icon(Icons.delete_outline, color: qx.failed),
              title: Text('删除', style: TextStyle(color: qx.failed)),
              onTap: () => Navigator.pop(ctx, 'delete'),
            ),
          ],
        ),
      ),
    );
    if (!context.mounted || action == null) return;
    final controller = ref.read(notesControllerProvider.notifier);
    switch (action) {
      case 'pin':
        await controller.setPinned(note.id, !note.pinned);
      case 'move':
        await showFolderTreeSheet(
          context,
          selected: note.folder.isEmpty ? null : note.folder,
          title: '移动到文件夹',
          allLabel: '根目录',
          onPick: (path) => controller.moveNoteToFolder(note.id, path ?? ''),
        );
      case 'versions':
        context.push('/notes/versions/${Uri.encodeComponent(note.id)}');
      case 'delete':
        await _confirmDelete(context, note);
    }
  }

  Future<void> _confirmDelete(BuildContext context, NoteEntry note) async {
    final ok = await showConfirmDialog(
      context,
      title: '删除笔记',
      message: '「${note.title.isEmpty ? '未命名' : note.title}」将移入回收站。',
      confirmLabel: '删除',
      destructive: true,
    );
    if (ok) {
      await ref.read(notesControllerProvider.notifier).deleteNote(note.id);
    }
  }

  Future<void> _deleteSelected(Set<String> selected) async {
    final ok = await showConfirmDialog(
      context,
      title: '删除笔记',
      message: '将 ${selected.length} 条笔记移入回收站。',
      confirmLabel: '删除',
      destructive: true,
    );
    if (!ok) return;
    final controller = ref.read(notesControllerProvider.notifier);
    for (final id in selected) {
      await controller.deleteNote(id);
    }
    if (mounted) _exitSelection();
  }

  @override
  Widget build(BuildContext context) {
    final notes = ref.watch(visibleNotesProvider);
    final state = ref.watch(notesControllerProvider);
    final controller = ref.read(notesControllerProvider.notifier);
    final hasServer = state.boundServer;
    final qx = context.qx;

    final pairs = controller.conflictPairs();
    final conflictById = <String, NoteConflictPair>{};
    for (final p in pairs) {
      conflictById[p.copy.id] = p;
      if (p.original != null) conflictById[p.original!.id] = p;
    }
    final allTags = <String>{
      for (final n in notes)
        for (final t in n.tags)
          if (!t.startsWith('dev:')) t,
    }.toList()
      ..sort();
    final filtered = notes.where(_matches).toList();
    final idSet = notes.map((n) => n.id).toSet();
    final selected = _selected.where(idSet.contains).toSet();

    return Scaffold(
      backgroundColor: qx.canvas,
      appBar: AppBar(
        title: Text(_selecting ? '已选 ${selected.length} 项' : '笔记'),
        leading: _selecting
            ? IconButton(
                tooltip: '取消选择',
                icon: const Icon(Icons.close),
                onPressed: _exitSelection,
              )
            : null,
        actions: [
          if (_selecting)
            IconButton(
              tooltip: '删除',
              icon: const Icon(Icons.delete_outline),
              onPressed: selected.isEmpty
                  ? null
                  : () => _deleteSelected(selected),
            )
          else ...[
            Padding(
              padding: const EdgeInsets.only(right: QxSpace.s),
              child: Center(
                child: SyncStatusBadge.dense(
                  conflict: pairs.isEmpty ? null : pairs.first,
                ),
              ),
            ),
            IconButton(
              tooltip: '文件夹',
              icon: Icon(Icons.folder_outlined,
                  color: _folderFilter != null ? qx.accent : null),
              onPressed: () => showFolderTreeSheet(
                context,
                selected: _folderFilter,
                onPick: (path) => setState(() => _folderFilter = path),
                onRenamed: (from, to) => setState(() {
                  if (_folderFilter != null) {
                    final moved =
                        remapFolderPrefix(_folderFilter!, from, to);
                    _folderFilter = moved.isEmpty ? null : moved;
                  }
                }),
              ),
            ),
            IconButton(
              tooltip: '立即同步',
              icon: const Icon(Icons.sync),
              onPressed: () => controller.sync(),
            ),
            if (notes.isNotEmpty)
              IconButton(
                tooltip: '选择',
                icon: const Icon(Icons.checklist),
                onPressed: () => setState(() => _selecting = true),
              ),
            IconButton(
              tooltip: '回收站',
              icon: const Icon(Icons.delete_outline),
              onPressed: () => context.push('/notes/trash'),
            ),
          ],
        ],
      ),
      floatingActionButton: hasServer && !_selecting
          ? FloatingActionButton(
              onPressed: () async {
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
              : Column(
                  children: [
                    Padding(
                      padding: const EdgeInsets.fromLTRB(
                          QxSpace.l, QxSpace.s, QxSpace.l, 0),
                      child: TextField(
                        controller: _search,
                        onChanged: (v) => setState(() => _query = v),
                        style: QxType.body.copyWith(color: qx.textPrimary),
                        decoration: InputDecoration(
                          hintText: '搜索笔记',
                          hintStyle:
                              QxType.body.copyWith(color: qx.textTertiary),
                          prefixIcon:
                              Icon(Icons.search, size: 20, color: qx.textTertiary),
                          suffixIcon: _query.isEmpty
                              ? null
                              : IconButton(
                                  tooltip: '清除',
                                  icon: const Icon(Icons.close, size: 18),
                                  onPressed: () {
                                    _search.clear();
                                    setState(() => _query = '');
                                  },
                                ),
                          isDense: true,
                          filled: true,
                          fillColor: qx.surfaceSunken,
                          contentPadding:
                              const EdgeInsets.symmetric(vertical: QxSpace.s),
                          border: const OutlineInputBorder(
                            borderRadius: QxRadius.controlAll,
                            borderSide: BorderSide.none,
                          ),
                        ),
                      ),
                    ),
                    if (_folderFilter != null)
                      Padding(
                        padding: const EdgeInsets.fromLTRB(
                            QxSpace.l, QxSpace.s, QxSpace.l, 0),
                        child: Align(
                          alignment: Alignment.centerLeft,
                          child: InputChip(
                            avatar: Icon(Icons.folder_outlined,
                                size: 16, color: qx.accent),
                            label: Text(_folderFilter!,
                                style: QxType.caption
                                    .copyWith(color: qx.textPrimary)),
                            onDeleted: () =>
                                setState(() => _folderFilter = null),
                          ),
                        ),
                      ),
                    if (allTags.isNotEmpty)
                      SizedBox(
                        height: 44,
                        child: ListView(
                          scrollDirection: Axis.horizontal,
                          padding: const EdgeInsets.symmetric(
                              horizontal: QxSpace.l, vertical: QxSpace.s),
                          children: [
                            for (final t in allTags)
                              Padding(
                                padding:
                                    const EdgeInsets.only(right: QxSpace.s),
                                child: FilterChip(
                                  label: Text(t,
                                      style: QxType.caption.copyWith(
                                          color: qx.textPrimary)),
                                  selected: _activeTag == t,
                                  onSelected: (on) => setState(
                                      () => _activeTag = on ? t : null),
                                ),
                              ),
                          ],
                        ),
                      ),
                    if (pairs.isNotEmpty && !_selecting)
                      Padding(
                        padding: const EdgeInsets.fromLTRB(
                            QxSpace.l, QxSpace.s, QxSpace.l, 0),
                        child: Material(
                          color: qx.waiting.withValues(alpha: 0.12),
                          borderRadius: QxRadius.controlAll,
                          child: InkWell(
                            borderRadius: QxRadius.controlAll,
                            onTap: () => context.push(pairs.length == 1
                                ? '/notes/conflict/${Uri.encodeComponent(pairs.first.copy.id)}'
                                : '/notes/conflicts'),
                            child: Padding(
                              padding: const EdgeInsets.symmetric(
                                  horizontal: QxSpace.m, vertical: QxSpace.s),
                              child: Row(
                                children: [
                                  Icon(Icons.merge_type,
                                      size: 16, color: qx.waiting),
                                  const SizedBox(width: QxSpace.s),
                                  Expanded(
                                    child: Text(
                                      '有 ${pairs.length} 处冲突',
                                      style: QxType.caption
                                          .copyWith(color: qx.textPrimary),
                                    ),
                                  ),
                                  Text('处理',
                                      style: QxType.caption
                                          .copyWith(color: qx.waiting)),
                                ],
                              ),
                            ),
                          ),
                        ),
                      ),
                    if (state.error != null)
                      Padding(
                        padding: const EdgeInsets.fromLTRB(
                            QxSpace.l, QxSpace.s, QxSpace.l, 0),
                        child: InlineNotice(text: state.error!, isError: true),
                      ),
                    Expanded(
                      child: notes.isEmpty
                          ? const _EmptyNotes()
                          : filtered.isEmpty
                              ? EmptyHero(
                                  title: '没有匹配的笔记',
                                  icon: Icons.search_off,
                                  action: FilledButton(
                                    onPressed: () {
                                      _search.clear();
                                      setState(() {
                                        _query = '';
                                        _activeTag = null;
                                        _folderFilter = null;
                                      });
                                    },
                                    child: const Text('清除筛选'),
                                  ),
                                )
                              : RefreshIndicator(
                                  onRefresh: () => controller.sync(),
                                  child: ListView.separated(
                                    physics:
                                        const AlwaysScrollableScrollPhysics(),
                                    padding: const EdgeInsets.fromLTRB(
                                        QxSpace.l,
                                        QxSpace.s,
                                        QxSpace.l,
                                        QxSpace.huge * 2),
                                    itemCount: filtered.length,
                                    separatorBuilder: (_, __) =>
                                        const SizedBox(height: QxSpace.s),
                                    itemBuilder: (context, i) {
                                      final note = filtered[i];
                                      final row = _NoteRow(
                                        note: note,
                                        conflict: conflictById[note.id],
                                        selecting: _selecting,
                                        selected: selected.contains(note.id),
                                        onTap: _selecting
                                            ? () => setState(() {
                                                  if (_selected
                                                      .contains(note.id)) {
                                                    _selected.remove(note.id);
                                                  } else {
                                                    _selected.add(note.id);
                                                  }
                                                })
                                            : null,
                                        onLongPress: _selecting
                                            ? null
                                            : () => _noteMenu(context, note),
                                      );
                                      if (_selecting) return row;
                                      return Dismissible(
                                        key: ValueKey('note-${note.id}'),
                                        direction:
                                            DismissDirection.endToStart,
                                        background: Container(
                                          alignment: Alignment.centerRight,
                                          padding: const EdgeInsets.only(
                                              right: QxSpace.l),
                                          decoration: BoxDecoration(
                                            color: qx.failed
                                                .withValues(alpha: 0.15),
                                            borderRadius: QxRadius.cardAll,
                                          ),
                                          child: Icon(Icons.delete_outline,
                                              color: qx.failed),
                                        ),
                                        confirmDismiss: (_) async {
                                          final ok =
                                              await showConfirmDialog(
                                            context,
                                            title: '删除笔记',
                                            message:
                                                '「${note.title.isEmpty ? '未命名' : note.title}」将移入回收站。',
                                            confirmLabel: '删除',
                                            destructive: true,
                                          );
                                          return ok;
                                        },
                                        onDismissed: (_) => ref
                                            .read(notesControllerProvider
                                                .notifier)
                                            .deleteNote(note.id),
                                        child: row,
                                      );
                                    },
                                  ),
                                ),
                    ),
                  ],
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
  const _EmptyNotes();

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    return EmptyHero(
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
        label: const Text('新建笔记'),
      ),
    );
  }
}

class _NoteRow extends StatelessWidget {
  const _NoteRow({
    required this.note,
    this.conflict,
    this.selecting = false,
    this.selected = false,
    this.onTap,
    this.onLongPress,
  });

  final NoteEntry note;
  final NoteConflictPair? conflict;
  final bool selecting;
  final bool selected;

  /// 多选模式的行点击(切换选中);null=默认打开编辑页。
  final VoidCallback? onTap;
  final VoidCallback? onLongPress;

  @override
  Widget build(BuildContext context) {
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
        onTap: onTap ?? () => NoteEditorPage.open(context, note.id),
        onLongPress: onLongPress,
        child: Padding(
          padding: const EdgeInsets.symmetric(
              horizontal: QxSpace.l, vertical: QxSpace.m),
          child: Row(
            children: [
              if (selecting) ...[
                Icon(
                  selected
                      ? Icons.check_circle
                      : Icons.radio_button_unchecked,
                  size: 20,
                  color: selected ? qx.accent : qx.textTertiary,
                ),
                const SizedBox(width: QxSpace.m),
              ],
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Row(
                      children: [
                        if (note.pinned)
                          Padding(
                            padding:
                                const EdgeInsets.only(right: QxSpace.xxs),
                            child: Icon(Icons.push_pin,
                                size: 14, color: qx.accent),
                          ),
                        Expanded(
                          child: Text(
                            note.title.isEmpty ? '未命名' : note.title,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style:
                                QxType.body.copyWith(color: qx.textPrimary),
                          ),
                        ),
                      ],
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
                  if (conflict != null)
                    Padding(
                      padding: const EdgeInsets.only(top: QxSpace.xxs),
                      child: InkWell(
                        onTap: () => context.push(
                            '/notes/conflict/${Uri.encodeComponent(conflict!.copy.id)}'),
                        child: Text('冲突',
                            style: QxType.micro.copyWith(color: qx.failed)),
                      ),
                    ),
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
}