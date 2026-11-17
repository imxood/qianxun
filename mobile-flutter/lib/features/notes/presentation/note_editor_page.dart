import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:image_picker/image_picker.dart';

import '../../../app/theme/qx_semantic.dart';
import '../../../app/theme/qx_tokens.dart';
import '../../../app/theme/qx_type.dart';
import '../../../data/notes/notes_store.dart';
import '../../../shared/widgets/confirm_dialog.dart';
import '../../server/application/server_fleet_controller.dart'
    show fleetConnectionsProvider;
import '../application/markdown_format.dart';
import '../application/notes_controller.dart';
import 'widgets/note_markdown_preview.dart';
import 'widgets/sync_status_badge.dart';

/// 笔记编辑页(全屏):markdown 源码编辑,手机默认键盘(不接管/不自绘)。
///
/// 自动保存节奏(讨论轮定案):
/// - 停止输入 1.5s → flushIdle(防抖推送);
/// - 输入持续不断时,最长 3s 兜底推一次;
/// - 切出(返回键/跳走)→ 兜底 sync,断网时留在 outbox。
///
/// 保存状态用独立状态条(已保存/待同步/同步中/冲突),不寄生 AppBar 标题。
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
  final FocusNode _bodyFocus = FocusNode();
  Timer? _idle;
  Timer? _max;
  bool _loaded = false;
  bool _deleted = false;
  bool _preview = false;
  // autofocus 目标在装载时定一次(新笔记聚焦标题,已有笔记聚焦正文),
  // 之后不随 entry.title 变化重算——否则首次 flush 后焦点会跳走。
  bool _autofocus = true;
  bool _focusTitle = false;
  // initState 捕获控制器引用:dispose 里不能用 ref——整树卸载时
  // ProviderScope 先于本页销毁,ref 已失效(riverpod 限制)。
  late final NotesController _controller;

  @override
  void initState() {
    super.initState();
    _controller = ref.read(notesControllerProvider.notifier);
    final entry = _controller.store.entry(widget.noteId);
    _title = TextEditingController(text: entry?.title ?? '');
    _body = TextEditingController(text: entry?.body ?? '');
    _loaded = entry != null;
    _focusTitle = entry != null && entry.title.isEmpty;
  }

  @override
  void dispose() {
    // 兜底 flush:控制器在,直接同步一次(离线则留 outbox)。
    _idle?.cancel();
    _max?.cancel();
    if (_loaded && !_deleted) {
      _controller.flushIdle();
    }
    _title.dispose();
    _body.dispose();
    _bodyFocus.dispose();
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

  /// B4 契约 2:图片按钮 → 相册/相机 → blob 上传 → 正文插 qx-blob 引用。
  Future<void> _insertImage() async {
    final source = await showModalBottomSheet<ImageSource>(
      context: context,
      builder: (ctx) => SafeArea(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            ListTile(
              leading: const Icon(Icons.photo_library_outlined),
              title: const Text('相册'),
              onTap: () => Navigator.pop(ctx, ImageSource.gallery),
            ),
            ListTile(
              leading: const Icon(Icons.photo_camera_outlined),
              title: const Text('相机'),
              onTap: () => Navigator.pop(ctx, ImageSource.camera),
            ),
          ],
        ),
      ),
    );
    if (source == null || !mounted) return;
    try {
      final picked = await ImagePicker()
          .pickImage(source: source, maxWidth: 2560, imageQuality: 90);
      if (picked == null || !mounted) return;
      final bytes = await picked.readAsBytes();
      if (!mounted) return;
      final sha = await _controller.uploadImage(bytes);
      if (!mounted) return;
      if (sha == null) {
        final message =
            ref.read(notesControllerProvider).error ?? '图片上传失败';
        ScaffoldMessenger.of(context)
            .showSnackBar(SnackBar(content: Text(message)));
        return;
      }
      setState(() {
        _body.value = MarkdownFormat.image(_body.value, sha);
      });
      _onChanged();
      _bodyFocus.requestFocus();
    } catch (_) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(content: Text('图片读取失败')),
      );
    }
  }

  @override
  Widget build(BuildContext context) {
    final qx = context.qx;
    ref.watch(notesControllerProvider);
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
      // entry 只是还没装载好(冷启动深链)时先转圈等待;没有列表可回
      // (canPop=false,深链直达)就留在本页,等下面的补装载接管。
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (context.mounted && Navigator.of(context).canPop()) {
          Navigator.of(context).pop();
        }
      });
      return Scaffold(
        body: _deleted
            ? const SizedBox.shrink()
            : const Center(child: CircularProgressIndicator()),
      );
    }

    if (!_loaded) {
      // initState 时 entry 未就绪(冷启动深链):现在出现了,补装载。
      // 此前输入会被 _onChanged 静默丢弃——这里把已输入的内容保留并
      // 触发补保存;没输入过则装入现有内容。
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted || _loaded || _deleted) return;
        final current = ref
            .read(notesControllerProvider.notifier)
            .store
            .entry(widget.noteId);
        if (current == null || current.deleted) return;
        final typed = _title.text.isNotEmpty || _body.text.isNotEmpty;
        if (!typed) {
          _title.text = current.title;
          _body.text = current.body;
          _focusTitle = current.title.isEmpty;
        } else {
          // 已在输入:不抢焦点。
          _autofocus = false;
        }
        _loaded = true;
        if (typed) _onChanged();
        if (mounted) setState(() {}); // 应用 autofocus
      });
    }

    // 本笔记是否身处冲突对(副本或原条目)。
    NoteConflictPair? conflict;
    for (final p in _controller.conflictPairs()) {
      if (p.copy.id == widget.noteId || p.original?.id == widget.noteId) {
        conflict = p;
        break;
      }
    }

    return PopScope(
      // 返回键也走兜底 flush(dispose 里同样有,双保险但幂等)。
      onPopInvokedWithResult: (didPop, _) {
        if (didPop) _flush();
      },
      child: Scaffold(
        backgroundColor: qx.canvas,
        appBar: AppBar(
          title: const Text('编辑'),
          actions: [
            IconButton(
              tooltip: _preview ? '编辑' : '预览',
              icon: Icon(_preview
                  ? Icons.edit_outlined
                  : Icons.visibility_outlined),
              onPressed: () => setState(() => _preview = !_preview),
            ),
            IconButton(
              tooltip: '标签',
              icon: const Icon(Icons.label_outline),
              onPressed: () => _editTags(context, entry!),
            ),
            _DeviceTagButton(note: entry),
            IconButton(
              tooltip: '版本历史',
              icon: const Icon(Icons.history),
              onPressed: () => context.push(
                  '/notes/versions/${Uri.encodeComponent(widget.noteId)}'),
            ),
            IconButton(
              tooltip: '删除',
              icon: const Icon(Icons.delete_outline),
              onPressed: () => _delete(context),
            ),
          ],
        ),
        body: Column(
          children: [
            SyncStatusBadge.bar(
              entry: entry,
              conflict: conflict,
              onConflictAction: conflict == null
                  ? null
                  : () => context.push(
                      '/notes/conflict/${Uri.encodeComponent(conflict!.copy.id)}'),
            ),
            Expanded(
              child: Padding(
                padding: const EdgeInsets.fromLTRB(
                    QxSpace.l, QxSpace.m, QxSpace.l, QxSpace.l),
                child: Column(
                  children: [
                    TextField(
                      controller: _title,
                      onChanged: (_) => _onChanged(),
                      autofocus:
                          _loaded && !_preview && _autofocus && _focusTitle,
                      style: QxType.title.copyWith(color: qx.textPrimary),
                      decoration: InputDecoration(
                        hintText: '标题',
                        hintStyle:
                            QxType.title.copyWith(color: qx.textTertiary),
                        border: InputBorder.none,
                      ),
                    ),
                    Divider(height: 1, color: qx.hairline),
                    const SizedBox(height: QxSpace.s),
                    if (!_preview) ...[
                      _FormatToolbar(
                        controller: _body,
                        focusNode: _bodyFocus,
                        onChanged: _onChanged,
                        onImage: _insertImage,
                      ),
                      const SizedBox(height: QxSpace.xs),
                    ],
                    Expanded(
                      child: _preview
                          ? SingleChildScrollView(
                              child: NoteMarkdownPreview(text: _body.text),
                            )
                          : TextField(
                              controller: _body,
                              focusNode: _bodyFocus,
                              onChanged: (_) => _onChanged(),
                              autofocus: _loaded &&
                                  !_preview &&
                                  _autofocus &&
                                  !_focusTitle,
                              expands: true,
                              maxLines: null,
                              minLines: null,
                              textAlignVertical: TextAlignVertical.top,
                              style:
                                  QxType.prose.copyWith(color: qx.textPrimary),
                              decoration: InputDecoration(
                                hintText: '写点什么…',
                                hintStyle: QxType.prose
                                    .copyWith(color: qx.textTertiary),
                                border: InputBorder.none,
                              ),
                            ),
                    ),
                  ],
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }

  /// 标签编辑(按需弹层,不占编辑区):chips 删除 + 输入添加。
  /// dev: 设备 tag 由「绑定设备」管理,这里原样保留。
  Future<void> _editTags(BuildContext context, NoteEntry entry) async {
    final controller = ref.read(notesControllerProvider.notifier);
    final userTags =
        entry.tags.where((t) => !t.startsWith('dev:')).toList();
    final devTags = entry.tags.where((t) => t.startsWith('dev:')).toList();
    final result = await showModalBottomSheet<List<String>>(
      context: context,
      isScrollControlled: true,
      builder: (_) => _TagEditorSheet(initialTags: userTags),
    );
    if (result == null) return; // 取消
    await controller.editNote(widget.noteId, tags: [...result, ...devTags]);
    await controller.flushIdle();
  }

  Future<void> _delete(BuildContext context) async {
    final ok = await showConfirmDialog(
      context,
      title: '删除笔记',
      message: '这条笔记将移入回收站。',
      confirmLabel: '删除',
      destructive: true,
    );
    if (!ok) return;
    _deleted = true;
    await ref.read(notesControllerProvider.notifier).deleteNote(widget.noteId);
    if (context.mounted && Navigator.of(context).canPop()) {
      Navigator.of(context).pop();
    }
  }
}

/// 标签弹层内容。输入 controller 归弹层 State 所有,随路由移除销毁——
/// 不能在 showModalBottomSheet 返回后立即 dispose(退场动画未结束,
/// TextField 仍挂着,会炸焦点/渲染断言)。
class _TagEditorSheet extends StatefulWidget {
  const _TagEditorSheet({required this.initialTags});
  final List<String> initialTags;

  @override
  State<_TagEditorSheet> createState() => _TagEditorSheetState();
}

class _TagEditorSheetState extends State<_TagEditorSheet> {
  final TextEditingController _input = TextEditingController();
  late final List<String> _tags = [...widget.initialTags];

  @override
  void dispose() {
    _input.dispose();
    super.dispose();
  }

  void _add() {
    final t = _input.text.trim();
    _input.clear();
    if (t.isEmpty || _tags.contains(t)) return;
    setState(() => _tags.add(t));
  }

  @override
  Widget build(BuildContext context) {
    final qx = context.qx;
    return Padding(
      padding:
          EdgeInsets.only(bottom: MediaQuery.of(context).viewInsets.bottom),
      child: SafeArea(
        child: Padding(
          padding: const EdgeInsets.all(QxSpace.l),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text('标签',
                  style: QxType.title.copyWith(color: qx.textPrimary)),
              const SizedBox(height: QxSpace.m),
              if (_tags.isNotEmpty)
                Wrap(
                  spacing: QxSpace.s,
                  runSpacing: QxSpace.s,
                  children: [
                    for (final t in _tags)
                      InputChip(
                        label: Text(t),
                        onDeleted: () => setState(() => _tags.remove(t)),
                      ),
                  ],
                ),
              const SizedBox(height: QxSpace.m),
              Row(
                children: [
                  Expanded(
                    child: TextField(
                      controller: _input,
                      onSubmitted: (_) => _add(),
                      decoration: const InputDecoration(
                        hintText: '新标签',
                        isDense: true,
                      ),
                    ),
                  ),
                  IconButton(
                    tooltip: '添加',
                    onPressed: _add,
                    icon: const Icon(Icons.add),
                  ),
                ],
              ),
              const SizedBox(height: QxSpace.m),
              SizedBox(
                width: double.infinity,
                child: FilledButton(
                  onPressed: () => Navigator.pop(context, _tags),
                  child: const Text('完成'),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// 轻量格式行:插入 markdown 语法,不接管键盘(点完把焦点还给正文,
/// 系统键盘保持弹出)。图片按钮走 [onImage](选择→上传→插引用)。
class _FormatToolbar extends StatelessWidget {
  const _FormatToolbar({
    required this.controller,
    required this.focusNode,
    required this.onChanged,
    required this.onImage,
  });

  final TextEditingController controller;
  final FocusNode focusNode;
  final VoidCallback onChanged;
  final VoidCallback onImage;

  void _apply(TextEditingValue next) {
    controller.value = next;
    onChanged();
    focusNode.requestFocus();
  }

  @override
  Widget build(BuildContext context) {
    Widget btn(IconData icon, String tooltip, VoidCallback onTap) {
      return IconButton(
        tooltip: tooltip,
        icon: Icon(icon, size: 20),
        visualDensity: VisualDensity.compact,
        onPressed: onTap,
      );
    }

    return Row(
      children: [
        btn(Icons.format_bold, '加粗',
            () => _apply(MarkdownFormat.wrap(controller.value, '**', '**'))),
        btn(Icons.format_italic, '斜体',
            () => _apply(MarkdownFormat.wrap(controller.value, '*', '*'))),
        btn(
            Icons.title,
            '标题',
            () => _apply(MarkdownFormat.linePrefix(controller.value, '## ',
                stripHashes: true))),
        btn(Icons.format_list_bulleted, '列表',
            () => _apply(MarkdownFormat.linePrefix(controller.value, '- '))),
        btn(Icons.link, '链接',
            () => _apply(MarkdownFormat.link(controller.value))),
        btn(Icons.image_outlined, '图片', onImage),
      ],
    );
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