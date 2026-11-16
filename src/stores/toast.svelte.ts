/**
 * 跨页轻量 toast 队列（汇总 §3.16 locate.ts 静默失败修复）：
 *
 * FilesPage / GrepPage / RootBar 之前对 locate.ts 调用的失败全 `.catch(() => {})`，
 * 用户无反馈（违反 docs/03 §8）。DiskScan 自带局部 toast，但其它页缺位。
 *
 * B1 0.3：单例「后入覆盖」改为排队 + 分级——同一时刻只显示一条，其余按序
 * 排队（上限 5，溢出丢最旧）；error 级可打断当前非错误条。show 签名向后兼容
 * （新增可选 level 参数），既有调用无需改动。
 */

export type ToastLevel = 'info' | 'success' | 'warning' | 'error';

export interface Toast {
  text: string;
  action?: { label: string; run: () => void };
  level?: ToastLevel;
}

interface QueuedToast {
  toast: Toast;
  durationMs: number;
}

const MAX_QUEUE = 5;

class ToastStore {
  current: Toast | null = $state(null);
  private queue: QueuedToast[] = [];
  private timer: ReturnType<typeof setTimeout> | null = null;
  private currentDuration = 4000;

  show(text: string, action?: Toast['action'], durationMs = 4000, level: ToastLevel = 'info'): void {
    const item: Toast = { text, action, level };
    if (!this.current) {
      this.present(item, durationMs);
      return;
    }
    // 错误级打断当前非错误条（被退回队首，稍后仍会显示）。
    if (level === 'error' && this.current.level !== 'error') {
      this.queue.unshift({ toast: this.current, durationMs: this.currentDuration });
      this.trim();
      this.present(item, durationMs);
      return;
    }
    this.queue.push({ toast: item, durationMs });
    this.trim();
  }

  private trim(): void {
    while (this.queue.length > MAX_QUEUE) this.queue.shift();
  }

  private present(item: Toast, durationMs: number): void {
    if (this.timer) clearTimeout(this.timer);
    this.current = item;
    this.currentDuration = durationMs;
    this.timer = setTimeout(() => this.dismiss(), durationMs);
  }

  dismiss(): void {
    if (this.timer) {
      clearTimeout(this.timer);
      this.timer = null;
    }
    const next = this.queue.shift();
    if (next) {
      this.present(next.toast, next.durationMs);
    } else {
      this.current = null;
    }
  }

  dispose(): void {
    if (this.timer) {
      clearTimeout(this.timer);
      this.timer = null;
    }
    this.queue = [];
    this.current = null;
  }
}

export const toast = new ToastStore();