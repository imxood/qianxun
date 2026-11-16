import type { FileHit } from '../../lib/ipc/contract';

export interface FirstPageSync {
  items: FileHit[];
  pages: number;
}

/**
 * 同步 store 首页 → accumulated（B3 D4 修复）。
 * 仅当 result 引用变化时返回新累积；引用不变返回 null（调用方保持原累积，含续页）。
 *
 * 旧实现把 accumulated.length / loadedPages 读进 $effect 又写它们，条件
 * `loadedPages===1 && items>0` 在首页同步后恒真 → 每次重赋 accumulated 自触发
 * → effect_update_depth_exceeded，打断响应图（预览防抖永不触发、光标不驱动）。
 * 这里把判定收敛为「result 引用是否变化」的纯函数，effect 只依赖 filesResult。
 */
export function syncFirstPage(
  result: { items: FileHit[] } | null,
  prev: { items: FileHit[] } | null,
): FirstPageSync | null {
  if (result === prev) return null;
  if (!result) return { items: [], pages: 0 };
  return { items: [...result.items], pages: result.items.length > 0 ? 1 : 0 };
}
