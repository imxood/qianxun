/**
 * Markdown 编辑命令（纯文本变换，无 DOM/CodeMirror 依赖，便于单测）。
 *
 * 工具栏按钮与快捷键共用 `applyAction` 派发；每个函数返回一个 TextEdit
 * （替换区间 + 新选区），由 NoteEditor 落到 CodeMirror dispatch。
 */

/** 编辑器动作（工具栏与快捷键共用）。 */
export type EditorAction =
  | { kind: 'bold' }
  | { kind: 'italic' }
  | { kind: 'strike' }
  | { kind: 'code' }
  | { kind: 'heading'; level: 1 | 2 | 3 }
  | { kind: 'bullet' }
  | { kind: 'ordered' }
  | { kind: 'task' }
  | { kind: 'quote' }
  | { kind: 'codeblock' }
  | { kind: 'link' };

/** 一次编辑：把 [from, to) 替换为 insert，选区落到 [selFrom, selTo)。 */
export interface TextEdit {
  from: number;
  to: number;
  insert: string;
  selFrom: number;
  selTo: number;
}

/** 行内包裹（加粗/斜体/删除线/行内代码）：空选区插标记对并把光标置中。 */
export function wrapSelection(doc: string, from: number, to: number, marker: string): TextEdit {
  const m = marker.length;
  if (from === to) {
    return { from, to, insert: marker + marker, selFrom: from + m, selTo: from + m };
  }
  const selected = doc.slice(from, to);
  // 选区自身已包裹 → 解包。
  if (selected.length > 2 * m && selected.startsWith(marker) && selected.endsWith(marker)) {
    const inner = selected.slice(m, selected.length - m);
    return { from, to, insert: inner, selFrom: from, selTo: from + inner.length };
  }
  // 选区两侧外侧已包裹 → 连同外侧解包。
  if (from >= m && doc.slice(from - m, from) === marker && doc.slice(to, to + m) === marker) {
    return {
      from: from - m,
      to: to + m,
      insert: selected,
      selFrom: from - m,
      selTo: from - m + selected.length,
    };
  }
  return { from, to, insert: marker + selected + marker, selFrom: from + m, selTo: to + m };
}

/** pos 所在行的起止（不含行尾换行符）。 */
function lineBounds(doc: string, pos: number): { start: number; end: number } {
  const start = pos === 0 ? 0 : doc.lastIndexOf('\n', pos - 1) + 1;
  let end = doc.indexOf('\n', pos);
  if (end === -1) end = doc.length;
  return { start, end };
}

/** 选区覆盖的整行集合（to 恰在行首时不含该新行）。 */
function lineRange(doc: string, from: number, to: number) {
  const start = lineBounds(doc, from).start;
  const effTo = to > from && doc[to - 1] === '\n' ? to - 1 : to;
  const end = lineBounds(doc, effTo).end;
  return { start, end, lines: doc.slice(start, end).split('\n') };
}

/** 逐行变换：保留缩进，仅对缩进后的内容应用 has/apply。 */
function transformLines(
  doc: string,
  from: number,
  to: number,
  has: (content: string) => boolean,
  apply: (content: string, index: number, allHave: boolean) => string,
): TextEdit {
  const { start, end, lines } = lineRange(doc, from, to);
  const parts = lines.map((line) => {
    const indent = (line.match(/^\s*/) ?? [''])[0];
    return { indent, content: line.slice(indent.length) };
  });
  const allHave = parts.every(({ content }) => has(content));
  const insert = parts
    .map(({ indent, content }, index) => indent + apply(content, index, allHave))
    .join('\n');
  return { from: start, to: end, insert, selFrom: start, selTo: start + insert.length };
}

export function toggleQuote(doc: string, from: number, to: number): TextEdit {
  return transformLines(
    doc,
    from,
    to,
    (content) => /^>\s?/.test(content),
    (content, _index, allHave) => (allHave ? content.replace(/^>\s?/, '') : `> ${content}`),
  );
}

export function toggleBullet(doc: string, from: number, to: number): TextEdit {
  return transformLines(
    doc,
    from,
    to,
    (content) => /^[-*+]\s/.test(content),
    (content, _index, allHave) => (allHave ? content.replace(/^[-*+]\s/, '') : `- ${content}`),
  );
}

export function toggleOrdered(doc: string, from: number, to: number): TextEdit {
  return transformLines(
    doc,
    from,
    to,
    (content) => /^\d+\.\s/.test(content),
    (content, index, allHave) =>
      allHave ? content.replace(/^\d+\.\s/, '') : `${index + 1}. ${content}`,
  );
}

