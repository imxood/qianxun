import { chromium } from 'playwright';

const browser = await chromium.connectOverCDP('http://127.0.0.1:10222');
const page = browser.contexts()[0].pages().find((p) => p.url().includes('localhost:5190'));
if (!page) throw new Error('未找到千寻页面');
await page.waitForFunction('!!window.__qx', { timeout: 15000 });

const before = await page.evaluate(() => window.__qx.call('sync_remote_status'));
console.log('before:', JSON.stringify(before));
const after = await page.evaluate(() => window.__qx.call('sync_remote_now'));
console.log('after_now:', JSON.stringify(after));
const final = await page.evaluate(() => window.__qx.call('sync_remote_status'));
console.log('final:', JSON.stringify(final));
await browser.close();
