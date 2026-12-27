// Argus — self-hosted search UI.
//
// Talks only to the local engine (same origin), so there is no remote
// dependency and no earning: this is your index, on your box.
//
// Endpoints used:
//   GET  /search?q=&limit=   GET /stats
//   POST /crawl {url}        GET /feeds   POST /feeds   POST /feeds/poll

'use strict';

const $ = (id) => document.getElementById(id);

// ---- tiny fetch helper -----------------------------------------------------
async function api(path, options) {
  const res = await fetch(path, options);
  const text = await res.text();
  let data = null;
  if (text) {
    try { data = JSON.parse(text); } catch { data = null; }
  }
  if (!res.ok) {
    const msg = (data && data.error) ? data.error : (res.statusText || ('HTTP ' + res.status));
    throw new Error(msg);
  }
  return data;
}

// ---- helpers ---------------------------------------------------------------
function hostOf(url) {
  try { return new URL(url).host; } catch { return url; }
}

function safeUrl(url) {
  try {
    const u = new URL(url, window.location.origin);
    return (u.protocol === 'http:' || u.protocol === 'https:') ? u.href : null;
  } catch { return null; }
}

function truncate(s, n) {
  s = s || '';
  return s.length > n ? s.slice(0, n - 1).trimEnd() + '\u2026' : s;
}

function pct(x) {
  return Math.round(Math.max(0, Math.min(1, Number(x) || 0)) * 100);
}

function relTime(unixSeconds) {
  if (!unixSeconds) return '';
  const secs = Math.max(0, Math.floor(Date.now() / 1000) - unixSeconds);
  const units = [['y', 31536000], ['mo', 2592000], ['d', 86400], ['h', 3600], ['m', 60]];
  for (const [label, span] of units) {
    if (secs >= span) return Math.floor(secs / span) + label + ' ago';
  }
  return 'just now';
}

// ---- routing (query lives in the URL, so results are shareable) ------------
function writeQuery(q, push) {
  const url = new URL(window.location.href);
  if (q) url.searchParams.set('q', q);
  else url.searchParams.delete('q');
  const state = { q };
  if (push) history.pushState(state, '', url);
  else history.replaceState(state, '', url);
}

function showHome() {
  $('home').hidden = false;
  $('results').hidden = true;
  $('topbar').hidden = true;
  document.title = 'Argus — Search';
  $('q-home').focus();
}

function showResults() {
  $('home').hidden = true;
  $('results').hidden = false;
  $('topbar').hidden = false;
}

// ---- search ----------------------------------------------------------------
async function performSearch(rawQuery) {
  const q = (rawQuery || '').trim();
  if (!q) { showHome(); return; }

  $('q-top').value = q;
  $('q-home').value = q;
  writeQuery(q, true);
  showResults();

  $('result-meta').textContent = 'Searching\u2026';
  $('result-list').textContent = '';
  $('empty').hidden = true;

  try {
    const data = await api('/search?limit=20&q=' + encodeURIComponent(q));
    renderResults(data, q);
  } catch (err) {
    $('result-meta').textContent = '';
    $('result-list').textContent = '';
    const empty = $('empty');
    empty.hidden = false;
    empty.textContent = 'Search failed: ' + err.message;
  }
}

function renderResults(data, q) {
  const list = $('result-list');
  list.textContent = '';

  const hits = (data && data.hits) || [];
  const took = (data && typeof data.took_ms === 'number') ? data.took_ms : 0;
  const count = (data && data.count) || hits.length;
  $('result-meta').textContent =
    'About ' + count + ' result' + (count === 1 ? '' : 's') + ' (' + took + ' ms) for \u201C' + q + '\u201D';

  if (!hits.length) {
    const empty = $('empty');
    empty.hidden = false;
    empty.textContent =
      'No results for \u201C' + q + '\u201D. Crawl a site or follow a feed from the Host console to build your index.';
    return;
  }
  $('empty').hidden = true;
  for (const hit of hits) list.appendChild(resultItem(hit));
}