export function toggleTask(doc: string, from: number, to: number): TextEdit {
  return transformLines(
    doc,
    from,
    to,
    (content) => /^[-*+]\s+\[[ xX]\]\s/.test(content),
    (content, _index, allHave) =>
      allHave ? content.replace(/^[-*+]\s+\[[ xX]\]\s/, '') : `- [ ] ${content}`,
  );
}

/** 标题：全部行已是该级标题则取消，否则统一设为该级（先剥旧标题标记）。 */
export function setHeading(doc: string, from: number, to: number, level: number): TextEdit {
  return transformLines(
    doc,
    from,
    to,
    (content) => new RegExp(`^#{${level}}\\s`).test(content),
    (content, _index, allHave) => {
      const stripped = content.replace(/^#{1,6}\s+/, '');
      return allHave ? stripped : `${'#'.repeat(level)} ${stripped}`;
    },
  );
}

/** 缩进/反缩进（Tab / Shift+Tab）：每行加/减两个空格（或一个 Tab）。 */
export function indentLines(doc: string, from: number, to: number, delta: number): TextEdit {
  const { start, end, lines } = lineRange(doc, from, to);
  const insert = lines
    .map((line) => {
      if (delta > 0) return `  ${line}`;
      if (line.startsWith('  ')) return line.slice(2);
      if (line.startsWith(' ') || line.startsWith('\t')) return line.slice(1);
      return line;
    })
    .join('\n');
  return { from: start, to: end, insert, selFrom: start, selTo: start + insert.length };
}

/** 链接：选区作为链接文字（空则占位「链接」），选区落到 url 占位便于直接输入。 */
export function insertLink(doc: string, from: number, to: number): TextEdit {
  const selected = doc.slice(from, to) || '链接';
  const insert = `[${selected}](url)`;
  const urlStart = from + 1 + selected.length + 2;
  return { from, to, insert, selFrom: urlStart, selTo: urlStart + 3 };
}

/** 代码块：围栏包裹选区，光标落在块内首行。 */
export function insertCodeBlock(doc: string, from: number, to: number): TextEdit {
  const selected = doc.slice(from, to);
  const lead = from > 0 && doc[from - 1] !== '\n' ? '\n' : '';
  const tail = to < doc.length && doc[to] !== '\n' ? '\n' : '';
  const insert = `${lead}\`\`\`\n${selected}\n\`\`\`${tail}`;
  const cursor = from + lead.length + 4;
  return { from, to, insert, selFrom: cursor, selTo: cursor + selected.length };
}

/**
 * 列表续行（Enter）：在列表项末尾回车自动补 `- `/`1. `/`- [ ] `；
 * 空项回车则退出列表（去掉标记并反缩进一级）。非列表行返回 null（交还默认回车）。
 */
export function continueList(doc: string, pos: number): TextEdit | null {
  const { start, end } = lineBounds(doc, pos);
  const line = doc.slice(start, end);
  const match = line.match(/^(\s*)([-*+]|\d+\.)\s+(\[[ xX]\]\s+)?(.*)$/);
  if (!match) return null;
  const indent = match[1] ?? '';
  const marker = match[2] ?? '';
  const task = match[3];
  const content = match[4] ?? '';
  if (content.trim() === '') {
    const newIndent = indent.slice(0, Math.max(0, indent.length - 2));
    const cursor = start + newIndent.length;
    return { from: start, to: end, insert: newIndent, selFrom: cursor, selTo: cursor };
  }
  const nextMarker = /^\d+\.$/.test(marker) ? `${parseInt(marker, 10) + 1}.` : marker;
  const insert = `\n${indent}${nextMarker} ${task ? '[ ] ' : ''}`;
  const cursor = pos + insert.length;
  return { from: pos, to: pos, insert, selFrom: cursor, selTo: cursor };
}

/** 图片 Markdown 片段（资源上传后插入相对路径）。 */
export function imageMarkdown(path: string, alt = ''): string {
  return `![${alt}](${path})`;
}

/** 动作派发：工具栏与快捷键统一入口。 */
export function applyAction(
  doc: string,
  from: number,
  to: number,
  action: EditorAction,
): TextEdit | null {
  switch (action.kind) {
    case 'bold':
      return wrapSelection(doc, from, to, '**');
    case 'italic':
      return wrapSelection(doc, from, to, '*');
    case 'strike':
      return wrapSelection(doc, from, to, '~~');
    case 'code':
      return wrapSelection(doc, from, to, '`');
    case 'heading':
      return setHeading(doc, from, to, action.level);
    case 'bullet':
      return toggleBullet(doc, from, to);
    case 'ordered':
      return toggleOrdered(doc, from, to);
    case 'task':
      return toggleTask(doc, from, to);
    case 'quote':
      return toggleQuote(doc, from, to);
    case 'codeblock':
      return insertCodeBlock(doc, from, to);
    case 'link':
      return insertLink(doc, from, to);
  }
}