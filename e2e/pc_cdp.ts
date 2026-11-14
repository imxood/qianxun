/**
 * PC 端 CDP harness(e2e-test-plan.md §5 pc-analyst 写域)。
 *
 * 连接已运行的 dev 千寻(debug,CDP 10222),子命令式驱动 PC UI:
 *   npx tsx e2e/pc_cdp.ts smoke          — 连接健康检查(页面/iframe/标题)
 *   npx tsx e2e/pc_cdp.ts tc01           — TC-01 出码:导航远程页→生成配对码→读
 *                                          pairUrl→截 QR canvas→写 pc_state.json
 *   npx tsx e2e/pc_cdp.ts tc04           — TC-04:读「已配对设备(服务器级)」列表
 *   npx tsx e2e/pc_cdp.ts tc11           — TC-11:读远程同步徽章/游标
 *
 * 证据:.tmp/shots/tc*.png、.tmp/results/pc_state.json(跨成员共享状态)。
 * 只驱动 PC,不碰手机;跨端步骤由 Lead 编排。
 */
import fs from 'node:fs';
import path from 'node:path';
import { chromium, type Page, type Browser } from '@playwright/test';

const ROOT = path.resolve(import.meta.dirname, '..');
const CDP = 'http://127.0.0.1:10222';
const RESULTS = path.join(ROOT, '.tmp', 'results');
const SHOTS = path.join(ROOT, '.tmp', 'shots');

for (const dir of [RESULTS, SHOTS]) fs.mkdirSync(dir, { recursive: true });

/** 连接 CDP 并返回「千寻」主页面(排除 DSH iframe 宿主的干扰)。 */
async function attach(): Promise<{ browser: Browser; page: Page }> {
  const browser = await chromium.connectOverCDP(CDP);
  const context = browser.contexts()[0];
  if (!context) throw new Error('CDP 已连但无 context');
  const page =
    context.pages().find((p) => (p.url() || '').includes('localhost:5190')) ??
    context.pages()[0];
  if (!page) throw new Error('CDP 已连但无 page');
  await page.waitForFunction(
    () => Boolean((window as unknown as { __qx?: unknown }).__qx),
    undefined,
    { timeout: 30_000 },
  );
  return { browser, page };
}

/** 应用内导航(侧栏 keep-alive)。 */
async function nav(page: Page, id: string): Promise<void> {
  await page.locator(`[data-testid="nav-${id}"]`).click();
}

/** 读 pc_state.json(存在时)。 */
function readState(): Record<string, unknown> {
  const file = path.join(RESULTS, 'pc_state.json');
  try {
    return JSON.parse(fs.readFileSync(file, 'utf8')) as Record<string, unknown>;
  } catch {
    return {};
  }
}

function writeState(patch: Record<string, unknown>): void {
  const file = path.join(RESULTS, 'pc_state.json');
  const next = { ...readState(), ...patch };
  fs.writeFileSync(file, JSON.stringify(next, null, 2), 'utf8');
}

async function smoke(): Promise<string> {
  const { browser, page } = await attach();
  const title = await page.title();
  const url = page.url();
  const qx = await page.evaluate(
    () => Boolean((window as unknown as { __qx?: unknown }).__qx),
  );
  await page.screenshot({ path: path.join(SHOTS, 'smoke.png') });
  console.log(
    JSON.stringify({ ok: true, title, url, __qx: qx, browser: browser.version() }),
    null,
    2,
  );
  await browser.close();
  return 'smoke PASS';
}

