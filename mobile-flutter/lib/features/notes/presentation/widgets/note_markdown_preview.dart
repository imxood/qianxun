import 'package:flutter/material.dart';
import 'package:flutter_markdown/flutter_markdown.dart';

import '../../../../app/theme/qx_semantic.dart';
import '../../../../app/theme/qx_tokens.dart';
import '../../../../app/theme/qx_type.dart';

/// 笔记 markdown 预览(编辑器眼睛切换 / 冲突对照共用)。
/// 样式与 workspace transcript 的 _MarkdownBody 对齐:紧凑工具风,
/// 不是文档阅读风。
class NoteMarkdownPreview extends StatelessWidget {
  const NoteMarkdownPreview({super.key, required this.text});

  final String text;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final on = context.qx.textPrimary;
    final dim = context.qx.textSecondary;
    if (text.trim().isEmpty) {
      return Text('(空)', style: QxType.caption.copyWith(color: dim));
    }
    return MarkdownBody(
      data: text,
      selectable: false,
      styleSheet: MarkdownStyleSheet(
        p: QxType.prose.copyWith(color: on),
        h1: QxType.title.copyWith(color: on),
        h2: QxType.title.copyWith(fontSize: 17, color: on),
        h3: QxType.body.copyWith(fontWeight: FontWeight.w700, color: on),
        h4: QxType.body.copyWith(fontWeight: FontWeight.w700, color: on),
        h5: QxType.body.copyWith(color: dim),
        h6: QxType.caption.copyWith(color: dim),
        em: const TextStyle(fontStyle: FontStyle.italic),
        strong: const TextStyle(fontWeight: FontWeight.w700),
        listBullet: QxType.prose.copyWith(color: on),
        code: QxType.code.copyWith(
          color: dim,
          decoration: TextDecoration.underline,
          decorationColor: dim,
        ),
        codeblockDecoration: BoxDecoration(
          color: context.qx.surfaceSunken,
          borderRadius: QxRadius.controlAll,
          border: Border.all(color: context.qx.hairline),
        ),
        blockquoteDecoration: BoxDecoration(
          color: dim.withValues(alpha: 0.07),
          border: Border(
            left: BorderSide(color: theme.colorScheme.primary, width: 2.5),
          ),
        ),
        blockquote: QxType.prose.copyWith(color: dim),
        blockquotePadding: const EdgeInsets.fromLTRB(
            QxSpace.m, QxSpace.s, QxSpace.m, QxSpace.s),
        horizontalRuleDecoration: BoxDecoration(
          border: Border(top: BorderSide(color: context.qx.hairline)),
        ),
        tableBorder: TableBorder.all(color: context.qx.hairline, width: 1),
        tableHead: QxType.caption.copyWith(fontWeight: FontWeight.w700, color: on),
        tableBody: QxType.caption.copyWith(color: on),
        tableCellsPadding: const EdgeInsets.all(QxSpace.s),
        a: QxType.prose.copyWith(
          color: theme.colorScheme.primary,
          decoration: TextDecoration.underline,
          decorationColor: theme.colorScheme.primary,
        ),
      ),
    );
  }
}