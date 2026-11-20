/** Markdown 预览渲染（marked 已在根依赖，不另装包）。
 *  笔记正文可能来自任何同步客户端，按不可信输入处理：
 *  原始 HTML 转义为可见文本；javascript:/data:/协议相对外链一律中和。 */

import { marked } from 'marked';

function escapeHtml(raw: string): string {
  return raw
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&#39;');
}

/** 只放行 http(s)、站内相对路径、锚点、mailto；拒绝 javascript:/data: 与 // 外链。 */
export function safeHref(href: string): boolean {
  if (/^(https?:\/\/|#|mailto:)/i.test(href)) return true;
  return href.startsWith('/') && !href.startsWith('//') && !href.startsWith('/\\');
}

marked.use({
  renderer: {
    html({ text }) {
      return escapeHtml(text);
    },
    link({ href, title, tokens }) {
      const text = this.parser.parseInline(tokens);
      if (!safeHref(href)) return text;
      const t = title ? ` title="${escapeHtml(title)}"` : '';
      return `<a href="${escapeHtml(href)}"${t} target="_blank" rel="noopener noreferrer">${text}</a>`;
    },
    image({ href, title, text }) {
      if (!safeHref(href)) return escapeHtml(text);
      const t = title ? ` title="${escapeHtml(title)}"` : '';
      // ⛔ 不用 loading="lazy"：未加载的 img 无固有尺寸会塌成 0×0，
      // lazy 判定「不在视口」永不发起请求（2026-11-17 真机抽查实测）。
      return `<img src="${escapeHtml(href)}" alt="${escapeHtml(text)}"${t} style="max-width:100%;height:auto" />`;
    },
  },
});

export function renderMarkdown(body: string): string {
  return marked.parse(body, { async: false });
}