/** TC-01:远程页 → 生成配对码 → pairUrl + QR canvas。 */
async function tc01(): Promise<string> {
  const { browser, page } = await attach();
  await nav(page, 'remote');

  // 「生成配对码」仅 serverStatus online 时 enabled;等它可点(≤30s)。
  const pairBtn = page.locator('button', { hasText: '生成配对码' }).first();
  await pairBtn.waitFor({ state: 'visible', timeout: 15_000 });
  await page
    .waitForFunction(
      () => {
        const btn = [...document.querySelectorAll('button')].find((b) =>
          (b.textContent ?? '').includes('生成配对码'),
        );
        return Boolean(btn && !btn.hasAttribute('disabled'));
      },
      undefined,
      { timeout: 30_000 },
    )
    .catch(() => {
      throw new Error('「生成配对码」30s 内未 enabled(serverStatus 未 online?)');
    });

  await pairBtn.click();

  // 出码卡片:p.break-all 携带 pairUrl;qianxun://pair 或 /qx-pair?code=。
  // 关键:旧出码卡片可能仍挂在 DOM(上一次的码未失效前不会消失),所以
  // 等待条件必须是「code 与上一次不同」——否则瞬间命中旧码。
  const oldCode = (readState() as { code?: string }).code ?? '';
  await page.waitForFunction(
    (old: string) =>
      [...document.querySelectorAll('p')].some((p) => {
        const t = p.textContent ?? '';
        if (!(t.includes('qianxun://pair') || t.includes('/qx-pair?code='))) return false;
        const c = /[?&]code=([0-9A-Fa-f]+)/.exec(t)?.[1] ?? '';
        return c !== '' && c !== old;
      }),
    oldCode,
    { timeout: 20_000 },
  );
  const pairInfo = await page.evaluate(() => {
    const p = [...document.querySelectorAll('p')].find((el) => {
      const t = el.textContent ?? '';
      return t.includes('qianxun://pair') || t.includes('/qx-pair?code=');
    });
    const text = p?.textContent ?? '';
    const code = /[?&]code=([0-9A-Fa-f]+)/.exec(text)?.[1] ?? '';
    return { pairUrl: text, code };
  });
  if (!pairInfo.pairUrl || !pairInfo.code) {
    throw new Error(`pairUrl 解析失败:${JSON.stringify(pairInfo)}`);
  }

  // QR canvas(页面可见区唯一 canvas;出码卡片内)。
  const canvas = page.locator('canvas:visible').first();
  await canvas.waitFor({ state: 'visible', timeout: 10_000 });
  const qrPng = path.join(RESULTS, 'pc_pair_qr.png');
  await canvas.screenshot({ path: qrPng });
  const qrBytes = fs.statSync(qrPng).size;

  // DOM 层确认 canvas 真的画了二维码(非空白)。
  const painted = await page.evaluate(() => {
    const el = document.querySelector('canvas');
    if (!(el instanceof HTMLCanvasElement)) return 0;
    try {
      return (el.toDataURL('image/png') as string).length;
    } catch {
      return -1;
    }
  });

  await page.screenshot({ path: path.join(SHOTS, 'tc01_remote_pair.png') });

  const ts = Date.now();
  writeState({
    pairUrl: pairInfo.pairUrl,
    code: pairInfo.code,
    qrPng,
    qrBytes,
    dataUrlLen: painted,
    ts,
    browser: browser.version(),
  });
  console.log(
    JSON.stringify(
      {
        ok: true,
        pairUrl: pairInfo.pairUrl,
        code: pairInfo.code,
        qrBytes,
        dataUrlLen: painted,
        qrPng,
      },
      null,
      2,
    ),
  );
  await browser.close();
  return 'tc01 PASS';
}

/** TC-04:读「已配对设备(服务器级)」与 fleet(其它实例)。 */
async function tc04(): Promise<string> {
  const { browser, page } = await attach();
  await nav(page, 'remote');
  await page.waitForTimeout(1_000);
  const info = await page.evaluate(() => {
    // 注意:evaluate 内不要定义任何具名函数(含 const 箭头)——esbuild
    // keepNames 注入 __name,序列化到浏览器后 ReferenceError。全表达式内联。
    const text = document.body.innerText;
    const i1 = text.indexOf('已配对设备（服务器级，所有实例共用）');
    const i2 = text.indexOf('同服务器的其它实例');
    return {
      hasServerSection: text.includes('主通道'),
      devices: i1 < 0 ? [] : text.slice(i1, i1 + 400).split('\n').slice(1, 8),
      fleet: i2 < 0 ? [] : text.slice(i2, i2 + 400).split('\n').slice(1, 8),
    };
  });
  await page.screenshot({ path: path.join(SHOTS, 'tc04_fleet.png') });
  writeState({ fleetRead: info, fleetTs: Date.now() });
  console.log(JSON.stringify(info, null, 2));
  await browser.close();
  return 'tc04 PASS';
}

