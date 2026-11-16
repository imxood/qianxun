/**
 * 命令面板 → 功能页的一次性意图（B3 任务 3）。
 * 面板只发意图 + nav.go；目标页在 onMount/$effect 里消费，
 * 避免面板直接持有页面内部状态。消费即清空，不重复触发。
 */
class PaletteIntents {
  /** 远程页要自动执行的配对动作：server=服务器配对码，lan=局域网配对。 */
  remotePair: 'server' | 'lan' | null = $state(null);
  /** 笔记页要自动打开新建对话框。 */
  notesCreate: boolean = $state(false);

  requestRemotePair(kind: 'server' | 'lan'): void {
    this.remotePair = kind;
  }

  consumeRemotePair(): 'server' | 'lan' | null {
    const kind = this.remotePair;
    this.remotePair = null;
    return kind;
  }

  requestNotesCreate(): void {
    this.notesCreate = true;
  }

  consumeNotesCreate(): boolean {
    const value = this.notesCreate;
    this.notesCreate = false;
    return value;
  }
}

export const paletteIntents = new PaletteIntents();
