/*!
 * chart.js - candlestick and volume Canvas renderer for Ada Accumulation.
 *
 * Derived from OpenTick (github.com/RitOnchain/opentick) at commit
 * 5ca2a77fc4cc3e97cfd19509753653a6c237b265, file web/terminal.src.html
 * (Git blob 1b9ac28078fc212e53c32dae6ac1777e48e9ac01), regions
 * lines 405-414, 425-428, 443-449, 452-457, 463-472, 475-476, 480-513,
 * 532, 545-554 and 712-714.
 * Copyright (c) 2026 RitOnchain. Licensed under the MIT License; the verbatim
 * notice is in LICENSE next to this file, and PROVENANCE.md records the exact
 * extraction and adaptation.
 *
 * Adaptations: the upstream global terminal state (candles, indicators,
 * quotes, drawings and sub-pane toggles) is replaced by explicit
 * inputs; bar-index time is replaced by UTC interval slots so a missing candle
 * keeps its real horizontal space; floating-point prices are replaced by
 * BigInt scaled integers with a 1-2-5 tick ladder; labels are exact strings
 * supplied by the caller. The renderer has no networking, storage, polling or
 * data generation. Each adapted block names its upstream line range.
 */
window.AdaChart = (function () {
  'use strict';

  // Upstream line 407 and 426.
  const AXIS_W = 74, TIME_H = 24, SUB_H = 96, RIGHT_PAD = 4;
  const COLORS = {
    background: '#0c0e13', up: '#16c784', down: '#ea3943', upFill: '#16c78433', downFill: '#ea39433',
    flat: '#5b6478', grid: '#161a22', gridTime: '#13161d', axisText: '#7d8698', frame: '#222836',
    tag: '#2a3040', tagText: '#ffffff', crosshair: '#7d869888', gap: '#ffffff0a', watermark: '#ffffff07',
    selection: '#e6e9ef'
  };

  function pow10(n) { return 10n ** BigInt(n); }

  // Bounded pixel ratio between two scaled integers. Only the shortened
  // values (at most 12 digits) are converted to Number.
  function ratio(num, den) {
    if (den === 0n) return 0;
    const strip = (v) => { const k = Math.max(0, v.toString().length - 12); return k === 0 ? v : v / pow10(k); };
    return Number(strip(num)) / Number(strip(den));
  }

  // 1-2-5 tick step as an exact BigInt, the smallest step of that ladder that
  // covers `range` with about `target` ticks.
  function niceStep(range, target) {
    if (range <= 0n) return 1n;
    const raw = range / BigInt(Math.max(1, target));
    if (raw === 0n) return 1n;
    const magnitude = pow10(raw.toString().length - 1);
    for (const factor of [1n, 2n, 5n]) {
      const step = factor * magnitude;
      if (step >= raw) return step;
    }
    return 10n * magnitude;
  }

  // Label every 1, 2, 3, 6, 12, ... slots so ticks stay on UTC boundaries.
  function niceSlotStep(min) {
    for (const step of [1, 2, 3, 6, 12, 24, 48, 96, 192, 384, 768]) {
      if (step >= min) return step;
    }
    return Math.ceil(min / 768) * 768;
  }

  function createRenderer(canvas, options) {
    const ctx = canvas.getContext('2d');
    const formatPrice = options.formatPrice;
    const formatVolume = options.formatVolume;
    const formatTime = options.formatTime;
    const fontFamily = options.fontFamily || '11px ui-monospace, Menlo, monospace';

    // Upstream lines 408-413: CSS-pixel size, device-pixel-ratio backing store.
    let W = 0, H = 0, DPR = 1, raf = 0;
    let model = null;
    const view = { hover: null, pinned: null };
    let geometry = null;

    function resize() {
      const r = canvas.getBoundingClientRect();
      DPR = window.devicePixelRatio || 1;
      W = Math.max(1, r.width); H = Math.max(1, r.height);
      canvas.width = Math.round(W * DPR); canvas.height = Math.round(H * DPR);
      ctx.setTransform(DPR, 0, 0, DPR, 0, 0);
      draw();
    }
    // Upstream line 414.
    if (typeof ResizeObserver === 'function') new ResizeObserver(resize).observe(canvas);

    // Upstream lines 453-454: coalesce painting into one animation frame.
    function draw() { if (!raf) raf = requestAnimationFrame(() => { raf = 0; paint(); }); }

    // Upstream lines 455-457.
    function line(x1, y1, x2, y2, color, w = 1, dash = null) {
      ctx.strokeStyle = color; ctx.lineWidth = w; ctx.setLineDash(dash || []);
      ctx.beginPath(); ctx.moveTo(x1, y1); ctx.lineTo(x2, y2); ctx.stroke(); ctx.setLineDash([]);
    }
    // Upstream lines 458-462.
    function axisTag(y, text, bg, fg = '#fff') {
      ctx.font = fontFamily;
      ctx.fillStyle = bg; ctx.fillRect(plotW() + 1, y - 9, AXIS_W - 2, 18);
      ctx.fillStyle = fg; ctx.textBaseline = 'middle'; ctx.fillText(text, plotW() + 6, y);
    }
    // Upstream line 425.
    const plotW = () => W - AXIS_W;

    // Upstream lines 417-424, reduced to a main pane and a volume pane.
    function panes() {
      const avail = H - TIME_H, volH = Math.min(SUB_H, Math.floor(avail * 0.22));
      const mainH = Math.max(120, avail - volH);
      return [{ key: 'main', y: 0, h: mainH }, { key: 'volume', y: mainH, h: avail - mainH }];
    }

    // Upstream lines 427-428, re-expressed over absolute UTC slots (t / Δ)
    // instead of bar indices, so absent slots keep their width.
    function xOfSlot(slot) {
      const g = geometry;
      return plotW() - (g.lastSlot - slot + RIGHT_PAD) * g.barW - g.barW / 2;
    }
    function slotOfX(x) {
      const g = geometry;
      return g.lastSlot + RIGHT_PAD - Math.floor((plotW() - x) / g.barW);
    }

    // Upstream lines 443-445: price scale with a 16-pixel vertical inset.
    let yScale = { hi: 0n, lo: 0n, top: 0, h: 1 };
    const yOf = (p) => yScale.top + 8 + ratio(yScale.hi - p, yScale.hi - yScale.lo) * (yScale.h - 16);
    function pOfY(y) {
      const span = yScale.hi - yScale.lo;
      if (span === 0n) return yScale.hi;
      const f = Math.max(0, Math.min(1, (y - yScale.top - 8) / (yScale.h - 16)));
      return yScale.hi - (span * BigInt(Math.round(f * 1e6))) / 1000000n;
    }

    function computeGeometry() {
      const rows = model.rows;
      const firstSlot = rows[0].t / model.intervalSeconds;
      const lastSlot = rows[rows.length - 1].t / model.intervalSeconds;
      geometry = { firstSlot, lastSlot, columns: lastSlot - firstSlot + 1 + RIGHT_PAD, barW: Math.max(0.5, plotW() / (lastSlot - firstSlot + 1 + RIGHT_PAD)) };
    }

    // Upstream lines 463-513 (paint), 532 (restore) and 545-554 (crosshair).
    function paint() {
      ctx.fillStyle = COLORS.background; ctx.fillRect(0, 0, W, H);
      if (!model || !model.rows.length) {
        ctx.fillStyle = '#4b5366'; ctx.font = '13px system-ui'; ctx.textBaseline = 'alphabetic';
        ctx.fillText(model && model.emptyText ? model.emptyText : 'Loading…', 20, 30);
        return;
      }
      computeGeometry();
      const P = panes(), main = P[0], vol = P[1];
      // Upstream lines 471-474: price range (every closed candle is visible).
      let ph = 0n, pl = null;
      for (const c of model.rows) { if (c.high > ph) ph = c.high; if (pl === null || c.low < pl) pl = c.low; }
      if (pl === null) { ph = 1n; pl = 0n; }
      // Constant-price guard: give a flat window one unit of range.
      if (ph === pl) { if (pl > 0n) pl -= 1n; else ph += 1n; }
      // Upstream line 475: pad = (ph - pl) * 0.06 || ph * 0.01 || 1.
      let pad = (ph - pl) * 6n / 100n;
      if (pad === 0n) pad = ph / 100n;
      if (pad === 0n) pad = 1n;
      // Upstream line 476.
      yScale = { hi: ph + pad, lo: pl > pad ? pl - pad : 0n, top: main.y, h: main.h };

      // Upstream lines 477-479: watermark.
      ctx.fillStyle = COLORS.watermark; ctx.font = `700 ${Math.min(72, W / 9)}px system-ui`;
      ctx.textAlign = 'center'; ctx.textBaseline = 'middle';
      ctx.fillText(model.watermark || '', plotW() / 2, main.y + main.h / 2); ctx.textAlign = 'left';

      // Upstream lines 480-487: grid and price axis with exact 1-2-5 ticks.
      const step = niceStep(yScale.hi - yScale.lo, Math.max(2, Math.floor(main.h / 60)));
      ctx.font = fontFamily; ctx.textBaseline = 'middle';
      for (let p = ((yScale.lo + step - 1n) / step) * step; p <= yScale.hi; p += step) {
        const y = Math.round(yOf(p)) + 0.5; line(0, y, plotW(), y, COLORS.grid);
        ctx.fillStyle = COLORS.axisText; ctx.fillText(formatPrice(p), plotW() + 6, y);
      }

      // Upstream lines 488-496: time axis and vertical grid, anchored on slots.
      const tStep = niceSlotStep(Math.max(1, Math.ceil(90 / geometry.barW)));
      ctx.textAlign = 'center';
      const firstTick = geometry.firstSlot - (geometry.firstSlot % tStep) + (geometry.firstSlot % tStep === 0 ? 0 : tStep);
      for (let s = firstTick; s <= geometry.lastSlot; s += tStep) {
        const x = Math.round(xOfSlot(s)) + 0.5;
        line(x, 0, x, H - TIME_H, COLORS.gridTime);
        ctx.fillStyle = COLORS.axisText; ctx.fillText(formatTime(s * model.intervalSeconds), x, H - TIME_H / 2);
      }
      ctx.textAlign = 'left';
      // Upstream line 497.
      line(plotW() + 0.5, 0, plotW() + 0.5, H, COLORS.frame); line(0, H - TIME_H + 0.5, W, H - TIME_H + 0.5, COLORS.frame);

      // Upstream line 499: clip to the main pane.
      ctx.save(); ctx.beginPath(); ctx.rect(0, main.y, plotW(), main.h); ctx.clip();
      // Upstream line 500.
      const bw = Math.max(1, geometry.barW * 0.7);
      // Adaptation: missing slots are shaded, never filled with a candle.
      let previousSlot = null;
      for (const c of model.rows) {
        const slot = c.t / model.intervalSeconds;
        if (previousSlot !== null && slot - previousSlot > 1) {
          const x0 = xOfSlot(previousSlot) + geometry.barW / 2, x1 = xOfSlot(slot) - geometry.barW / 2;
          ctx.fillStyle = COLORS.gap; ctx.fillRect(x0, main.y, x1 - x0, main.h);
        }
        previousSlot = slot;
      }
      // Upstream lines 508-513: candle wicks and bodies.
      for (const c of model.rows) {
        const slot = c.t / model.intervalSeconds;
        const x = Math.round(xOfSlot(slot)), up = c.close >= c.open;
        const col = c.zeroTrades ? COLORS.flat : up ? COLORS.up : COLORS.down;
        ctx.fillStyle = col; ctx.fillRect(x, yOf(c.high), 1, Math.max(1, yOf(c.low) - yOf(c.high)));
        const top = yOf(c.open > c.close ? c.open : c.close), bot = yOf(c.open > c.close ? c.close : c.open);
        ctx.fillRect(Math.round(x - bw / 2), top, Math.max(1, Math.round(bw)), Math.max(1, bot - top));
      }
      ctx.restore();
      // Upstream line 532.

      // Upstream lines 498-506, drawn in the dedicated volume pane. Zero
      // total volume yields no bars instead of a division by zero.
      let vmax = 0n;
      for (const c of model.rows) if (c.volume > vmax) vmax = c.volume;
      ctx.save(); ctx.beginPath(); ctx.rect(0, vol.y, plotW(), vol.h); ctx.clip();
      for (const c of model.rows) {
        const x = xOfSlot(c.t / model.intervalSeconds), h = vmax > 0n ? ratio(c.volume, vmax) * (vol.h - 2) : 0;
        ctx.fillStyle = c.zeroTrades ? COLORS.gap : c.close >= c.open ? COLORS.upFill : COLORS.downFill;
        ctx.fillRect(x - bw / 2, vol.y + vol.h - h, bw, h);
      }
      ctx.restore();
      ctx.font = fontFamily; ctx.textBaseline = 'top'; ctx.fillStyle = COLORS.axisText;
      ctx.fillText(formatVolume(vmax), 6, vol.y + 2);

      // Upstream lines 533-542, reduced to the last closed price tag (no
      // quotes, bid or ask exist in this application).
      const lastC = model.rows[model.rows.length - 1], ly = yOf(lastC.close);
      if (ly > main.y && ly < main.y + main.h) {
        const col = lastC.close >= lastC.open ? COLORS.up : COLORS.down;
        line(0, Math.round(ly) + 0.5, plotW(), Math.round(ly) + 0.5, col, 1, [2, 3]);
        axisTag(ly, formatPrice(lastC.close), col, lastC.close >= lastC.open ? '#04140d' : '#fff');
      }

      // Upstream lines 545-554: crosshair with exact price and time tags.
      const hv = view.hover;
      if (hv && hv.x >= 0 && hv.x < plotW() && hv.y < H - TIME_H) {
        line(Math.round(hv.x) + 0.5, 0, Math.round(hv.x) + 0.5, H - TIME_H, COLORS.crosshair, 1, [4, 4]);
        line(0, Math.round(hv.y) + 0.5, plotW(), Math.round(hv.y) + 0.5, COLORS.crosshair, 1, [4, 4]);
        if (hv.y < main.y + main.h) axisTag(hv.y, formatPrice(pOfY(hv.y)), COLORS.tag);
        const tt = formatTime(slotOfX(hv.x) * model.intervalSeconds);
        ctx.font = fontFamily; const tw = ctx.measureText(tt).width + 12;
        ctx.fillStyle = COLORS.tag; ctx.fillRect(hv.x - tw / 2, H - TIME_H + 2, tw, TIME_H - 4);
        ctx.fillStyle = COLORS.tagText; ctx.textAlign = 'center'; ctx.textBaseline = 'middle';
        ctx.fillText(tt, hv.x, H - TIME_H / 2); ctx.textAlign = 'left';
      }

      // Adaptation: outline the pinned candle.
      if (view.pinned !== null) {
        const slot = view.pinned / model.intervalSeconds;
        if (Number.isInteger(slot) && slot >= geometry.firstSlot && slot <= geometry.lastSlot) {
          const x = xOfSlot(slot);
          ctx.strokeStyle = COLORS.selection; ctx.lineWidth = 1;
          ctx.strokeRect(Math.round(x - bw / 2) - 1.5, main.y + 0.5, Math.max(3, Math.round(bw)) + 3, main.h - 1);
        }
      }
    }

    // Upstream lines 712-716: pointer coordinates to slot, time and price.
    function chartPoint(e) {
      const r = canvas.getBoundingClientRect(), x = e.clientX - r.left, y = e.clientY - r.top;
      const slot = geometry ? slotOfX(x) : null;
      return { x, y, slot, inPlot: x >= 0 && x < plotW() && y >= 0 && y < H - TIME_H };
    }

    function findCandle(t) {
      const rows = model ? model.rows : [];
      let lo = 0, hi = rows.length - 1;
      while (lo <= hi) {
        const mid = (lo + hi) >> 1, v = rows[mid].t;
        if (v === t) return rows[mid];
        if (v < t) lo = mid + 1; else hi = mid - 1;
      }
      return null;
    }

    // Resolve a pointer location to a closed candle, a missing slot, or nothing.
    function hitTest(point) {
      if (!model || !geometry || !point.inPlot || point.slot === null) return { kind: 'none' };
      if (point.slot < geometry.firstSlot || point.slot > geometry.lastSlot) return { kind: 'none' };
      const t = point.slot * model.intervalSeconds;
      const candle = findCandle(t);
      return candle ? { kind: 'candle', candle, slot: point.slot } : { kind: 'gap', t, slot: point.slot };
    }

    return {
      resize,
      draw,
      setModel(next) { model = next; draw(); },
      setView(partial) { Object.assign(view, partial); draw(); },
      chartPoint,
      hitTest,
      geometry() { return geometry; },
      slotOfX,
      xOfSlot
    };
  }

  return { createRenderer, niceStep, ratio, niceSlotStep, constants: Object.freeze({ AXIS_W, TIME_H, RIGHT_PAD }) };
})();