function resultItem(hit) {
  const li = document.createElement('li');
  li.className = 'result';

  const urlLine = document.createElement('div');
  urlLine.className = 'result-url';
  urlLine.textContent = hostOf(hit.url) + ' \u203A ' + truncate(hit.url, 96);

  const title = document.createElement('a');
  title.className = 'result-title';
  title.href = safeUrl(hit.url) || '#';
  title.rel = 'noopener noreferrer';
  title.textContent = hit.title || hit.url;

  const snippet = document.createElement('p');
  snippet.className = 'result-snippet';
  snippet.textContent = hit.description ? truncate(hit.description, 240) : '';

  const meta = document.createElement('div');
  meta.className = 'result-meta-line';
  const bits = [];
  if (hit.from_feed) bits.push('via feed');
  if (hit.fetched_at_unix) bits.push('crawled ' + relTime(hit.fetched_at_unix));
  if (hit.content_hash) bits.push('hash ' + String(hit.content_hash).slice(0, 12));
  meta.textContent = bits.join('  \u00B7  ');

  li.append(urlLine, title, snippet, rankDetails(hit), meta);
  return li;
}

// "How ranking works" — every result exposes the four blended terms (text
// relevance, trust, site optimization, and this page's site-wide mean) plus the
// full per-signal breakdown, so the order is auditable rather than a black box.
function rankDetails(hit) {
  const details = document.createElement('details');
  details.className = 'rank';

  const summary = document.createElement('summary');
  summary.textContent =
    'ranking \u00B7 quality ' + pct(hit.quality) +
    ' \u00B7 trust ' + pct(hit.trust) +
    ' \u00B7 site ' + pct(hit.site_quality) +
    ' \u00B7 relevance ' + pct(hit.text_score);
  details.appendChild(summary);

  const list = document.createElement('ul');
  list.className = 'rank-breakdown';
  const components = (hit.breakdown || []).slice().sort((a, b) =>
    (b.weight * b.value) - (a.weight * a.value));
  for (const c of components) {
    const li = document.createElement('li');
    const name = document.createElement('span');
    name.className = 'rank-name';
    name.textContent = String(c.name).replace(/_/g, ' ');
    const meter = document.createElement('span');
    meter.className = 'rank-meter';
    const fill = document.createElement('i');
    fill.style.width = pct(c.value) + '%';
    meter.appendChild(fill);
    const val = document.createElement('span');
    val.className = 'rank-val';
    val.textContent = pct(c.value) + '%';
    li.append(name, meter, val);
    list.appendChild(li);
  }
  details.appendChild(list);
  return details;
}

// ---- host console ----------------------------------------------------------
function openConsole() {
  $('console').hidden = false;
  refreshStats();
  refreshFeeds();
}
function closeConsole() { $('console').hidden = true; }

function setStatus(id, message, kind) {
  const el = $(id);
  el.textContent = message || '';
  el.classList.remove('ok', 'err');
  if (kind) el.classList.add(kind);
}

async function refreshStats() {
  try {
    const s = await api('/stats');
    const rows = [
      ['Documents', s.documents],
      ['Terms', s.terms],
      ['Postings', s.postings],
      ['Sites', s.sites],
      ['Feeds', s.feeds],
    ];
    const list = $('stat-list');
    list.textContent = '';
    for (const [label, value] of rows) {
      const li = document.createElement('li');
      const name = document.createElement('span');
      name.textContent = label;
      const num = document.createElement('span');
      num.className = 'num';
      num.textContent = value;
      li.append(name, num);
      list.appendChild(li);
    }
    $('stat-line').textContent =
      s.documents + ' document' + (s.documents === 1 ? '' : 's') + ' \u00B7 ' +
      s.sites + ' site' + (s.sites === 1 ? '' : 's') + ' \u00B7 ' +
      s.feeds + ' feed' + (s.feeds === 1 ? '' : 's') + ' \u00B7 local index';
  } catch {
    $('stat-line').textContent = 'local index (unavailable)';
  }
}

async function refreshFeeds() {
  let feeds = [];
  try { feeds = await api('/feeds'); } catch { feeds = []; }

  const list = $('feed-list');
  list.textContent = '';
  $('feed-list-empty').hidden = feeds.length > 0;

  for (const feed of feeds) {
    const li = document.createElement('li');
    const url = document.createElement('span');
    url.className = 'feed-url';
    url.textContent = feed.feed_url;
    const tag = document.createElement('span');
    tag.className = 'feed-tag';
    const when = feed.last_polled_unix ? relTime(feed.last_polled_unix) : 'not polled';
    tag.textContent = String(feed.kind).toUpperCase() + ' \u00B7 ' + when;
    li.append(url, tag);
    list.appendChild(li);
  }
}

