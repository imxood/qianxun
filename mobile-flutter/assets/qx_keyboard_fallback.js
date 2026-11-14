/* 千寻移动端 · 键盘跟手兜底(qx_keyboard_fallback.js)
 * ─────────────────────────────────────────────────────────────
 * 由 Flutter 壳注入(dsh_page.dart):页面加载完成 ~1.2s 后探测
 * `window.__qxKb`,页面侧定制层(mobile-access/custom.js 的
 * minimal-input)未部署/未生效时才注入本文件——**双保险互斥**,
 * 避免与已部署的定制层叠加补偿。
 *
 * 职责与 mobile/examples/minimal-input/custom.js §1.5 完全一致:
 * 壳不再 resize WebView(resizeToAvoidBottomInset=false,A/B 实测
 * 长帧 8~9 -> 0),壳把逐帧 IME 高度推给 window.__qxKb(px),
 * 本文件负责让输入框(composer)跟手:
 *   a) show 动画期 transform 上移(compositor-only,不触发布局);
 *   b) 高度稳定后一次性给滚动容器补 padding-bottom=kb 并清 transform
 *      (「流内位置停在键盘上沿」,模式 a/b 防 hide 首帧上跳)。
 *
 * 与 minimal-input 版的差异:
 *   1. 不走 qxMobile.register(本文件由壳直接注入,无 bootstrap);
 *   2. 座位选择器候选扩到 3 个(data-slot 三代形态),全 miss 时
 *      退回「当前聚焦的可编辑元素」——DSH 换版不写死任何哈希 class;
 *   3. 无 visualViewport 时降级为固定 350ms 稳定窗(老 WebView 兜底)。
 */