/** TC-11:读远程同步状态(徽章/游标/最近报告)。 */
async function tc11(): Promise<string> {
  const { browser, page } = await attach();
  await nav(page, 'remote');
  await page.waitForTimeout(1_000);
  const info = await page.evaluate(() => {
    const text = document.body.innerText;
    const idx = text.indexOf('远程同步（笔记 / AGENTS.md / skills）');
    const section = idx < 0 ? '' : text.slice(idx, idx + 500);
    return {
      present: idx >= 0,
      section: section.split('\n').slice(0, 14),
    };
  });
  await page.screenshot({ path: path.join(SHOTS, 'tc11_sync.png') });
  writeState({ syncRead: info, syncTs: Date.now() });
  console.log(JSON.stringify(info, null, 2));
  await browser.close();
  return 'tc11 PASS';
}

/** 确保笔记页可用(必要时初始化 vault);返回列表过滤输入框出现。 */
async function ensureNotes(page: Page): Promise<void> {
  await nav(page, 'notes');
  const initBtn = page.locator('button', { hasText: '初始化笔记库' });
  if (await initBtn.isVisible({ timeout: 3_000 }).catch(() => false)) {
    await initBtn.click();
    await initBtn.waitFor({ state: 'detached', timeout: 15_000 });
  }
  await page
    .locator('button[title="新建笔记"]')
    .waitFor({ state: 'visible', timeout: 15_000 });
}

/** CodeMirror 正文(当前打开笔记)。 */
async function cmText(page: Page): Promise<string> {
  return page.locator('.cm-content').first().innerText();
}

async function writeBody(page: Page, text: string): Promise<void> {
  await page.locator('.cm-content').first().click();
  // CM6:insertText 走原生输入事件,比 fill 对受控编辑器更安全。
  await page.keyboard.insertText(text);
}

/** 点工具栏「保存」并等 dirty 徽标消失。 */
async function saveNote(page: Page): Promise<void> {
  // 注意:App.svelte 对访问过的页不卸载(hidden 切换),远程页的
  // 「保存并连接」会先于笔记页按钮命中 hasText('保存')——必须限 :visible。
  await page.locator('button:visible', { hasText: '保存' }).first().click();
  await page
    .locator('span', { hasText: '未保存' }).first()
    .waitFor({ state: 'detached', timeout: 15_000 })
    .catch(() => {});
  await page.waitForTimeout(500);
}

/** TC-05a:建笔记(标题 E2E-PC-<ts>,正文带标记)并保存。 */
async function tc05Create(): Promise<string> {
  const { browser, page } = await attach();
  await ensureNotes(page);
  const ts = Date.now();
  const title = `E2E-PC-${ts}`;
  const body = `E2E-PC-<ts> 正文标记:${title}\n来自 PC CDP 自动化(e2e/pc_cdp.ts tc05-create)。`;

  await page.locator('button[title="新建笔记"]').click();
  const dialog = page.locator('[role="dialog"]');
  await dialog.waitFor({ state: 'visible', timeout: 10_000 });
  await dialog.locator('input').first().fill(title);
  await dialog.locator('button.qx-btn-primary').click();

  // 编辑器载入(标题 input 反映新标题)。
  const titleInput = page.locator('input[placeholder="标题"]');
  await titleInput.waitFor({ state: 'visible', timeout: 10_000 });
  await page.waitForFunction(
    (want) =>
      (
        document.querySelector('input[placeholder="标题"]') as HTMLInputElement | null
      )?.value === want,
    title,
    { timeout: 10_000 },
  );

  await writeBody(page, body);
  await saveNote(page);

  const readBack = await cmText(page);
  const listed = await page
    .locator('aside button', { hasText: title })
    .first()
    .isVisible({ timeout: 10_000 })
    .catch(() => false);
  await page.screenshot({ path: path.join(SHOTS, 'tc05_create.png') });

  const ok = readBack.includes(title) && listed;
  writeState({ noteTitle: title, noteBody: body, noteTs: ts });
  console.log(
    JSON.stringify({ ok, title, listed, bodyLen: readBack.length }, null, 2),
  );
  await browser.close();
  if (!ok) throw new Error('tc05-create 校验失败(正文/列表)');
  return 'tc05-create PASS';
}