async function doCrawl() {
  const url = $('crawl-url').value.trim();
  if (!url) { setStatus('crawl-status', 'Enter a URL to crawl.', 'err'); return; }
  $('crawl-btn').disabled = true;
  setStatus('crawl-status', 'Fetching and indexing\u2026');
  try {
    const r = await api('/crawl', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ url }),
    });
    let msg = r.outcome;
    if (typeof r.crawled === 'number' && r.crawled > 1) {
      msg += ' \u00B7 ' + r.crawled + ' pages, ' + r.indexed + ' indexed';
    }
    if (r.feed_subscribed) msg += ' \u00B7 subscribed to ' + r.feed_subscribed;
    setStatus('crawl-status', msg, r.outcome === 'indexed' ? 'ok' : '');
    $('crawl-url').value = '';
    refreshStats();
    refreshFeeds();
  } catch (err) {
    setStatus('crawl-status', err.message, 'err');
  } finally {
    $('crawl-btn').disabled = false;
  }
}

async function doSubscribe() {
  const feed_url = $('feed-url').value.trim();
  if (!feed_url) { setStatus('feed-status', 'Enter a feed URL.', 'err'); return; }
  $('feed-btn').disabled = true;
  setStatus('feed-status', 'Subscribing\u2026');
  try {
    const r = await api('/feeds', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ feed_url, kind: $('feed-kind').value }),
    });
    setStatus('feed-status', r.added ? 'Subscribed.' : 'Already subscribed.', 'ok');
    $('feed-url').value = '';
    refreshFeeds();
    refreshStats();
  } catch (err) {
    setStatus('feed-status', err.message, 'err');
  } finally {
    $('feed-btn').disabled = false;
  }
}

async function doPoll() {
  $('poll-btn').disabled = true;
  setStatus('feed-status', 'Polling due feeds\u2026');
  try {
    const r = await api('/feeds/poll', { method: 'POST' });
    let indexed = 0;
    for (const item of (r.results || [])) indexed += item.indexed || 0;
    setStatus('feed-status', 'Polled ' + r.polled + ' feed' + (r.polled === 1 ? '' : 's') +
      ', indexed ' + indexed + ' item' + (indexed === 1 ? '' : 's') + '.', 'ok');
    refreshFeeds();
    refreshStats();
  } catch (err) {
    setStatus('feed-status', err.message, 'err');
  } finally {
    $('poll-btn').disabled = false;
  }
}

// ---- "I'm Feeling Curious" -------------------------------------------------
const CURIOUS = ['rust', 'cryptography', 'distributed systems', 'consensus', 'merkle tree',
  'peer to peer', 'search index', 'blake3', 'erasure coding', 'sybil resistance'];

function feelingCurious() {
  const typed = $('q-home').value.trim();
  if (typed) { performSearch(typed); return; }
  const pick = CURIOUS[Math.floor(Math.random() * CURIOUS.length)];
  performSearch(pick);
}

// ---- wiring ----------------------------------------------------------------
function wire() {
  $('search-form-home').addEventListener('submit', (e) => {
    e.preventDefault();
    performSearch($('q-home').value);
  });
  $('search-form-top').addEventListener('submit', (e) => {
    e.preventDefault();
    performSearch($('q-top').value);
  });
  $('btn-search').addEventListener('click', () => performSearch($('q-home').value));
  $('btn-lucky').addEventListener('click', feelingCurious);

  $('brand-home').addEventListener('click', (e) => {
    e.preventDefault();
    writeQuery('', true);
    showHome();
  });

  $('open-console').addEventListener('click', openConsole);
  $('open-console-2').addEventListener('click', openConsole);
  $('close-console').addEventListener('click', closeConsole);

  $('crawl-btn').addEventListener('click', doCrawl);
  $('feed-btn').addEventListener('click', doSubscribe);
  $('poll-btn').addEventListener('click', doPoll);

  $('crawl-url').addEventListener('keydown', (e) => { if (e.key === 'Enter') doCrawl(); });
  $('feed-url').addEventListener('keydown', (e) => { if (e.key === 'Enter') doSubscribe(); });

  window.addEventListener('popstate', (e) => {
    const q = (e.state && e.state.q) || new URL(window.location.href).searchParams.get('q') || '';
    if (q) performSearch(q);
    else showHome();
  });
}

// ---- boot ------------------------------------------------------------------
function boot() {
  wire();
  refreshStats();
  const q = new URL(window.location.href).searchParams.get('q') || '';
  if (q) performSearch(q);
  else showHome();
}

document.addEventListener('DOMContentLoaded', boot);
