import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { EngineRequest } from './index.ts';
import { resolveEngine } from './index.ts';
import { duckduckgoProvider, executeDuckDuckGo, parseDuckDuckGoResults } from './duckduckgo.ts';

// Mock DNS so the engine can be exercised offline: the transport pins the
// socket to the address the guard validated, and the guard needs an answer.
const { lookupMock } = vi.hoisted(() => ({ lookupMock: vi.fn() }));
vi.mock('dns/promises', () => ({ lookup: lookupMock }));

beforeEach(() => {
  lookupMock.mockReset();
  lookupMock.mockResolvedValue([{ address: '93.184.216.34', family: 4 }]);
});

/** One html-template result, as DuckDuckGo serves it. */
const HTML_PAGE = `
<html><body>
  <div class="result">
    <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fone&amp;rut=abc">First <b>hit</b></a>
    <a class="result__snippet" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fone">A snippet with &amp; an entity</a>
  </div>
  <div class="result">
    <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fother.example%2Ftwo">Second hit</a>
    <a class="result__snippet" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fother.example%2Ftwo">Second snippet</a>
  </div>
</body></html>`;

/** One lite-template result, as DuckDuckGo serves it (single-quoted classes). */
const LITE_PAGE = `
<html><body>
  <a rel="nofollow" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Flite.example%2Fone" class='result-link'>Lite hit</a>
  <td class='result-snippet'>Lite snippet</td>
</body></html>`;

describe('parseDuckDuckGoResults', () => {
  it('reads the html template, restoring the real URL behind the redirect', () => {
    const items = parseDuckDuckGoResults(HTML_PAGE);
    expect(items).toHaveLength(2);
    expect(items[0]).toEqual({
      title: 'First hit',
      url: 'https://example.com/one',
      snippet: 'A snippet with & an entity',
      source: 'example.com',
    });
    expect(items[1]?.url).toBe('https://other.example/two');
  });

  it('reads the lite template as well', () => {
    // The two pages come from different templates. One scanner has to speak
    // both, or a change on one page silently returns nothing.
    const items = parseDuckDuckGoResults(LITE_PAGE);
    expect(items).toHaveLength(1);
    expect(items[0]).toEqual({
      title: 'Lite hit',
      url: 'https://lite.example/one',
      snippet: 'Lite snippet',
      source: 'lite.example',
    });
  });

  it('drops the advertisement links that stay on DuckDuckGo itself', () => {
    const page = `
      <a class="result__a" href="//duckduckgo.com/y.js?ad=1">Ad</a>
      <a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Freal.example%2Fpage">Real</a>`;
    const items = parseDuckDuckGoResults(page);
    expect(items.map((item) => item.url)).toEqual(['https://real.example/page']);
  });

  it('stops at the requested number of results', () => {
    expect(parseDuckDuckGoResults(HTML_PAGE, 1)).toHaveLength(1);
  });

  it('returns nothing for a page without results', () => {
    expect(parseDuckDuckGoResults('<html><body>no hits here</body></html>')).toEqual([]);
  });
});

describe('the duckduckgo engine registration', () => {
  it('answers to both its name and its short alias', () => {
    expect(resolveEngine('duckduckgo')?.name).toBe('duckduckgo');
    expect(resolveEngine('ddg')?.name).toBe('duckduckgo');
  });

  it('is always available, because it needs nothing installed', () => {
    expect(duckduckgoProvider.isAvailable({}, {}, 'search')).toBe(true);
    expect(duckduckgoProvider.roles).toContain('search');
  });
});

/** Mock the transport with one HTML page per request, in call order. */
function mockPages(pages: Array<{ html: string; status?: number }>) {
  const calls: Array<{ url: string; userAgent: string }> = [];
  let index = 0;
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string, init: { headers?: Record<string, string> }) => {
      calls.push({ url: String(url), userAgent: init?.headers?.['user-agent'] ?? '' });
      const page = pages[Math.min(index, pages.length - 1)];
      index += 1;
      return new Response(page.html, {
        status: page.status ?? 200,
        headers: { 'content-type': 'text/html; charset=utf-8' },
      });
    }),
  );
  return calls;
}

function request(overrides: Partial<EngineRequest> = {}): EngineRequest {
  return {
    mode: 'search',
    query: 'qx websearch',
    settings: {},
    ...overrides,
  } as EngineRequest;
}

describe('executeDuckDuckGo', () => {
  it('returns the ranked results of the query', async () => {
    const calls = mockPages([{ html: HTML_PAGE }]);
    const output = await executeDuckDuckGo(request());
    const result = output.result as { items: Array<{ url: string }>; summary: string };
    expect(result.items).toHaveLength(2);
    expect(result.summary).toContain('2 results');
    expect(output.meta?.usage).toEqual({ resultCount: 2 });
    // The endpoint answers browsers; anything else gets a challenge page.
    expect(calls[0]?.userAgent).toMatch(/Mozilla\/5\.0/);
  });

  it('falls back to the lite page when the html page returns nothing', async () => {
    const calls = mockPages([{ html: '<html><body></body></html>' }, { html: LITE_PAGE }]);
    const output = await executeDuckDuckGo(request());
    const result = output.result as { items: Array<{ url: string }> };
    expect(result.items[0]?.url).toBe('https://lite.example/one');
    expect(calls[0]?.url).toContain('html.duckduckgo.com');
    expect(calls[1]?.url).toContain('lite.duckduckgo.com');
  });

  it('reports a bot challenge instead of pretending the query found nothing', async () => {
    mockPages([{ html: '<html><body>anomaly detected</body></html>', status: 202 }]);
    await expect(executeDuckDuckGo(request())).rejects.toThrow(/bot challenge/);
  });

  it('says so plainly when the query really has no result', async () => {
    mockPages([{ html: '<html><body></body></html>' }]);
    const output = await executeDuckDuckGo(request());
    const result = output.result as { items: unknown[]; uncertainty: string[] };
    expect(result.items).toEqual([]);
    expect(result.uncertainty.join(' ')).toMatch(/no result/i);
  });

  it('refuses to fetch a page: it only searches', async () => {
    await expect(executeDuckDuckGo(request({ mode: 'fetch' }))).rejects.toThrow(/only searches/);
  });
});