/** TC-05b:读回(按 state 的标题打开,比对正文)。 */
async function tc05Read(): Promise<string> {
  const { browser, page } = await attach();
  await ensureNotes(page);
  const want = String(readState().noteTitle ?? '');
  if (!want) throw new Error('pc_state.json 无 noteTitle(先跑 tc05-create)');
  const item = page.locator('aside button', { hasText: want }).first();
  await item.waitFor({ state: 'visible', timeout: 15_000 });
  await item.click();
  await page.waitForFunction(
    (t) =>
      (
        document.querySelector('input[placeholder="标题"]') as HTMLInputElement | null
      )?.value === t,
    want,
    { timeout: 10_000 },
  );
  const body = await cmText(page);
  const expect = String(readState().noteBody ?? '');
  await page.screenshot({ path: path.join(SHOTS, 'tc05_read.png') });
  const ok = body.trim() === expect.trim();
  console.log(JSON.stringify({ ok, title: want, bodyLen: body.length }, null, 2));
  await browser.close();
  if (!ok) throw new Error('tc05-read 正文与 state 不一致');
  return 'tc05-read PASS';
}

/** TC-05c:改(追加一行)保存再读。 */
async function tc05Update(): Promise<string> {
  const { browser, page } = await attach();
  await ensureNotes(page);
  const want = String(readState().noteTitle ?? '');
  if (!want) throw new Error('pc_state.json 无 noteTitle(先跑 tc05-create)');
  const item = page.locator('aside button', { hasText: want }).first();
  await item.waitFor({ state: 'visible', timeout: 15_000 });
  await item.click();
  await page.waitForFunction(
    (t) =>
      (
        document.querySelector('input[placeholder="标题"]') as HTMLInputElement | null
      )?.value === t,
    want,
    { timeout: 10_000 },
  );
  const patch = `\nUPDATE-${Date.now()}:PC 侧追加行(乐观并发 expectedUpdated 生效路径)。`;
  await writeBody(page, patch);
  await saveNote(page);
  const body = await cmText(page);
  const ok = body.includes(patch.trim());
  writeState({ notePatch: patch.trim() });
  await page.screenshot({ path: path.join(SHOTS, 'tc05_update.png') });
  console.log(JSON.stringify({ ok, appended: patch.trim() }, null, 2));
  await browser.close();
  if (!ok) throw new Error('tc05-update 追加未落盘');
  return 'tc05-update PASS';
}

/** TC-05d:删(入 .trash)并验证列表无。 */
async function tc05Delete(): Promise<string> {
  const { browser, page } = await attach();
  await ensureNotes(page);
  const want = String(readState().noteTitle ?? '');
  if (!want) throw new Error('pc_state.json 无 noteTitle(先跑 tc05-create)');
  const item = page.locator('aside button', { hasText: want }).first();
  await item.waitFor({ state: 'visible', timeout: 15_000 });
  await item.click();
  await page.waitForTimeout(300);
  await page.locator('button', { hasText: '删除' }).first().click();
  const dialog = page.locator('[role="dialog"]');
  await dialog.waitFor({ state: 'visible', timeout: 10_000 });
  await dialog.locator('button', { hasText: '删除' }).first().click();
  await dialog.waitFor({ state: 'detached', timeout: 15_000 });
  await page.waitForTimeout(600);
  const gone = await page
    .locator('aside button', { hasText: want })
    .count()
    .then((n) => n === 0);
  await page.screenshot({ path: path.join(SHOTS, 'tc05_delete.png') });
  console.log(JSON.stringify({ ok: gone, title: want }, null, 2));
  await browser.close();
  if (!gone) throw new Error('tc05-delete 后列表仍可见');
  return 'tc05-delete PASS';
}

