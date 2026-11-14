import { defineConfig } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';
import tailwindcss from '@tailwindcss/vite';

// 5190：避开本机其他 Vite 应用（inspection-app 占 5180）。strictPort 保证
// tauri.conf.json 里的 devUrl 永远指向这里，端口漂移会让白屏很难排查。
export default defineConfig({
  plugins: [tailwindcss(), svelte()],
  clearScreen: false,
  server: {
    port: 5190,
    strictPort: true,
    warmup: {
      // tauri dev 先起 Vite、再编译 Rust：利用编译窗口把整张模块图预先
      // 转换好，窗口打开时首屏不再一段段现拉现转（冷启动白屏的主因）。
      clientFiles: ['./index.html', './src/main.ts', './src/**/*.svelte', './src/**/*.ts'],
    },
    watch: {
      // 两个会崩掉 dev server 的目录：Rust 构建产物（Windows 锁着其中的
      // .dll，chokidar fs.watch 撞 EBUSY 直接退出）与编辑工具原子写的
      // `.<name>.<pid>.<uuid>.tmpdir` 临时目录（同样会撞锁）。`.tmp` 是
      // Agent 调试时落临时脚本/日志的目录（.gitignored），不监听避免 HMR
      // 抖动；ESLint/Prettier 默认不扫它。
      ignored: [
        '**/src-tauri/target/**',
        '**/.*.tmpdir/**',
        '**/.tmp/**',
        // Flutter 子工程不在 PC 前端模块图里；flutter test/build 会锁
        // build/test_cache 下的文件，chokidar fs.watch 撞 EBUSY 直接崩掉
        // dev server（实测 2026-11-14：flutter 构建期间 Vite watch
        // mobile-flutter/build/test_cache → EBUSY → beforeDevCommand 退出）。
        '**/mobile-flutter/**',
        '**/build/**',
        // 文档不在前端模块图里，但 Vite 见到变更会回退整页 reload，打断
        // 人工验证（实测 2026-11-12：改 docs/04 后 1 秒 page reload）。
        // Tauri watcher 只监听 src-tauri/，docs 变更本就不触发 Rust 重编。
        '**/docs/**',
        '**/AGENTS.md',
        '**/README.md',
        '**/TODO.md',
      ],
    },
  },
  optimizeDeps: {
    // 首次冷启动就把重依赖预打包完：否则 Vite 会在页面加载中途发现新
    // 依赖 → 重新预构建 → 整页 reload，体感是「白屏后重来一遍」。
    include: [
      'codemirror',
      '@codemirror/view',
      '@codemirror/state',
      '@codemirror/lang-markdown',
      '@codemirror/language-data',
      'marked',
      'qrcode',
      '@tauri-apps/api/core',
      '@tauri-apps/api/event',
      '@tauri-apps/api/window',
      '@tauri-apps/plugin-opener',
    ],
  },
});
