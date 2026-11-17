/// 文件夹树纯函数(B4 契约 5)。
///
/// folder 是 '/' 分隔的路径字符串(如 `work/项目A`),三端一致。
/// 树由笔记 folder + 显式登记的空文件夹聚合而来,不引入额外状态。
library;

import '../../../data/notes/notes_store.dart';

/// 树节点:path 为完整路径,name 为末段。children 可变(建树时逐层挂入)。
class FolderNode {
  FolderNode({required this.path, required this.name})
      : children = <FolderNode>[];

  final String path;
  final String name;
  final List<FolderNode> children;
}

/// 归一化用户输入:去首尾空白与 '/'。非法(空/全分隔符)返回 ''。
String normalizeFolderPath(String raw) {
  var s = raw.trim();
  while (s.startsWith('/')) {
    s = s.substring(1);
  }
  while (s.endsWith('/')) {
    s = s.substring(0, s.length - 1);
  }
  // 折叠连续分隔符,逐段去空白。
  final parts = s
      .split('/')
      .map((p) => p.trim())
      .where((p) => p.isNotEmpty)
      .toList();
  return parts.join('/');
}

/// 由 folder 路径集合聚合成树(去重、逐层排序)。纯函数。
List<FolderNode> buildFolderTree(Iterable<String> folders) {
  final paths = <String>{};
  for (final f in folders) {
    final n = normalizeFolderPath(f);
    if (n.isEmpty) continue;
    // 父路径也要成为节点(笔记只挂在叶子时,中间层仍要可见)。
    final parts = n.split('/');
    for (var i = 1; i <= parts.length; i++) {
      paths.add(parts.sublist(0, i).join('/'));
    }
  }
  final sorted = paths.toList()..sort();
  final nodes = <String, FolderNode>{};
  for (final p in sorted) {
    final name = p.split('/').last;
    nodes[p] = FolderNode(path: p, name: name);
  }
  final roots = <FolderNode>[];
  for (final p in sorted) {
    final idx = p.lastIndexOf('/');
    final node = nodes[p]!;
    if (idx < 0) {
      roots.add(node);
    } else {
      // 挂到父节点的可变 children 上——roots 持有的是同一对象引用,
      // 替换 map 里的节点会让 roots 拿到空 children 的旧对象。
      nodes[p.substring(0, idx)]!.children.add(node);
    }
  }
  return roots;
}

/// 前缀过滤:filter 为空=全部;命中=相等或位于其子文件夹。
bool folderMatchesPrefix(String noteFolder, String filter) {
  if (filter.isEmpty) return true;
  return noteFolder == filter || noteFolder.startsWith('$filter/');
}

/// 每个文件夹的笔记计数(含子文件夹)。只数存活笔记。
Map<String, int> folderCounts(Iterable<NoteEntry> notes) {
  final counts = <String, int>{};
  for (final n in notes) {
    if (n.deleted || n.folder.isEmpty) continue;
    final parts = n.folder.split('/');
    for (var i = 1; i <= parts.length; i++) {
      final p = parts.sublist(0, i).join('/');
      counts[p] = (counts[p] ?? 0) + 1;
    }
  }
  return counts;
}

/// 重命名文件夹前缀:相等→新路径;子路径→换前缀;其余不动。
String remapFolderPrefix(String folder, String from, String to) {
  if (from.isEmpty || folder == from) return to;
  if (folder.startsWith('$from/')) return '$to${folder.substring(from.length)}';
  return folder;
}

/// 列表排序(B4):pinned 优先 → dirty 优先 → updatedAt(或 mtimeMs)倒序。
int compareNotesForList(NoteEntry a, NoteEntry b) {
  if (a.pinned != b.pinned) return a.pinned ? -1 : 1;
  if (a.dirty != b.dirty) return a.dirty ? -1 : 1;
  final ta = a.updatedAt != 0 ? a.updatedAt : a.mtimeMs;
  final tb = b.updatedAt != 0 ? b.updatedAt : b.mtimeMs;
  return tb.compareTo(ta);
}
