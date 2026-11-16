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

/// 冲突列表(多处冲突时的入口;单处冲突直接进合并页)。
/// 路由 `/notes/conflicts`（B2：GoRouter 注册，替换 Navigator.push）。
class NoteConflictListPage extends ConsumerWidget {
  const NoteConflictListPage({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    ref.watch(notesControllerProvider);
    final controller = ref.read(notesControllerProvider.notifier);
    final pairs = controller.conflictPairs();
    final qx = context.qx;
    return Scaffold(
      appBar: AppBar(title: const Text('冲突')),
      body: pairs.isEmpty
          ? EmptyHero(
              title: '没有冲突',
              icon: Icons.merge_type,
              action: FilledButton(
                onPressed: () =>
                    context.canPop() ? context.pop() : context.go('/notes'),
                child: const Text('返回笔记'),
              ),
            )
          : ListView.separated(
              padding: const EdgeInsets.all(QxSpace.l),
              itemCount: pairs.length,
              separatorBuilder: (_, __) => const SizedBox(height: QxSpace.s),
              itemBuilder: (context, i) {
                final pair = pairs[i];
                return Material(
                  color: qx.surface,
                  borderRadius: QxRadius.cardAll,
                  child: InkWell(
                    borderRadius: QxRadius.cardAll,
                    onTap: () => context.push(
                        '/notes/conflict/${Uri.encodeComponent(pair.copy.id)}'),
                    child: Padding(
                      padding: const EdgeInsets.all(QxSpace.m),
                      child: Row(
                        children: [
                          Icon(Icons.merge_type, size: 18, color: qx.waiting),
                          const SizedBox(width: QxSpace.m),
                          Expanded(
                            child: Column(
                              crossAxisAlignment: CrossAxisAlignment.start,
                              children: [
                                Text(
                                  pair.baseTitle.isEmpty
                                      ? '未命名'
                                      : pair.baseTitle,
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis,
                                  style: QxType.body
                                      .copyWith(color: qx.textPrimary),
                                ),
                                const SizedBox(height: QxSpace.xxs),
                                Text(
                                  pair.localDeleted
                                      ? '本机删除未生效'
                                      : '两端都有改动',
                                  style: QxType.micro
                                      .copyWith(color: qx.textTertiary),
                                ),
                              ],
                            ),
                          ),
                          Icon(Icons.chevron_right,
                              size: 18, color: qx.textTertiary),
                        ],
                      ),
                    ),
                  ),
                );
              },
            ),
    );
  }
}

/// 冲突合并:本机版 vs 服务器版上下对照,三选一(docs/34 §8.4)。
/// 数据复用既有冲突副本,任何选择都不丢数据(丢弃侧进回收站)。
///
/// 路由 `/notes/conflict/:noteId`（B2）。只带副本 id 进页、页内重建
/// [NoteConflictPair]——路由参数不能塞对象,深链/进程重建后才不丢页。
class NoteConflictMergePage extends ConsumerWidget {
  const NoteConflictMergePage({super.key, required this.noteId});

  final String noteId;

