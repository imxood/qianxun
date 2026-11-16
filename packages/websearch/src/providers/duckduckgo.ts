// DuckDuckGo (https://duckduckgo.com) as a keyless web search engine.
//
// Why this engine exists: every other search engine in the chain needs either
// an API key or a cloud account with a credit meter. When the keyless free
// tier of such a cloud engine runs out of credits (HTTP 429), a zero-config
// engine is the only thing left that can still answer. DuckDuckGo's public
// HTML search page needs no key, no signup, and no credit.
//
// Two endpoints, one engine: html.duckduckgo.com is the primary and
// lite.duckduckgo.com is the backup. The two pages are rendered from different
// templates, so a markup change on one does not blind the other.
//
// One constraint shapes the whole file: the endpoint answers browsers. Any
// other user agent gets HTTP 202 and a challenge page with zero results. The
// engine therefore sends a browser user agent, and it borrows the local
// fetcher's transport, which keeps the SSRF guard, the proxy support, and the
// body caps this project already trusts.
import { decodeHtmlEntities, normalizeWhitespace } from './http/htmlExtract.ts';
import { runFetch } from './httpFetch.ts';
import { resolveEndpoint } from './endpoint.ts';
import type { EngineRequest, EngineOutput, SearchEngine } from './index.ts';

const DEFAULT_LIMIT = 10;
const MAX_LIMIT = 30;
const DUCKDUCKGO_DEFAULT_BASE = 'https://html.duckduckgo.com';
const DUCKDUCKGO_LITE_BASE = 'https://lite.duckduckgo.com';
const DUCKDUCKGO_PATH = '/html/';
const DUCKDUCKGO_LITE_PATH = '/lite/';
const DUCKDUCKGO_HOST = 'duckduckgo.com';

// DuckDuckGo answers a browser, not a bot. Anything else is answered with an
// HTTP 202 challenge page that carries no results.
const BROWSER_USER_AGENT =
  'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36';

/** One ranked DuckDuckGo result, in the shape every search engine returns. */
export interface DuckDuckGoItem {
  title: string;
  url: string;
  snippet: string;
  /** The result site's hostname, so a reader can see the domain at a glance. */
  source?: string;
}

const ATTRIBUTE_PATTERN =
  /([a-zA-Z_:][-a-zA-Z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+))/g;

/** The attributes of one opening tag, lowercased names, first value wins. */
function readAttributes(tagBody: string): Record<string, string> {
  const attributes: Record<string, string> = {};
  ATTRIBUTE_PATTERN.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = ATTRIBUTE_PATTERN.exec(tagBody)) !== null) {
    const name = match[1].toLowerCase();
    if (name in attributes) {
      continue;
    }
    attributes[name] = match[2] ?? match[3] ?? match[4] ?? '';
  }
  return attributes;
}

/** The markup-free text of a tag body, entities decoded and space collapsed. */
function textOf(inner: string): string {
  return normalizeWhitespace(decodeHtmlEntities(inner.replace(/<[^>]+>/g, ' ')));
}

/**
 * The real destination behind a result link. DuckDuckGo wraps every result in
 * a redirect that carries the target URL in the `uddg` parameter; a link
 * without that parameter stays inside DuckDuckGo and is an advertisement, not
 * a result.
 */
function resolveResultUrl(rawHref: string): string | null {
  const href = decodeHtmlEntities(rawHref).trim();
  if (!href) {
    return null;
  }

  let parsed: URL;
  try {
    parsed = new URL(href, `https://${DUCKDUCKGO_HOST}/`);
  } catch {
    return null;
  }

  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
    return null;
  }

  const target = parsed.searchParams.get('uddg');
  if (target) {
    try {
      const real = new URL(target);
      return real.protocol === 'http:' || real.protocol === 'https:' ? real.toString() : null;
    } catch {
      return null;
    }
  }

  const host = parsed.hostname.toLowerCase();
  if (host === DUCKDUCKGO_HOST || host.endsWith(`.${DUCKDUCKGO_HOST}`)) {
    return null;
  }

  return parsed.toString();
}

/** The hostname of a result URL, used as the item's source. */
function hostOf(url: string): string | undefined {
  try {
    return new URL(url).hostname;
  } catch {
    return undefined;
  }
}

// The two templates differ: the html page marks its links with `result__a` and
// its snippets with `result__snippet`, the lite page with `result-link` and
// `result-snippet`. One scanner reads both, in document order, so a snippet is
// attached to the result title that precedes it.
const TAG_PATTERN = /<(a|td)\b([^>]*)>([\s\S]*?)<\/\1>/gi;

/**
 * Parse a DuckDuckGo result page into ranked items. Pure: no network, no
 * clock, so it can be tested against a saved page.
 */