(() => {
  if (window.__qxKbFallbackInstalled) return;
  window.__qxKbFallbackInstalled = true;

  const COMPOSER_SELECTORS = [
    "[data-slot='conversation.composer']",
    "[data-slot='conversation.composer.dock']",
    "[data-slot='conversation.composer.bar']",
  ];

  window.__qxKbHeight = 0;
  let kbRaf = 0;
  let kbPadKey = 0; // 0=未补 padding,>0=已补的键盘高度
  let seatEl = null;
  let scrollerEl = null;
  let seatFixed = false; // 座位是 fixed/sticky 停靠(无需 padding,只 transform)

  const isEditable = el =>
    el &&
    (el.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/i.test(el.tagName));

  // 座位运行时推导(2026-11-14 依 lead 现场情报重写):
  //   DSH 当前 build 的 composer **没有** conversation.composer 这个
  //   data-slot,且大概率 position:fixed/sticky 底部停靠——不在任何
  //   overflow 滚动容器里,「向上找 scroller」会扑空。
  //   因此**主路径 = 聚焦元素**:focusin 的 activeElement 向上 walk,
  //   找第一个 computed position 为 fixed/absolute/sticky 的祖先
  //   → 座位=它,只用 transform(fixed 元素无需 scroller/padding);
  //   没有定位祖先再退回 scroller+padding 方案;连 scroller 都没有
  //   就直接抬聚焦元素本身。data-slot 选择器只做次级候选。
  const ensureKbTargets = () => {
    let el = null;
    const active = document.activeElement;
    if (isEditable(active)) el = active;
    if (!el) {
      for (const sel of COMPOSER_SELECTORS) {
        el = document.querySelector(sel);
        if (el) break;
      }
    }
    if (!el) return;
    let anchored = null;
    let scroller = null;
    for (
      let a = el;
      a && a !== document.body;
      a = a.parentElement
    ) {
      const cs = getComputedStyle(a);
      if (
        !anchored &&
        (cs.position === 'fixed' ||
          cs.position === 'sticky' ||
          cs.position === 'absolute')
      ) {
        anchored = a;
      }
      if (
        !scroller &&
        (cs.overflowY === 'auto' || cs.overflowY === 'scroll')
      ) {
        scroller = a;
      }
      if (anchored) break;
    }
    if (anchored) {
      seatFixed = true;
      seatEl = anchored;
      scrollerEl = null;
      return;
    }
    if (scroller) {
      let seat = el;
      while (seat.parentElement && seat.parentElement !== scroller) {
        seat = seat.parentElement;
      }
      seatFixed = false;
      seatEl = seat;
      scrollerEl = scroller;
      return;
    }
    // 兜底:既无定位祖先也无 scroller——直接抬聚焦元素本身。
    seatFixed = true;
    seatEl = el;
    scrollerEl = null;
  };

  const isOccluded = el => {
    const r = el.getBoundingClientRect();
    const kb = window.__qxKbHeight || 0;
    const vv = window.visualViewport;
    const visibleBottom =
      kb > 0
        ? window.innerHeight - kb
        : vv
          ? vv.height + (vv.offsetTop || 0)
          : window.innerHeight;
    return r.bottom > visibleBottom + 8;
  };

  // 键盘动画稳定后回调:连续两帧 vv 不变即认为结束;800ms 兜底。
  // 无 visualViewport 的 WebView 退化为固定 350ms。
  const afterKeyboardSettled = cb => {
    const vv = window.visualViewport;
    if (!vv) {
      setTimeout(cb, 350);
      return;
    }
    let last = -1;
    let stable = 0;
    const t0 = performance.now();
    const tick = () => {
      const h = vv.height;
      if (h === last) {
        stable += 1;
      } else {
        stable = 0;
        last = h;
      }
      if (stable >= 2 || performance.now() - t0 > 800) {
        cb();
        return;
      }
      requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  };

  // transform 按**模式**计算(照搬 minimal-input §1.5,真机实测的
  // 「hide 首帧上跳」修复):
  //   a) padding 未加(show 动画中):ty = -kb,composer 从屏幕底爬升;
  //   b) padding 已加(settle 后 / hide 动画中):ty = pad - kb ——
  //      hide 时 ty 从 0 连续长到 +pad,composer 贴着键盘上沿下降,
  //      kb=0 清 padding 后正好落在流内底部,全程无跳变。
  // fixed/sticky 座位不补 padding,全程只用 transform。
  const applyKb = kb => {
    ensureKbTargets();
    if (!seatEl) return;
    if (kb <= 0) {
      if (kbPadKey !== 0) {
        kbPadKey = 0;
        if (scrollerEl) scrollerEl.style.paddingBottom = '';
      }
      seatEl.style.transform = '';
    } else {
      const ty =
        !seatFixed && kbPadKey > 0 ? kbPadKey - kb : -kb;
      seatEl.style.transform = `translateY(${ty}px)`;
    }
    document.body.dataset.qxKeyboard = kb > 0 ? 'shown' : 'hidden';
  };

  window.__qxKb = h => {
    const kb = Math.max(0, Number(h) || 0);
    window.__qxKbHeight = kb;
    if (!kbRaf) {
      kbRaf = requestAnimationFrame(() => {
        kbRaf = 0;
        applyKb(window.__qxKbHeight);
      });
    }
    if (kb <= 0) return;
    // 高度稳定后一次性补滚动余量(不逐帧 layout);同时清 transform,
    // 模式 b 从下一帧接管,视觉位置连续。fixed 座位不补。
    afterKeyboardSettled(() => {
      if (window.__qxKbHeight === kb && kbPadKey !== kb) {
        kbPadKey = kb;
        ensureKbTargets();
        if (!seatFixed && scrollerEl) {
          scrollerEl.style.paddingBottom = `${kb}px`;
        }
        // 只有 scroller+padding 模式才在 settle 清 transform 交给
        // padding 接管;fixed/sticky 座位无 padding,必须保留 -kb
        // 位移,清掉就会落回键盘下面(且壳桥接有去重,不会再补帧)。
        if (seatEl && !seatFixed) seatEl.style.transform = '';
      }
    });
  };

  const onFocusIn = event => {
    const target = event.target;
    if (!(target instanceof HTMLElement)) return;
    if (!isEditable(target)) return;
    // 换了聚焦目标重推一次座位(DSH 惰性挂载 composer 时靠它追上)。
    ensureKbTargets();
    afterKeyboardSettled(() => {
      if (isOccluded(target)) {
        target.scrollIntoView({ block: 'nearest', behavior: 'auto' });
      }
    });
  };
  document.addEventListener('focusin', onFocusIn);
})();
