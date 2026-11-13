import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';

import '../../../app/theme/qx_semantic.dart';
import '../../../app/theme/qx_tokens.dart';
import '../../../app/theme/qx_type.dart';
import '../../../data/notes/notes_store.dart';
import '../../server/application/server_fleet_controller.dart'
    show fleetConnectionsProvider;
import '../application/notes_controller.dart';

/// 笔记编辑页(全屏)。
///
/// 自动保存节奏(讨论轮定案):
/// - 停止输入 1.5s → flushIdle(防抖推送);
/// - 输入持续不断时,最长 3s 兜底推一次;
/// - 切出(返回键/跳走)→ 兜底 sync,断网时留在 outbox。
class NoteEditorPage extends ConsumerStatefulWidget {
  const NoteEditorPage({super.key, required this.noteId});

  final String noteId;

  /// 路由辅助:`/notes/edit/:noteId`(嵌套在 /notes 下,返回键弹回列表)。
  static Future<void> open(BuildContext context, String id) =>
      context.push('/notes/edit/$id');

  @override
  ConsumerState<NoteEditorPage> createState() => _NoteEditorPageState();
}

class _NoteEditorPageState extends ConsumerState<NoteEditorPage> {
  late TextEditingController _title;
  late TextEditingController _body;
  Timer? _idle;
  Timer? _max;
  bool _loaded = false;
  bool _deleted = false;

  @override
  void initState() {
    super.initState();
    final entry = ref.read(notesControllerProvider.notifier).store.entry(widget.noteId);
    _title = TextEditingController(text: entry?.title ?? '');
    _body = TextEditingController(text: entry?.body ?? '');
    _loaded = entry != null;
  }

  @override
  void dispose() {
    // 兜底 flush:控制器在,直接同步一次(离线则留 outbox)。
    _idle?.cancel();
    _max?.cancel();
    if (_loaded && !_deleted) {
      final controller = ref.read(notesControllerProvider.notifier);
      controller.flushIdle();
    }
    _title.dispose();
    _body.dispose();
    super.dispose();
  }

  void _onChanged() {
    if (!_loaded) return;
    _idle?.cancel();
    _max?.cancel();
    _idle = Timer(const Duration(milliseconds: 1500), () => _flush());
    _max = Timer(const Duration(seconds: 3), () => _flush());
  }

  Future<void> _flush() async {
    _idle?.cancel();
    _max?.cancel();
    final controller = ref.read(notesControllerProvider.notifier);
    await controller.editNote(
      widget.noteId,
      title: _title.text,
      body: _body.text,
    );
    await controller.flushIdle();
  }

  @override
  Widget build(BuildContext context) {
    final qx = context.qx;
    final notes = ref.watch(visibleNotesProvider);
    NoteEntry? entry;
    for (final n in notes) {
      if (n.id == widget.noteId) {
        entry = n;
        break;
      }
    }
    if (_deleted || entry == null) {
      // 已被删(本地/远端墓碑):直接回列表。
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (context.mounted && Navigator.of(context).canPop()) {
          Navigator.of(context).pop();
        }
      });
      return const Scaffold(body: SizedBox.shrink());
    }

    return PopScope(
      // 返回键也走兜底 flush(dispose 里同样有,双保险但幂等)。
      onPopInvokedWithResult: (didPop, _) {
        if (didPop) _flush();
      },
      child: Scaffold(
        backgroundColor: qx.canvas,
        appBar: AppBar(
          title: Text(entry.dirty ? '编辑(待同步)' : '编辑'),
          actions: [
            _DeviceTagButton(note: entry),
            IconButton(
              tooltip: '删除',
              icon: const Icon(Icons.delete_outline),
              onPressed: () => _delete(context),
            ),
          ],
        ),
        body: Padding(
          padding: const EdgeInsets.fromLTRB(QxSpace.l, QxSpace.m, QxSpace.l, QxSpace.l),
          child: Column(
            children: [
              TextField(
                controller: _title,
                onChanged: (_) => _onChanged(),
                style: QxType.title.copyWith(color: qx.textPrimary),
                decoration: InputDecoration(
                  hintText: '标题',
                  hintStyle: QxType.title.copyWith(color: qx.textTertiary),
                  border: InputBorder.none,
                ),
              ),
              Divider(height: 1, color: qx.hairline),
              const SizedBox(height: QxSpace.s),
              Expanded(
                child: TextField(
                  controller: _body,
                  onChanged: (_) => _onChanged(),
                  expands: true,
                  maxLines: null,
                  minLines: null,
                  textAlignVertical: TextAlignVertical.top,
                  style: QxType.prose.copyWith(color: qx.textPrimary),
                  decoration: InputDecoration(
                    hintText: '写点什么…',
                    hintStyle: QxType.prose.copyWith(color: qx.textTertiary),
                    border: InputBorder.none,
                  ),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }

  Future<void> _delete(BuildContext context) async {
    final ok = await showDialog<bool>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        title: const Text('删除笔记'),
        content: const Text('将从服务器删除这条笔记。'),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(dialogContext, false),
            child: const Text('取消'),
          ),
          TextButton(
            onPressed: () => Navigator.pop(dialogContext, true),
            child: const Text('删除'),
          ),
        ],
      ),
    );
    if (ok != true) return;
    _deleted = true;
    await ref.read(notesControllerProvider.notifier).deleteNote(widget.noteId);
    if (context.mounted && Navigator.of(context).canPop()) {
      Navigator.of(context).pop();
    }
  }
}

/// 绑定设备选择(约定 tag `dev:<deviceId>`)。
///
/// 数据源=服务端 fleet(fleetConnectionsProvider):选中的设备作为
/// 笔记的一个 tag 存进服务端,PC 端可读同一约定。
class _DeviceTagButton extends ConsumerWidget {
  const _DeviceTagButton({required this.note});

  final NoteEntry note;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final devices = ref.watch(fleetConnectionsProvider);
    final qx = context.qx;
    final bound = note.deviceTag;
    String? label;
    if (bound != null) {
      final wanted = bound.substring(4);
      for (final d in devices) {
        if (d.id == wanted) {
          label = d.name;
          break;
        }
      }
    }

    return IconButton(
      tooltip: '绑定设备',
      icon: Icon(
        bound == null ? Icons.link : Icons.link,
        color: bound == null ? null : qx.done,
      ),
      onPressed: () async {
        final controller = ref.read(notesControllerProvider.notifier);
        final picked = await showModalBottomSheet<String>(
          context: context,
          builder: (sheetContext) => SafeArea(
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                ListTile(
                  title: const Text('不绑定设备'),
                  onTap: () => Navigator.pop(sheetContext, ''),
                ),
                for (final d in devices)
                  ListTile(
                    leading: const Icon(Icons.computer),
                    title: Text(d.name),
                    onTap: () => Navigator.pop(sheetContext, d.id),
                  ),
              ],
            ),
          ),
        );
        if (picked == null) return; // 取消
        await controller.setDeviceTag(note.id, picked.isEmpty ? null : picked);
        if (context.mounted) {
          ScaffoldMessenger.of(context).showSnackBar(SnackBar(
            content: Text(picked.isEmpty
                ? '已取消绑定'
                : '已绑定到「${label ?? picked}」'),
          ));
        }
      },
    );
  }
}