export function parseDuckDuckGoResults(html: string, limit = DEFAULT_LIMIT): DuckDuckGoItem[] {
  const items: DuckDuckGoItem[] = [];
  let current: DuckDuckGoItem | null = null;

  TAG_PATTERN.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = TAG_PATTERN.exec(html)) !== null) {
    const attributes = readAttributes(match[2]);
    const classes = (attributes.class ?? '').split(/\s+/).filter(Boolean);
    const inner = match[3] ?? '';

    if (classes.includes('result__a') || classes.includes('result-link')) {
      const url = resolveResultUrl(attributes.href ?? '');
      if (!url) {
        continue;
      }
      const title = textOf(inner);
      current = { title: title || url, url, snippet: '' };
      items.push(current);
      if (items.length >= limit) {
        break;
      }
      continue;
    }

    if (classes.includes('result__snippet') || classes.includes('result-snippet')) {
      if (current) {
        current.snippet = textOf(inner);
      }
    }
  }

  return items.map((item) => ({
    title: item.title,
    url: item.url,
    snippet: item.snippet,
    ...(hostOf(item.url) ? { source: hostOf(item.url) } : {}),
  }));
}

interface DuckDuckGoPage {
  html: string;
  status: number;
}

/** Is this the bot-challenge page instead of a result page? */
function isChallengePage(page: DuckDuckGoPage): boolean {
  if (page.status !== 200) {
    return true;
  }
  return /anomaly|captcha|verify you are human|unfortunately, bots use duckduckgo too/i.test(
    page.html.slice(0, 20_000),
  );
}

async function fetchPage(url: string, request: EngineRequest): Promise<DuckDuckGoPage> {
  const response = await runFetch({
    url,
    ...(request.timeoutMs ? { timeoutMs: request.timeoutMs } : {}),
    userAgent: BROWSER_USER_AGENT,
    allowPrivateNetwork: request.allowPrivateNetwork,
  });
  return { html: response.rawHtml ?? '', status: response.status };
}

/** Run one DuckDuckGo search and return its ranked results. */
export async function executeDuckDuckGo(options: EngineRequest): Promise<EngineOutput> {
  if (options.mode !== 'search') {
    throw new Error(`The duckduckgo engine only searches; it cannot ${options.mode} a page.`);
  }

  const query = (options.query ?? '').trim();
  if (!query) {
    throw new Error('Search mode needs a query.');
  }

  const limit = Math.max(1, Math.min(options.maxResults ?? DEFAULT_LIMIT, MAX_LIMIT));
  const customBase = options.settings.baseURL?.trim();
  const startedAt = Date.now();

  // A configured endpoint replaces the official ones entirely: it is the
  // operator's choice of host, so the query must not also travel to
  // DuckDuckGo's own pages.
  const targets = customBase
    ? [{ name: 'configured endpoint', url: resolveEndpoint(customBase, DUCKDUCKGO_DEFAULT_BASE, DUCKDUCKGO_PATH) }]
    : [
        { name: 'html', url: resolveEndpoint(undefined, DUCKDUCKGO_DEFAULT_BASE, DUCKDUCKGO_PATH) },
        { name: 'lite', url: resolveEndpoint(undefined, DUCKDUCKGO_LITE_BASE, DUCKDUCKGO_LITE_PATH) },
      ];

  let items: DuckDuckGoItem[] = [];
  let challenged = false;
  let lastStatus = 0;

  for (const target of targets) {
    const page = await fetchPage(`${target.url}?q=${encodeURIComponent(query)}`, options);
    lastStatus = page.status;
    const parsed = parseDuckDuckGoResults(page.html, limit);
    if (parsed.length > 0) {
      items = parsed;
      break;
    }
    challenged = challenged || isChallengePage(page);
  }

  if (items.length === 0 && challenged) {
    throw new Error(
      `DuckDuckGo answered HTTP ${lastStatus} with a bot challenge instead of results. ` +
        'It rate-limits this machine, so try another engine, for example: qx-websearch search "<query>" --engine tavily',
    );
  }

  const topTitles = items
    .slice(0, 3)
    .map((item) => item.title)
    .join(' | ');

  return {
    result: {
      summary:
        items.length > 0
          ? `DuckDuckGo returned ${items.length} result${items.length === 1 ? '' : 's'} for "${query}". Top hits: ${topTitles}`
          : '',
      items,
      uncertainty:
        items.length === 0 ? [`DuckDuckGo found no result for "${query}".`] : [],
      warnings: [
        'DuckDuckGo returns ranked results without a written answer: read the items for the evidence.',
      ],
    },
    meta: {
      conversationId: null,
      durationSeconds: (Date.now() - startedAt) / 1000,
      usage: { resultCount: items.length },
    },
  };
}

/** The engine registry entry. Keyless: no API key, no binary, no signup. */
export const duckduckgoProvider: SearchEngine = {
  name: 'duckduckgo',
  roles: ['search'],
  requirement: 'nothing to install: DuckDuckGo needs no API key and no signup',
  isAvailable: () => true,
  execute: executeDuckDuckGo,
};