/** TC-09r:读信箱面板(features 含 mailbox 才渲染;收件列表)。 */
async function tc09Read(): Promise<string> {
  const { browser, page } = await attach();
  await nav(page, 'remote');
  const box = page.locator('p', { hasText: '信箱（投递给其它实例' }).first();
  const rendered = await box.isVisible({ timeout: 10_000 }).catch(() => false);
  if (!rendered) {
    await page.screenshot({ path: path.join(SHOTS, 'tc09_read.png') });
    console.log(
      JSON.stringify({ rendered: false, reason: 'features 无 mailbox 或未 online' }, null, 2),
    );
    await browser.close();
    return 'tc09-read FAIL(面板未渲染)';
  }
  await page.waitForTimeout(800);
  const info = await page.evaluate(() => {
    const text = document.body.innerText;
    const i = text.indexOf('信箱（投递给其它实例');
    const seg = i < 0 ? '' : text.slice(i, i + 600);
    return {
      empty: seg.includes('还没有收到信'),
      lines: seg.split('\n').slice(0, 12),
    };
  });
  await page.screenshot({ path: path.join(SHOTS, 'tc09_read.png') });
  writeState({ mailboxRead: info, mailboxTs: Date.now() });
  console.log(JSON.stringify(info, null, 2));
  await browser.close();
  return 'tc09-read PASS';
}

/** TC-09s:发信(依赖 fleet peers;fleet Rust 侧未实现则明确 FAIL)。 */
async function tc09Send(): Promise<string> {
  const { browser, page } = await attach();
  await nav(page, 'remote');
  const write = page.locator('button', { hasText: '写一封' }).first();
  await write.waitFor({ state: 'visible', timeout: 10_000 });
  await write.click();
  const select = page.locator('select.qx-input').first();
  await select.waitFor({ state: 'visible', timeout: 10_000 });
  const options = await select.locator('option').allTextContents();
  // option[0] = 禁用的「选择…」占位;peers 空 → 无可投目标。
  if (options.length <= 1) {
    await page.screenshot({ path: path.join(SHOTS, 'tc09_send.png') });
    console.log(
      JSON.stringify(
        {
          ok: false,
          reason: 'fleet peers 空——online.rs 未实现 fleet 快照(R5 Rust 侧归 notes-analyst),发件链路被堵',
          options,
        },
        null,
        2,
      ),
    );
    await browser.close();
    return 'tc09-send FAIL(依赖 fleet 未实现)';
  }
  const ts = Date.now();
  await select.selectOption({ index: 1 });
  await page.locator('textarea.qx-input').first().fill(`E2E-MAIL-${ts}:PC 发信验证`);
  await page.locator('button', { hasText: '投递' }).first().click();
  await page.waitForTimeout(1_500);
  const feedback = await page.evaluate(() => {
    const el = [...document.querySelectorAll('span')].find((s) => {
      const cls = s.className ?? '';
      const t = s.textContent ?? '';
      return (t.includes('已投递') || cls.includes('text-danger')) && t.length < 80;
    });
    return el?.textContent ?? '';
  });
  await page.screenshot({ path: path.join(SHOTS, 'tc09_send.png') });
  console.log(JSON.stringify({ feedback, ts }, null, 2));
  await browser.close();
  return 'tc09-send 已执行(看反馈)';
}

/** 打开指定标题的笔记并等编辑器就绪(返回正文读函数)。 */
async function openNote(page: Page, want: string): Promise<void> {
  const item = page.locator('aside button', { hasText: want }).first();
  await item.waitFor({ state: 'visible', timeout: 15_000 });
  await item.click();
  await page.waitForFunction(
    (t) =>
      (
        document.querySelector('input[placeholder="标题"]') as HTMLInputElement | null
      )?.value === t,
    want,
    { timeout: 10_000 },
  );
}

/** 立即同步并返回 RemoteSyncStatus(经前端 IPC 封装)。 */
async function syncNow(page: Page) {
  return page.evaluate(async () => {
    const s = await (window as any).__qx.call('sync_remote_now');
    return {
      state: s.state,
      lastError: s.lastError,
      cursor: s.cursor,
      report: s.lastReport,
    };
  });
}

