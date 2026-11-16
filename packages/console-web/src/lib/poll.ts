/** Page Visibility 感知的轮询（docs/34 §3 缺陷「后台标签页空转轮询」）：
 *  默认立即跑一次 tick；document.hidden 时跳过周期 tick；回到前台立即补一次。
 *  immediate=false 用于首拍动作与周期动作不同的场景（如 PairDialog 先 issue 再 tick）。
 *  返回清理函数，供 Svelte $effect 直接 return。 */
export function startPolling(tick: () => void, intervalMs: number, immediate = true): () => void {
  if (immediate) tick();
  const timer = setInterval(() => {
    if (!document.hidden) tick();
  }, intervalMs);
  const onVisible = () => {
    if (!document.hidden) tick();
  };
  document.addEventListener('visibilitychange', onVisible);
  return () => {
    clearInterval(timer);
    document.removeEventListener('visibilitychange', onVisible);
  };
}
