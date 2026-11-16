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
import 'note_conflict_page.dart';
import 'note_editor_page.dart';
import 'note_trash_page.dart';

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
  bool _selecting = false;
  final Set<String> _selected = {};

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
    if (_activeTag != null && !n.tags.contains(_activeTag)) return false;
    final q = _query.trim().toLowerCase();
    if (q.isEmpty) return true;
    return n.title.toLowerCase().contains(q) ||
        n.body.toLowerCase().contains(q) ||
        n.tags.any((t) => t.toLowerCase().contains(q));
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
              onPressed: () => NoteTrashPage.open(context),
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
                            onTap: () => pairs.length == 1
                                ? NoteConflictMergePage.open(
                                    context, pairs.first)
                                : NoteConflictListPage.open(context),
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
                                            : () =>
                                                _confirmDelete(context, note),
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
                  if (conflict != null)
                    Padding(
                      padding: const EdgeInsets.only(top: QxSpace.xxs),
                      child: InkWell(
                        onTap: () =>
                            NoteConflictMergePage.open(context, conflict!),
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