/** TC-07a:建冲突实验笔记(V1)并推服务端。 */
async function tc07Prep(): Promise<string> {
  const { browser, page } = await attach();
  await ensureNotes(page);
  const ts = Date.now();
  const title = `TC7Conflict-${ts}`;
  const v1 = `V1 本地初始版本(${title})\n`;
  await page.locator('button[title="新建笔记"]').click();
  const dialog = page.locator('[role="dialog"]');
  await dialog.waitFor({ state: 'visible', timeout: 10_000 });
  await dialog.locator('input').first().fill(title);
  await dialog.locator('button.qx-btn-primary').click();
  await page.waitForFunction(
    (want) =>
      (
        document.querySelector('input[placeholder="标题"]') as HTMLInputElement | null
      )?.value === want,
    title,
    { timeout: 10_000 },
  );
  await writeBody(page, v1);
  await saveNote(page);
  const st = await syncNow(page);
  const pushed = st.report?.pushed ?? 0;
  await page.screenshot({ path: path.join(SHOTS, 'tc07_prep.png') });
  writeState({ tc7Title: title, tc7Ts: ts });
  console.log(JSON.stringify({ title, pushed, state: st.state, lastError: st.lastError }, null, 2));
  await browser.close();
  if (pushed < 1) throw new Error(`tc07-prep V1 未推服务端(pushed=${pushed})`);
  return 'tc07-prep PASS';
}

/** TC-07b:本地改 V3→同步→等 localConflicts(另一端 V2 由 python 注入)。 */
async function tc07Edit(): Promise<string> {
  const { browser, page } = await attach();
  await ensureNotes(page);
  const want = String(readState().tc7Title ?? '');
  if (!want) throw new Error('pc_state.json 无 tc7Title(先跑 tc07-prep)');
  await openNote(page, want);
  const v3 = `V3 PC 第二版(${Date.now()})`;
  await writeBody(page, `\n${v3}\n`);
  await saveNote(page);
  const st = await syncNow(page);
  writeState({ tc7Report: st, tc7V3: v3 });
  await page.screenshot({ path: path.join(SHOTS, 'tc07_edit.png') });
  console.log(JSON.stringify(st, null, 2));
  await browser.close();
  return 'tc07-edit 已执行(看 report)';
}

/** TC-08:>256KiB 大笔记经 blob 通道往返(推侧验证)。 */
async function tc08(): Promise<string> {
  const { browser, page } = await attach();
  await ensureNotes(page);
  const ts = Date.now();
  const title = `TC8Big-${ts}`;
  const big = '大内容重复块。'.repeat(60_000); // ≈420KB UTF-8,超 256KiB 内联阈
  await page.locator('button[title="新建笔记"]').click();
  const dialog = page.locator('[role="dialog"]');
  await dialog.waitFor({ state: 'visible', timeout: 10_000 });
  await dialog.locator('input').first().fill(title);
  await dialog.locator('button.qx-btn-primary').click();
  await page.waitForFunction(
    (want) =>
      (
        document.querySelector('input[placeholder="标题"]') as HTMLInputElement | null
      )?.value === want,
    title,
    { timeout: 10_000 },
  );
  await writeBody(page, big);
  await saveNote(page);
  const st = await syncNow(page);
  const pushed = st.report?.pushed ?? 0;
  await page.screenshot({ path: path.join(SHOTS, 'tc08_big.png') });
  writeState({ tc8Title: title, tc8Bytes: big.length, tc8Report: st });
  console.log(
    JSON.stringify(
      { title, bytes: big.length, pushed, state: st.state, lastError: st.lastError },
      null,
      2,
    ),
  );
  await browser.close();
  if (st.lastError) throw new Error(`tc08 同步报错:${st.lastError}`);
  if (pushed < 1) throw new Error(`tc08 大笔记未推(pushed=${pushed})`);
  return 'tc08 PASS';
}

