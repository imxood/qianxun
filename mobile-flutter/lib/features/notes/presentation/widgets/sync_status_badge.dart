import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../../../app/theme/qx_semantic.dart';
import '../../../../app/theme/qx_tokens.dart';
import '../../../../app/theme/qx_type.dart';
import '../../../../data/notes/notes_store.dart';
import '../../application/notes_controller.dart';

/// 同步状态徽标(B4 契约 7,列表/编辑/版本页共用)。
///
/// 文案恒定四态:已保存/待同步/同步中/冲突(docs/34 §1.5、AGENTS.md §7)。
/// - [SyncStatusBadge.bar]:全宽状态条(编辑器/版本页),冲突带「处理」动作。
/// - [SyncStatusBadge.dense]:紧凑行内形态(列表 AppBar 等)。
///
/// [entry] 为 null 时按聚合口径:冲突 > 同步中 > 已保存(列表级)。
class SyncStatusBadge extends ConsumerWidget {
  const SyncStatusBadge.bar({
    super.key,
    required this.entry,
    this.conflict,
    this.onConflictAction,
  }) : _dense = false;

  const SyncStatusBadge.dense({
    super.key,
    this.entry,
    this.conflict,
  })  : _dense = true,
        onConflictAction = null;

  final NoteEntry? entry;
  final NoteConflictPair? conflict;
  final VoidCallback? onConflictAction;
  final bool _dense;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final qx = context.qx;
    final syncing = ref.watch(notesControllerProvider).syncing;
    final (String label, Color color, IconData icon) status;
    if (conflict != null) {
      status = ('冲突', qx.waiting, Icons.merge_type);
    } else if (entry?.dirty == true) {
      status = ('待同步', qx.waiting, Icons.cloud_upload_outlined);
    } else if (syncing) {
      status = ('同步中', qx.running, Icons.sync);
    } else {
      status = ('已保存', qx.done, Icons.check_circle_outline);
    }

    final row = Row(
      mainAxisSize: _dense ? MainAxisSize.min : MainAxisSize.max,
      children: [
        Icon(status.$3, size: 14, color: status.$2),
        const SizedBox(width: QxSpace.xs),
        Text(status.$1, style: QxType.micro.copyWith(color: status.$2)),
        if (!_dense) ...[
          const Spacer(),
          if (onConflictAction != null)
            TextButton(
              onPressed: onConflictAction,
              style: TextButton.styleFrom(
                visualDensity: VisualDensity.compact,
                tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                minimumSize: Size.zero,
                padding:
                    const EdgeInsets.symmetric(horizontal: QxSpace.s),
              ),
              child: const Text('处理'),
            ),
        ],
      ],
    );
    if (_dense) return row;
    return Container(
      width: double.infinity,
      padding: const EdgeInsets.symmetric(
          horizontal: QxSpace.l, vertical: QxSpace.xs),
      decoration: BoxDecoration(
        color: qx.surface,
        border: Border(bottom: BorderSide(color: qx.hairline)),
      ),
      child: row,
    );
  }
}
