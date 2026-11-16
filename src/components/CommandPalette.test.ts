import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { nextIndex } from '../lib/commandPalette/palette';

/**
 * D1 回归守卫：命令面板按键双触发。
 * 根因是遮罩层与内层 dialog 都绑 onkeydown={onDialogKey}，按键冒泡触发两次
 * （↑↓ 移 2 步、Enter 执行 2 次、「新建笔记」建 2 条）。修复后键盘只绑一次。
 * 这里用源码级断言锁死「单绑定」结构，防止回归；单步语义由 nextIndex 单测覆盖。
 */
const source = readFileSync(fileURLToPath(new URL('./CommandPalette.svelte', import.meta.url)), 'utf8');

describe('CommandPalette 键盘单绑定（D1）', () => {
  it('onDialogKey 在模板中只绑定一次', () => {
    const bindings = source.match(/onkeydown=\{onDialogKey\}/g) ?? [];
    expect(bindings).toHaveLength(1);
  });

  it('遮罩层 div（data-testid=command-palette）不再绑 onkeydown', () => {
    const tag = source.match(/<div[^>]*data-testid="command-palette"[^>]*>/)?.[0] ?? '';
    expect(tag).not.toBe('');
    expect(tag).not.toContain('onkeydown');
  });

  it('单次 ArrowDown 只移一步（14 项空查询 0→1）', () => {
    expect(nextIndex(0, 1, 14)).toBe(1);
    expect(nextIndex(1, 1, 14)).toBe(2);
  });
});