/** TC-06 反向复验:同步后手机笔记应落盘 .md 且 NotesPage 可见+sha256 一致。 */
async function tc06Verify(): Promise<string> {
  const { browser, page } = await attach();
  // 手机笔记正文标记串(实测 32B:"marker from tablet 1794618599783")。
  const wantBody = 'marker from tablet 1794618599783';
  const wantSha = '913543c250cbafae12d9a4ad12f0277ae43af9cf9c7dbbdc74e97b982bc26f0e';

  // 1. 触发同步,读状态(上下文偶发被页面刷新销毁,失败重试一次)。
  try {
    await syncNow(page);
  } catch {
    await page.waitForTimeout(1500);
    await syncNow(page);
  }

  // 2. vault 扫 *.md 找标题含 wantId 的文件,算 sha256(node crypto)。
  const fs = await import('node:fs');
  const path = await import('node:path');
  const { createHash } = await import('node:crypto');
  const home = process.env.USERPROFILE ?? '';
  const settings = JSON.parse(
    fs.readFileSync(path.join(home, '.qianxun_dev', 'settings.json'), 'utf-8'),
  ) as { notes?: { vaultDir?: string } };
  const vault = settings.notes?.vaultDir;
  if (!vault) return `FAIL: settings 无 notes.vaultDir`;
  let landed: string | null = null;
  let sha = '';
  let bodyHasId = false;
  for (const name of fs.readdirSync(vault)) {
    if (!name.toLowerCase().endsWith('.md')) continue;
    const buf = fs.readFileSync(path.join(vault, name));
    // 存量迁移规范名 = <serverId>.md(title 缺失回退),识别靠内容含标记串。
    if (!buf.toString('utf-8').includes(wantBody)) continue;
    landed = name;
    sha = createHash('sha256').update(buf).digest('hex');
    bodyHasId = true;
    break;
  }
  if (!landed) {
    // 兜底:列出全部 md 便于诊断。
    const all = fs.readdirSync(vault).filter((n) => n.endsWith('.md')).slice(0, 30);
    return `FAIL: vault(${vault}) 未找到内容含 ${wantBody} 的 .md;现有:${all.join(', ')}`;
  }
  const shaOk = sha === wantSha;

  // 3. NotesPage 列表可见性(应用内导航)。存量文件无 frontmatter,
  // 列表标题=文件名 stem=nmwfpkz0j61e0z000;兜底再试标记串。
  await page.locator('[data-testid="nav-notes"]').click();
  await page.waitForSelector('button[title="新建笔记"]', { timeout: 10_000 });
  const listHit =
    (await page
      .locator('aside button:has-text("nmwfpkz0j61e0z000")')
      .first()
      .isVisible()
      .catch(() => false)) ||
    (await page
      .locator(`aside button:has-text("${wantId}")`)
      .first()
      .isVisible()
      .catch(() => false));

  await browser.close();
  const verdict =
    shaOk && listHit && bodyHasId
      ? 'PASS'
      : `FAIL(shaOk=${shaOk} listVisible=${listHit} bodyHasId=${bodyHasId})`;
  return `${verdict}: ${landed} sha=${sha.slice(0, 8)}… 期望=${wantSha.slice(0, 8)}…`;
}

async function main(): Promise<void> {
  const cmd = process.argv[2] ?? 'smoke';
  const table: Record<string, () => Promise<string>> = {
    smoke,
    tc01,
    tc04,
    tc11,
    'tc05-create': tc05Create,
    'tc05-read': tc05Read,
    'tc05-update': tc05Update,
    'tc05-delete': tc05Delete,
    'tc06-verify': tc06Verify,
    'tc07-prep': tc07Prep,
    'tc07-edit': tc07Edit,
    tc08,
    'tc09-read': tc09Read,
    'tc09-send': tc09Send,
  };
  const run = table[cmd];
  if (!run) {
    console.error(`未知子命令:${cmd}(可用:${Object.keys(table).join('/')})`);
    process.exit(2);
  }
  const verdict = await run();
  console.log(`[pc_cdp] ${verdict}`);
  process.exit(0);
}

void main().catch((cause) => {
  console.error('[pc_cdp] FAIL:', cause instanceof Error ? cause.message : cause);
  process.exit(1);
});
