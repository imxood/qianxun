/*
 * qx_webview_polyfill.js — 老内核 WebView 缺失 API 的最小补丁。
 *
 * 背景(2026-11-14,证据 .local/plan/flutter-analysis.md §16.8):
 *   华为自研 WebView(hwschromium 114)缺三个 DSH client 依赖的新 API,
 *   client 每次连接尝试立即抛 TypeError →「connection lost, retry #N」死循环:
 *     - Promise.withResolvers  (Chrome 119 引入,bundle 内 12 处)
 *     - AbortSignal.any        (Chrome 116 引入,bundle 内 14 处)
 *     - URL.canParse           (Chrome 120 引入,bundle 内 1 处)
 *   其余用到的新 API(structuredClone/randomUUID/findLastIndex/toSorted/
 *   toReversed/with)均 ≤114,不缺。
 *   桌面 Chromium 130 全都原生可用 → 本补丁只对老内核生效。
 *
 * 注入时机:与 qx_native_ws_shim.js 同一注入点(dsh_page.dart onPageStarted),
 *   且必须先于 WS shim 执行(client bundle 之前);注入本身被华为门控包住,
 *   新内核零改动。幂等守卫防重复注入。
 */
(function () {
  if (window.__qxWebviewPolyfillInstalled) return;
  window.__qxWebviewPolyfillInstalled = true;

  // Promise.withResolvers(规范语义:返回 { promise, resolve, reject } 三元组)。
  if (typeof Promise.withResolvers !== 'function') {
    Object.defineProperty(Promise, 'withResolvers', {
      value: function withResolvers() {
        var resolve, reject;
        var promise = new this(function (res, rej) {
          resolve = res;
          reject = rej;
        });
        return { promise: promise, resolve: resolve, reject: reject };
      },
      writable: true,
      configurable: true,
    });
  }

  // AbortSignal.any(规范语义:任一源 signal 已 aborted 则立刻以同 reason abort;
  // 否则跟随第一个 abort 的源,并在返回 signal abort 后解除全部监听)。
  if (typeof AbortSignal !== 'undefined' && typeof AbortSignal.any !== 'function') {
    Object.defineProperty(AbortSignal, 'any', {
      value: function any(signals) {
        var controller = new AbortController();
        var list = Array.prototype.slice.call(signals || []);
        for (var i = 0; i < list.length; i++) {
          var sig = list[i];
          if (sig && sig.aborted) {
            controller.abort(sig.reason);
            return controller.signal;
          }
        }
        var onAbort = function (ev) {
          for (var j = 0; j < list.length; j++) {
            try {
              list[j].removeEventListener('abort', onAbort);
            } catch (e) {}
          }
          var source = ev && ev.target;
          controller.abort(source ? source.reason : undefined);
        };
        for (var k = 0; k < list.length; k++) {
          var s = list[k];
          if (s && typeof s.addEventListener === 'function') {
            s.addEventListener('abort', onAbort);
          }
        }
        return controller.signal;
      },
      writable: true,
      configurable: true,
    });
  }

  // URL.canParse(规范语义:解析成功返回 true,失败返回 false,不抛)。
  if (typeof URL !== 'undefined' && typeof URL.canParse !== 'function') {
    Object.defineProperty(URL, 'canParse', {
      value: function canParse(url, base) {
        try {
          if (base === undefined) {
            new URL(url);
          } else {
            new URL(url, base);
          }
          return true;
        } catch (e) {
          return false;
        }
      },
      writable: true,
      configurable: true,
    });
  }
})();
