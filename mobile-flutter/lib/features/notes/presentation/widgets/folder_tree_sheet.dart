import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../../../app/theme/qx_semantic.dart';
import '../../../../app/theme/qx_tokens.dart';
import '../../../../app/theme/qx_type.dart';
import '../../application/folder_tree.dart';
import '../../application/notes_controller.dart';

/// 底部 sheet 文件夹树(B4 契约 5)。
///
/// 两种用途共用:列表过滤([allLabel]='全部笔记')与移动目标选择
/// ('根目录')。树由 folder 聚合(纯函数),支持新建/重命名。
/// [onPick] 收到 null=根/全部;[onRenamed] 供调用方同步更新当前过滤路径。
Future<void> showFolderTreeSheet(
  BuildContext context, {
  required String? selected,
  required ValueChanged<String?> onPick,
  String title = '文件夹',
  String allLabel = '全部笔记',
  void Function(String from, String to)? onRenamed,
}) {
  return showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    backgroundColor: Colors.transparent,
    builder: (_) => _FolderTreeSheet(
      selected: selected,
      onPick: onPick,
      title: title,
      allLabel: allLabel,
      onRenamed: onRenamed,
    ),
  );
}

class _FolderTreeSheet extends ConsumerStatefulWidget {
  const _FolderTreeSheet({
    required this.selected,
    required this.onPick,
    required this.title,
    required this.allLabel,
    this.onRenamed,
  });

  final String? selected;
  final ValueChanged<String?> onPick;
  final String title;
  final String allLabel;
  final void Function(String from, String to)? onRenamed;

  @override
  ConsumerState<_FolderTreeSheet> createState() => _FolderTreeSheetState();
}

class _FolderTreeSheetState extends ConsumerState<_FolderTreeSheet> {
  void _pick(String? path) {
    Navigator.pop(context);
    widget.onPick(path);
  }

  Future<void> _newFolder() async {
    final name = await _nameDialog(title: '新建文件夹', initial: '');
    if (name == null || !mounted) return;
    await ref.read(notesControllerProvider.notifier).createFolder(name);
    if (mounted) setState(() {});
  }

  Future<void> _rename(FolderNode node) async {
    final name = await _nameDialog(title: '重命名文件夹', initial: node.name);
    if (name == null || !mounted) return;
    final idx = node.path.lastIndexOf('/');
    final parent = idx < 0 ? '' : node.path.substring(0, idx);
    final to = parent.isEmpty ? name : '$parent/$name';
    final ok = await ref
        .read(notesControllerProvider.notifier)
        .renameFolder(node.path, to);
    if (!mounted) return;
    if (ok) {
      widget.onRenamed?.call(node.path, to);
      setState(() {});
    }
  }

  /// 名称输入弹窗;返回 null=取消。
  Future<String?> _nameDialog({
    required String title,
    required String initial,
  }) async {
    final controller = TextEditingController(text: initial);
    final result = await showDialog<String>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text(title),
        content: TextField(
          controller: controller,
          autofocus: true,
          decoration: const InputDecoration(hintText: '名称'),
          onSubmitted: (v) => Navigator.pop(ctx, v),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(ctx),
            child: const Text('取消'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(ctx, controller.text),
            child: const Text('确定'),
          ),
        ],
      ),
    );
    controller.dispose();
    return result;
  }

  @override
  Widget build(BuildContext context) {
    final qx = context.qx;
    // 订阅控制器:新建/重命名后状态变化驱动重建。
    ref.watch(notesControllerProvider);
    final store = ref.read(notesStoreProvider);
    final paths = <String>{
      ...store.folders,
      for (final n in store.notes.values)
        if (!n.deleted && n.folder.isNotEmpty) n.folder,
    };
    final tree = buildFolderTree(paths);
    final counts = folderCounts(store.notes.values);
    final total =
        store.notes.values.where((n) => !n.deleted).length;

    Widget row({
      required String label,
      required bool selected,
      required int depth,
      required int count,
      required VoidCallback onTap,
      FolderNode? node,
    }) {
      return InkWell(
        onTap: onTap,
        child: Padding(
          padding: EdgeInsets.fromLTRB(
              QxSpace.l + depth * QxSpace.l, QxSpace.s, QxSpace.s, QxSpace.s),
          child: Row(
            children: [
              Icon(
                depth == 0 && node == null
                    ? Icons.notes_outlined
                    : Icons.folder_outlined,
                size: 18,
                color: selected ? qx.accent : qx.textSecondary,
              ),
              const SizedBox(width: QxSpace.s),
              Expanded(
                child: Text(
                  label,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: QxType.body.copyWith(
                      color: selected ? qx.accent : qx.textPrimary),
                ),
              ),
              Text('$count',
                  style: QxType.micro.copyWith(color: qx.textTertiary)),
              if (node != null)
                IconButton(
                  tooltip: '重命名',
                  icon: Icon(Icons.edit_outlined,
                      size: 16, color: qx.textTertiary),
                  visualDensity: VisualDensity.compact,
                  onPressed: () => _rename(node),
                ),
            ],
          ),
        ),
      );
    }

    final rows = <Widget>[
      row(
        label: widget.allLabel,
        selected: widget.selected == null,
        depth: 0,
        count: total,
        onTap: () => _pick(null),
      ),
    ];
    void walk(List<FolderNode> nodes, int depth) {
      for (final node in nodes) {
        rows.add(row(
          label: node.name,
          selected: widget.selected == node.path,
          depth: depth,
          count: counts[node.path] ?? 0,
          onTap: () => _pick(node.path),
          node: node,
        ));
        walk(node.children, depth + 1);
      }
    }

    walk(tree, 1);

    return Container(
      constraints: BoxConstraints(
          maxHeight: MediaQuery.sizeOf(context).height * 0.7),
      decoration: BoxDecoration(
        color: qx.surface,
        borderRadius: const BorderRadius.vertical(top: Radius.circular(16)),
      ),
      child: SafeArea(
        top: false,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            Padding(
              padding: const EdgeInsets.fromLTRB(
                  QxSpace.l, QxSpace.m, QxSpace.s, 0),
              child: Row(
                children: [
                  Text(widget.title,
                      style: QxType.title.copyWith(color: qx.textPrimary)),
                  const Spacer(),
                  TextButton.icon(
                    onPressed: _newFolder,
                    icon: const Icon(Icons.create_new_folder_outlined,
                        size: 18),
                    label: const Text('新建'),
                  ),
                ],
              ),
            ),
            Flexible(
              child: ListView(
                shrinkWrap: true,
                padding: const EdgeInsets.only(bottom: QxSpace.s),
                children: [
                  ...rows,
                  if (tree.isEmpty)
                    Padding(
                      padding: const EdgeInsets.all(QxSpace.l),
                      child: Text('还没有文件夹',
                          style: QxType.caption
                              .copyWith(color: qx.textTertiary)),
                    ),
                ],
              ),
            ),
          ],
        ),
      ),
    );
  }
}
