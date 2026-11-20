import { describe, expect, it } from 'vitest';
import { renderMarkdown, safeHref } from './markdown';

describe('safeHref', () => {
  it('放行 http(s)/站内路径/锚点/mailto', () => {
    expect(safeHref('https://example.com')).toBe(true);
    expect(safeHref('http://example.com')).toBe(true);
    expect(safeHref('/console/api/blobs/abc')).toBe(true);
    expect(safeHref('#section')).toBe(true);
    expect(safeHref('mailto:a@example.com')).toBe(true);
  });

  it('拒绝 javascript:/data:/协议相对外链', () => {
    expect(safeHref('javascript:alert(1)')).toBe(false);
    expect(safeHref('JaVaScRiPt:alert(1)')).toBe(false);
    expect(safeHref('data:text/html,x')).toBe(false);
    expect(safeHref('//evil.com')).toBe(false);
    expect(safeHref('/\\evil.com')).toBe(false);
    expect(safeHref('vbscript:x')).toBe(false);
  });
});

describe('renderMarkdown', () => {
  it('基础语法正常渲染', () => {
    expect(renderMarkdown('**粗体**')).toContain('<strong>粗体</strong>');
    expect(renderMarkdown('# 标题')).toContain('<h1>标题</h1>');
    const list = renderMarkdown('- a\n- b');
    expect(list).toContain('<ul>');
    expect(list).toContain('<li>a</li>');
  });

  it('原始 HTML 转义为可见文本，不执行', () => {
    const html = renderMarkdown('<script>alert(1)</script>');
    expect(html).not.toContain('<script>');
    expect(html).toContain('&lt;script&gt;');
    const inline = renderMarkdown('a <b onmouseover="x">c</b> d');
    expect(inline).not.toContain('<b ');
    expect(inline).toContain('&lt;b');
  });

  it('危险链接中和为纯文本，安全链接带 noopener', () => {
    const bad = renderMarkdown('[点我](javascript:alert(1))');
    expect(bad).not.toContain('<a ');
    expect(bad).toContain('点我');
    const good = renderMarkdown('[文档](https://example.com)');
    expect(good).toContain('<a href="https://example.com"');
    expect(good).toContain('rel="noopener noreferrer"');
  });

  it('图片：站内 blob 地址保留，危险地址只留替代文本', () => {
    const ok = renderMarkdown('![截图](/console/api/blobs/abc123)');
    expect(ok).toContain('<img src="/console/api/blobs/abc123"');
    // 0×0 塌陷 + lazy = 永不加载（真机抽查缺陷），故禁 lazy 且给自适应尺寸。
    expect(ok).not.toContain('loading="lazy"');
    expect(ok).toContain('max-width:100%');
    const bad = renderMarkdown('![x](javascript:alert(1))');
    expect(bad).not.toContain('<img');
    expect(bad).toContain('x');
  });

  it('属性里的引号被转义，无法 breakout', () => {
    const html = renderMarkdown('![a"b](/console/api/blobs/x)');
    expect(html).toContain('alt="a&quot;b"');
    expect(html).not.toContain('alt="a"b"');
  });
});