  Future<void> _resolve(
    BuildContext context,
    WidgetRef ref,
    NoteConflictPair pair,
    ConflictResolution resolution,
  ) async {
    final controller = ref.read(notesControllerProvider.notifier);
    await controller.resolveConflict(pair, resolution);
    if (context.mounted) {
      if (context.canPop()) {
        context.pop();
      } else {
        context.go('/notes');
      }
    }
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final qx = context.qx;
    ref.watch(notesControllerProvider);
    final controller = ref.read(notesControllerProvider.notifier);
    NoteConflictPair? found;
    for (final p in controller.conflictPairs()) {
      if (p.copy.id == noteId) {
        found = p;
        break;
      }
    }
    // 冲突已被处理（另一端先解决/副本被清）：给出口,不白屏。
    if (found == null) {
      return Scaffold(
        appBar: AppBar(title: const Text('冲突合并')),
        body: EmptyHero(
          title: '冲突已处理',
          icon: Icons.merge_type,
          action: FilledButton(
            onPressed: () =>
                context.canPop() ? context.pop() : context.go('/notes'),
            child: const Text('返回笔记'),
          ),
        ),
      );
    }
    final pair = found;
    // 副本正文可能被后续同步更新,按 id 取最新。
    final copy = controller.store.entry(pair.copy.id) ?? pair.copy;
    final originalEntry = pair.original == null
        ? null
        : controller.store.entry(pair.original!.id);
    final NoteEntry? original =
        originalEntry != null && !originalEntry.deleted ? originalEntry : null;
    final localOnly = original == null;
    return Scaffold(
      appBar: AppBar(title: const Text('冲突合并')),
      body: Column(
        children: [
          Expanded(
            child: ListView(
              padding: const EdgeInsets.all(QxSpace.l),
              children: [
                Text(
                  pair.localDeleted
                      ? '本机曾删除这条笔记,但服务器版本有更新。'
                      : '两端都修改了这条笔记。',
                  style: QxType.caption.copyWith(color: qx.textSecondary),
                ),
                const SizedBox(height: QxSpace.m),
                _VersionPanel(
                  label: '本机版本',
                  color: qx.waiting,
                  title: copy.title,
                  body: copy.bodyExternal && copy.body.isEmpty
                      ? '(正文较长,尚未拉回)'
                      : copy.body,
                  updatedAt: copy.updatedAt,
                ),
                const SizedBox(height: QxSpace.m),
                _VersionPanel(
                  label: '服务器版本',
                  color: qx.done,
                  title: original?.title ?? '',
                  body: original == null
                      ? '原笔记已不存在'
                      : (original.bodyExternal && original.body.isEmpty
                          ? '(正文较长,尚未拉回)'
                          : original.body),
                  updatedAt: original?.updatedAt,
                ),
              ],
            ),
          ),
          SafeArea(
            top: false,
            child: Padding(
              padding: const EdgeInsets.fromLTRB(
                  QxSpace.l, QxSpace.s, QxSpace.l, QxSpace.m),
              child: localOnly
                  ? SizedBox(
                      width: double.infinity,
                      child: FilledButton(
                        onPressed: () => _resolve(
                            context, ref, pair, ConflictResolution.keepBoth),
                        child: const Text('保留为新笔记'),
                      ),
                    )
                  : Row(
                      children: [
                        Expanded(
                          child: FilledButton(
                            onPressed: () async {
                              final ok = await showConfirmDialog(
                                context,
                                title: pair.localDeleted
                                    ? '确认删除'
                                    : '用本机版覆盖?',
                                message: pair.localDeleted
                                    ? '原笔记与副本都将移入回收站。'
                                    : '原笔记将改为本机版本,副本移入回收站。',
                                confirmLabel: pair.localDeleted ? '删除' : '覆盖',
                                destructive: pair.localDeleted,
                              );
                              if (ok && context.mounted) {
                                await _resolve(context, ref, pair,
                                    ConflictResolution.keepLocal);
                              }
                            },
                            child: Text(
                                pair.localDeleted ? '仍要删除' : '用本机版'),
                          ),
                        ),
                        const SizedBox(width: QxSpace.s),
                        Expanded(
                          child: OutlinedButton(
                            onPressed: () async {
                              final ok = await showConfirmDialog(
                                context,
                                title: pair.localDeleted
                                    ? '保留这条笔记?'
                                    : '丢弃本机修改?',
                                message: '副本将移入回收站,保留服务器版本。',
                                confirmLabel: '保留服务器版',
                              );
                              if (ok && context.mounted) {
                                await _resolve(context, ref, pair,
                                    ConflictResolution.keepServer);
                              }
                            },
                            child: Text(
                                pair.localDeleted ? '保留笔记' : '用服务器版'),
                          ),
                        ),
                        const SizedBox(width: QxSpace.s),
                        Expanded(
                          child: TextButton(
                            onPressed: () => _resolve(
                                context, ref, pair, ConflictResolution.keepBoth),
                            child: const Text('都保留'),
                          ),
                        ),
                      ],
                    ),
            ),
          ),
        ],
      ),
    );
  }
}

class _VersionPanel extends StatelessWidget {
  const _VersionPanel({
    required this.label,
    required this.color,
    required this.title,
    required this.body,
    this.updatedAt,
  });

  final String label;
  final Color color;
  final String title;
  final String body;
  final int? updatedAt;

  @override
  Widget build(BuildContext context) {
    final qx = context.qx;
    return Container(
      width: double.infinity,
      padding: const EdgeInsets.all(QxSpace.m),
      decoration: BoxDecoration(
        color: qx.surface,
        borderRadius: QxRadius.cardAll,
        border: Border.all(color: qx.hairline),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Container(
                width: 8,
                height: 8,
                decoration: BoxDecoration(color: color, shape: BoxShape.circle),
              ),
              const SizedBox(width: QxSpace.s),
              Text(label, style: QxType.badge(color)),
              const Spacer(),
              if (updatedAt != null)
                Text(
                  _time(updatedAt!),
                  style: QxType.micro.copyWith(color: qx.textTertiary),
                ),
            ],
          ),
          if (title.isNotEmpty) ...[
            const SizedBox(height: QxSpace.s),
            Text(
              title,
              style: QxType.body.copyWith(color: qx.textPrimary),
            ),
          ],
          const SizedBox(height: QxSpace.s),
          Text(
            body.isEmpty ? '(空)' : body,
            style: QxType.prose.copyWith(color: qx.textSecondary),
          ),
        ],
      ),
    );
  }

  String _time(int epochMs) {
    final t = DateTime.fromMillisecondsSinceEpoch(epochMs);
    String two(int n) => n.toString().padLeft(2, '0');
    return '${two(t.month)}-${two(t.day)} ${two(t.hour)}:${two(t.minute)}';
  }
}