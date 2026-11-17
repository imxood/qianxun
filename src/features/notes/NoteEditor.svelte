<script lang="ts">
  /**
   * Markdown 编辑器（CodeMirror 6 封装）：命令式库只准存在于这一层（规范 §5）。
   * 挂载生命周期用 $effect 跟随 host 容器；doc/dark 用 untrack 读取，避免随
   * 内容/主题变化重建视图（doc 同步、主题热切换各有独立 effect）。
   * B1 0.3：工具栏命令（command）、快捷键（Mod-B/I/K、Mod-1/2/3、Enter 列表
   * 续行、Tab 缩进）、图片粘贴/拖拽（uploadImage）、光标位置回报（onCursor）。
   */
  import { EditorState, Compartment, Prec } from '@codemirror/state';
  import { basicSetup } from 'codemirror';
  import { EditorView, keymap } from '@codemirror/view';
  import { markdown, markdownLanguage } from '@codemirror/lang-markdown';
  import { languages } from '@codemirror/language-data';
  import { oneDark } from '@codemirror/theme-one-dark';
  import { untrack } from 'svelte';
  import {
    applyAction,
    continueList,
    indentLines,
    imageMarkdown,
    type EditorAction,
  } from '../../lib/notes/markdownCommands';

  let {
    doc = '',
    dark = false,
    onDocChange,
    onCursor,
    uploadImage,
  }: {
    doc?: string;
    dark?: boolean;
    onDocChange: (next: string) => void;
    onCursor?: (line: number, col: number) => void;
    /** 上传图片，返回正文引用（B4 起为 qx-blob:<sha256>）；失败由调用方提示。 */
    uploadImage?: (file: File) => Promise<string>;
  } = $props();

  let host: HTMLDivElement | null = $state(null);
  // 非 $state：纯命令式引用，不需参与响应。
  let view: EditorView | null = null;
  const themeSlot = new Compartment();

  function dispatchEdit(v: EditorView, edit: { from: number; to: number; insert: string; selFrom: number; selTo: number }): void {
    v.dispatch({
      changes: { from: edit.from, to: edit.to, insert: edit.insert },
      selection: { anchor: edit.selFrom, head: edit.selTo },
      scrollIntoView: true,
    });
  }

  function runAction(v: EditorView, action: EditorAction): boolean {
    const { from, to } = v.state.selection.main;
    const edit = applyAction(v.state.doc.toString(), from, to, action);
    if (!edit) return false;
    dispatchEdit(v, edit);
    return true;
  }

  function handleEnter(v: EditorView): boolean {
    const { from, to } = v.state.selection.main;
    if (from !== to) return false;
    const edit = continueList(v.state.doc.toString(), from);
    if (!edit) return false;
    dispatchEdit(v, edit);
    return true;
  }

  function handleIndent(v: EditorView, delta: number): boolean {
    const { from, to } = v.state.selection.main;
    const edit = indentLines(v.state.doc.toString(), from, to, delta);
    dispatchEdit(v, edit);
    return true;
  }

  function imageFiles(list: FileList | null | undefined): File[] {
    if (!list) return [];
    return Array.from(list).filter((file) => file.type.startsWith('image/'));
  }

  async function handleImageFiles(files: File[]): Promise<void> {
    if (!uploadImage) return;
    for (const file of files) {
      try {
        const ref = await uploadImage(file);
        insertImage(ref, file.name.replace(/\.[^.]+$/, ''));
      } catch {
        // 上传失败的提示由 uploadImage 调用方负责，这里仅避免未处理拒绝。
      }
    }
  }

  const editorKeys = Prec.high(
    keymap.of([
      { key: 'Mod-b', run: (v) => runAction(v, { kind: 'bold' }) },
      { key: 'Mod-i', run: (v) => runAction(v, { kind: 'italic' }) },
      { key: 'Mod-k', run: (v) => runAction(v, { kind: 'link' }) },
      { key: 'Mod-1', run: (v) => runAction(v, { kind: 'heading', level: 1 }) },
      { key: 'Mod-2', run: (v) => runAction(v, { kind: 'heading', level: 2 }) },
      { key: 'Mod-3', run: (v) => runAction(v, { kind: 'heading', level: 3 }) },
      { key: 'Enter', run: handleEnter },
      { key: 'Tab', run: (v) => handleIndent(v, 1) },
      { key: 'Shift-Tab', run: (v) => handleIndent(v, -1) },
    ]),
  );

  const imageHandlers = EditorView.domEventHandlers({
    paste(event: ClipboardEvent) {
      const files = imageFiles(event.clipboardData?.files);
      if (files.length === 0) return false;
      event.preventDefault();
      void handleImageFiles(files);
      return true;
    },
    drop(event: DragEvent) {
      const files = imageFiles(event.dataTransfer?.files);
      if (files.length === 0) return false;
      event.preventDefault();
      void handleImageFiles(files);
      return true;
    },
  });

  // 挂载/销毁跟随容器（doc/dark 不触发重建）。
  $effect(() => {
    if (!host) return;
    const initialDoc = untrack(() => doc);
    const initialDark = untrack(() => dark);
    const created = new EditorView({
      state: EditorState.create({
        doc: initialDoc,
        extensions: [
          basicSetup,
          EditorView.lineWrapping,
          markdown({ codeLanguages: languages, base: markdownLanguage }),
          themeSlot.of(initialDark ? oneDark : []),
          editorKeys,
          imageHandlers,
          EditorView.updateListener.of((update) => {
            if (update.docChanged) onDocChange(update.state.doc.toString());
            if (update.docChanged || update.selectionSet) {
              const head = update.state.selection.main.head;
              const line = update.state.doc.lineAt(head);
              onCursor?.(line.number, head - line.from + 1);
            }
          }),
        ],
      }),
      parent: host,
    });
    view = created;
    return () => {
      view = null;
      created.destroy();
    };
  });

  // 外部 doc 变化（打开另一篇）整体替换；用户输入回流的同内容不触发。
  $effect(() => {
    const next = doc;
    if (view && next !== view.state.doc.toString()) {
      view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: next } });
    }
  });

  // 深/浅主题热切换（Compartment 原地重配，不重建视图）。
  $effect(() => {
    view?.dispatch({ effects: themeSlot.reconfigure(dark ? oneDark : []) });
  });

  export function focus(): void {
    view?.focus();
  }

  /** 工具栏按钮调用：对当前选区执行一个 Markdown 命令。 */
  export function command(action: EditorAction): void {
    if (!view) return;
    runAction(view, action);
    view.focus();
  }

  /** 在光标处插入图片 Markdown（B4 起为 qx-blob:<sha256> 引用）。 */
  export function insertImage(path: string, alt = ''): void {
    if (!view) return;
    const { from, to } = view.state.selection.main;
    const insert = imageMarkdown(path, alt);
    view.dispatch({
      changes: { from, to, insert },
      selection: { anchor: from + insert.length },
      scrollIntoView: true,
    });
    view.focus();
  }
</script>

<div class="h-full overflow-auto" bind:this={host}></div>