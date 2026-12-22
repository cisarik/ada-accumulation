'use strict';
// Ada Accumulation page logic: typed IPC adapter, finite state model, exact
// decimal formatting, candle inspection and the OpenTick-derived renderer.
//
// Data flows one way: the page asks Rust for a view with a monotonically
// increasing generation and accepts only the completion that carries the
// active (generation, market, interval). There is no polling: the only timer
// updates the retained-view age and the boundary flag, and never asks for data.
(function () {
  const SOURCE = 'Kraken Spot public OHLC';
  const DELTA = { '1D': 86400, '4H': 14400 };
  const LABELS = {
    connect: 'connection failed', tls: 'TLS failure', timeout: 'request timed out',
    transport: 'network transport failure', httpStatus: 'unexpected HTTP status', rateLimited: 'rate limited by Kraken',
    krakenError: 'Kraken reported an error', contract: 'pair contract mismatch', malformedJson: 'malformed JSON',
    schema: 'response schema mismatch', decimalPrecision: 'unrepresentable decimal', cursorMismatch: 'finality cursor mismatch',
    emptyHistory: 'no closed candles', oversizedResponse: 'response too large', staleWindow: 'stale candle window',
    clockInconsistent: 'clock or window inconsistent', noIpcBridge: 'no native bridge'
  };
  const BASE = { ADA: 'ADA', BTC: 'XBT' };

  const state = {
    generation: 0,
    market: 'ADA',
    interval: '1D',
    status: 'Loading',
    // At most one validated snapshot per (market, interval): key -> slot.
    slots: new Map(),
    error: null,
    hover: null,
    pinned: null
  };

  const $ = (id) => document.getElementById(id);
  const bridge = window.ipc && typeof window.ipc.postMessage === 'function' ? window.ipc : null;

  // ---------- exact decimals and UTC text ----------

  function parseScaled(text, scale) {
    if (typeof text !== 'string' || text.length === 0 || text.length > 64 || !/^[0-9]+(\.[0-9]+)?$/.test(text)) return null;
    const [intPart, fracPart = ''] = text.split('.');
    let frac = fracPart;
    if (frac.length > scale) {
      if (!/^0*$/.test(frac.slice(scale))) return null;
      frac = frac.slice(0, scale);
    }
    while (frac.length < scale) frac += '0';
    try {
      return BigInt(intPart + frac);
    } catch (e) {
      return null;
    }
  }

  function formatScaled(value, scale) {
    const factor = 10n ** BigInt(scale);
    if (scale === 0) return value.toString();
    return (value / factor).toString() + '.' + (value % factor).toString().padStart(scale, '0');
  }

  function formatUtc(secs) {
    return new Date(secs * 1000).toISOString().slice(0, 16).replace('T', ' ') + ' UTC';
  }

  function keyOf(market, interval) {
    return market + '/' + interval;
  }

  // ---------- IPC ----------

  function send(message) {
    if (!bridge) return false;
    bridge.postMessage(JSON.stringify(message));
    return true;
  }

  function requestRefresh() {
    state.generation += 1;
    state.error = null;
    const retained = state.slots.has(keyOf(state.market, state.interval));
    state.status = retained ? 'Refreshing' : 'Loading';
    render();
    const sent = send({ kind: 'refresh', generation: state.generation, market: state.market, interval: state.interval });
    if (!sent) {
      state.status = 'Unavailable';
      state.error = { category: 'noIpcBridge' };
      render();
    }
  }

  function select(market, interval) {
    if (market === state.market && interval === state.interval) return;
    state.market = market;
    state.interval = interval;
    // A key change clears the selection immediately.
    state.pinned = null;
    state.hover = null;
    requestRefresh();
  }

  function validateSnapshot(msg) {
    if (!msg || typeof msg !== 'object' || !Array.isArray(msg.rows)) return false;
    const delta = DELTA[msg.interval];
    if (!delta || msg.intervalSeconds !== delta || msg.priceDecimals !== (msg.market === 'ADA' ? 6 : 1) || msg.volumeDecimals !== 8) return false;
    if (!Number.isSafeInteger(msg.cutoff) || !Number.isSafeInteger(msg.fetchedAt) || !Number.isSafeInteger(msg.currentOpen)) return false;
    let previous = null;
    for (const row of msg.rows) {
      if (!row || !Number.isSafeInteger(row.t) || row.t % delta !== 0 || !Number.isSafeInteger(row.count)) return false;
      if (previous !== null && row.t <= previous) return false;
      previous = row.t;
      for (const field of ['open', 'high', 'low', 'close', 'vwap', 'volume']) {
        if (parseScaled(row[field], field === 'volume' ? 8 : msg.priceDecimals) === null) return false;
      }
      if (row.t + delta > msg.currentOpen) return false;
    }
    if (!msg.rows.length) return false;
    const last = msg.rows[msg.rows.length - 1];
    // Rust guarantees cutoff = last closed candle open + Δ, which is below
    // the current open only when the trailing slot is missing.
    return last.t + delta === msg.cutoff && msg.cutoff <= msg.currentOpen;
  }

  function applySnapshot(msg) {
    const slot = {
      data: msg,
      model: {
        intervalSeconds: msg.intervalSeconds,
        watermark: msg.market + '/EUR ' + msg.interval,
        rows: msg.rows.map((row) => ({
          t: row.t,
          open: parseScaled(row.open, msg.priceDecimals),
          high: parseScaled(row.high, msg.priceDecimals),
          low: parseScaled(row.low, msg.priceDecimals),
          close: parseScaled(row.close, msg.priceDecimals),
          vwap: parseScaled(row.vwap, msg.priceDecimals),
          volume: parseScaled(row.volume, 8),
          count: row.count,
          zeroTrades: row.zeroTrades === true
        }))
      },
      // Age grows from a monotonic clock; the wall clock is read once.
      monoBase: performance.now(),
      ageBase: Math.max(0, Date.now() / 1000 - msg.fetchedAt)
    };
    state.slots.set(keyOf(msg.market, msg.interval), slot);
    state.status = 'Ready';
    state.error = null;
    // A same-key selection survives only while its timestamp is still present.
    if (state.pinned !== null && !slot.model.rows.some((c) => c.t === state.pinned)) state.pinned = null;
    if (state.hover !== null && state.hover.kind === 'candle' && !slot.model.rows.some((c) => c.t === state.hover.candle.t)) state.hover = null;
    render();
  }

  function applyFailure(msg) {
    // Unit categories arrive as bare strings; the two structured ones as
    // `{ httpStatus: { code } }` or `{ rateLimited: { retryAfterSeconds } }`.
    let category = msg.category, extra = {};
    if (category && typeof category === 'object') {
      category = Object.keys(category)[0];
      extra = msg.category[category] || {};
    }
    if (typeof category !== 'string') category = 'schema';
    state.error = { category, retryAfterSeconds: extra.retryAfterSeconds || null, httpStatus: extra.code || null };
    const retained = state.slots.has(keyOf(state.market, state.interval));
    if (retained) {
      state.status = 'RetainedAfterError';
    } else {
      // Nothing validated for this key: clear the chart and the inspector.
      state.status = 'Unavailable';
      state.pinned = null;
      state.hover = null;
    }
    render();
  }

  // The native side delivers only typed updates. Anything that does not match
  // the active (generation, market, interval) is obsolete and ignored.
  window.adaReceive = function (msg) {
    if (!msg || typeof msg !== 'object') return;
    if (msg.generation !== state.generation || msg.market !== state.market || msg.interval !== state.interval) return;
    if (msg.type === 'snapshot') {
      if (validateSnapshot(msg)) applySnapshot(msg);
      else applyFailure({ generation: msg.generation, market: msg.market, interval: msg.interval, category: 'schema' });
    } else if (msg.type === 'failure') {
      applyFailure(msg);
    }
  };

  // ---------- rendering ----------

  let renderer = null;
  function activeSlot() {
    return state.slots.get(keyOf(state.market, state.interval)) || null;
  }

  function errorText(error) {
    if (!error) return '';
    let text = LABELS[error.category] || error.category;
    if (error.category === 'httpStatus' && error.httpStatus) text += ' (' + error.httpStatus + ')';
    if (error.category === 'rateLimited' && error.retryAfterSeconds) text += ' — retry after ' + error.retryAfterSeconds + ' s';
    return text;
  }

  function retainedAge(slot) {
    return Math.floor(slot.ageBase + (performance.now() - slot.monoBase) / 1000);
  }

  function boundaryElapsed(slot) {
    return slot.data.boundaryElapsed === true || Date.now() / 1000 >= slot.data.cutoff + slot.data.intervalSeconds;
  }

  function setText(id, text) {
    const el = $(id);
    if (el && el.textContent !== text) el.textContent = text;
  }

  function renderBanner() {
    const banner = $('banner');
    const market = state.market + '/EUR', key = market + ' ' + state.interval;
    banner.className = '';
    let text = '';
    if (state.status === 'Loading') {
      banner.className = 'show info';
      text = 'Loading ' + key + ' from ' + SOURCE + '…';
    } else if (state.status === 'Refreshing') {
      banner.className = 'show info';
      text = 'Refreshing ' + key + '… showing the previous validated snapshot.';
    } else if (state.status === 'Unavailable') {
      banner.className = 'show';
      text = 'Unavailable — ' + key + ' has no validated snapshot. ' + errorText(state.error) + '. Use Refresh to try again.';
    } else if (state.status === 'RetainedAfterError') {
      const slot = activeSlot();
      banner.className = 'show retained';
      text = 'Retained view — refresh failed: ' + errorText(state.error) + '. Last successful fetch ' + formatUtc(slot.data.fetchedAt) + '. ' + SOURCE + ', ' + key + ', Closed through ' + formatUtc(slot.data.cutoff) + ' UTC. Retained view · age ' + retainedAge(slot) + 's' + (boundaryElapsed(slot) ? '. A newer candle has closed since this snapshot; Refresh to update.' : '.');
    }
    setText('banner', text);
    banner.dataset.status = state.status;
    banner.dataset.generation = String(state.generation);
    banner.dataset.market = state.market;
    banner.dataset.interval = state.interval;
    if (state.status === 'RetainedAfterError') banner.dataset.age = String(retainedAge(activeSlot()));
    else delete banner.dataset.age;
  }

  function renderSummary() {
    const slot = activeSlot();
    const hasView = slot && (state.status === 'Ready' || state.status === 'Refreshing' || state.status === 'RetainedAfterError');
    setText('cutoff', hasView ? 'Closed through ' + formatUtc(slot.data.cutoff) : '');
    if (hasView) {
      const last = slot.model.rows[slot.model.rows.length - 1];
      setText('lastClosed', 'Last closed price ' + formatScaled(last.close, slot.data.priceDecimals) + ' EUR');
      setText('fetched', 'Fetched ' + formatUtc(slot.data.fetchedAt) + ' · ' + slot.model.rows.length + ' closed candles');
      setText('flag', boundaryElapsed(slot) ? 'Next candle closure has passed without refresh' : (slot.data.boundaryElapsed ? 'Snapshot lags the current interval' : ''));
    } else {
      setText('lastClosed', '');
      setText('fetched', '');
      setText('flag', '');
    }
  }

  function describeCandle(candle, slot) {
    const d = slot.data;
    const open = formatUtc(candle.t), close = formatUtc(candle.t + d.intervalSeconds);
    const price = (v) => formatScaled(v, d.priceDecimals) + ' EUR';
    const rows = [
      ['UTC open → close', open + ' → ' + close],
      ['Open', price(candle.open)], ['High', price(candle.high)], ['Low', price(candle.low)], ['Close', price(candle.close)],
      ['VWAP', price(candle.vwap)],
      ['Volume (' + BASE[d.market] + ')', formatScaled(candle.volume, 8)],
      ['Trades', candle.zeroTrades ? '0 — zero trades' : String(candle.count)]
    ];
    return rows;
  }

  function renderInspector() {
    const el = $('inspector');
    const slot = activeSlot();
    const parts = [];
    const push = (tagName, className, text) => { const n = document.createElement(tagName); if (className) n.className = className; n.textContent = text; parts.push(n); return n; };
    if (state.status === 'Unavailable') {
      push('h2', '', 'Candle inspector');
      push('p', '', 'Unavailable — ' + errorText(state.error) + '. No candle is shown for ' + state.market + '/EUR ' + state.interval + '.');
    } else if (state.status === 'Loading' || !slot) {
      push('h2', '', 'Candle inspector');
      push('p', '', 'Waiting for the first validated snapshot…');
    } else {
      const pinned = state.pinned !== null ? slot.model.rows.find((c) => c.t === state.pinned) : null;
      const target = pinned || (state.hover && state.hover.kind === 'candle' ? state.hover.candle : null) || slot.model.rows[slot.model.rows.length - 1];
      push('h2', '', 'Candle inspector');
      const badges = push('p', '', '');
      const badge = (className, text) => { const b = document.createElement('span'); b.className = 'badge ' + className; b.textContent = text; badges.appendChild(b); };
      if (pinned) badge('pinned', 'Pinned · Esc to unpin');
      else if (state.hover && state.hover.kind === 'candle') badge('pinned', 'Hover preview');
      else badge('pinned', 'Latest closed candle');
      if (target.zeroTrades) badge('zero', 'Zero trades');
      const dl = document.createElement('dl');
      for (const [term, value] of describeCandle(target, slot)) {
        const dt = document.createElement('dt'); dt.textContent = term;
        const dd = document.createElement('dd'); dd.textContent = value;
        dl.appendChild(dt); dl.appendChild(dd);
      }
      parts.push(dl);
      if (state.hover && state.hover.kind === 'gap') {
        const gap = push('p', '', '');
        const b = document.createElement('span'); b.className = 'badge gap'; b.textContent = 'Missing interval'; gap.appendChild(b);
        push('p', '', 'Kraken returned no candle for ' + formatUtc(state.hover.t) + ' – ' + formatUtc(state.hover.t + slot.data.intervalSeconds) + '. The slot stays empty; nothing is interpolated.');
      }
    }
    el.replaceChildren(...parts);
    el.dataset.status = state.status;
    el.dataset.pinned = state.pinned === null ? '' : String(state.pinned);
  }

  function renderChart() {
    if (!renderer) return;
    const slot = activeSlot();
    const show = slot && state.status !== 'Unavailable' && state.status !== 'Loading';
    if (!show) {
      renderer.setModel({ intervalSeconds: DELTA[state.interval], rows: [], emptyText: state.status === 'Unavailable' ? 'Unavailable — no validated snapshot' : 'Loading…' });
      renderer.setView({ hover: null, pinned: null });
      return;
    }
    renderer.setModel(slot.model);
    renderer.setView({ hover: state.hover && state.hover.point ? state.hover.point : null, pinned: state.pinned });
  }

  function render() {
    renderBanner();
    renderSummary();
    renderInspector();
    renderChart();
  }

  // ---------- interaction ----------

  function onPointer(e) {
    const slot = activeSlot();
    if (!renderer || !slot || state.status === 'Unavailable' || state.status === 'Loading') return;
    const point = renderer.chartPoint(e);
    const hit = renderer.hitTest(point);
    if (hit.kind === 'none') state.hover = null;
    else state.hover = Object.assign({ point }, hit);
    renderer.setView({ hover: state.hover ? point : null });
    renderInspector();
  }

  function onClick(e) {
    const slot = activeSlot();
    if (!renderer || !slot) return;
    const hit = renderer.hitTest(renderer.chartPoint(e));
    state.pinned = hit.kind === 'candle' ? hit.candle.t : null;
    renderer.setView({ pinned: state.pinned });
    renderInspector();
  }

  function init() {
    $('market').addEventListener('change', (e) => select(e.target.value, state.interval));
    $('interval').addEventListener('change', (e) => select(state.market, e.target.value));
    $('refresh').addEventListener('click', requestRefresh);
    $('noticesToggle').addEventListener('click', () => $('notices').classList.toggle('show'));
    const canvas = $('chart');
    renderer = window.AdaChart.createRenderer(canvas, {
      formatPrice: (v) => formatScaled(v, activeSlot() ? activeSlot().data.priceDecimals : 6),
      formatVolume: (v) => formatScaled(v, 8),
      formatTime: (t) => (state.interval === '1D' ? formatUtc(t).slice(5, 10) : formatUtc(t).slice(5, 16))
    });
    renderer.resize();
    canvas.addEventListener('pointermove', onPointer);
    canvas.addEventListener('pointerleave', () => { state.hover = null; renderer.setView({ hover: null }); renderInspector(); });
    canvas.addEventListener('click', onClick);
    window.addEventListener('keydown', (e) => {
      if (e.key === 'Escape') { state.pinned = null; renderer.setView({ pinned: null }); renderInspector(); }
    });
    // Age and boundary updates only. This timer never requests data.
    window.setInterval(() => { if (state.status === 'RetainedAfterError' || state.status === 'Ready') { renderBanner(); renderSummary(); } }, 1000);
    requestRefresh();
  }

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init);
  else init();
})();
