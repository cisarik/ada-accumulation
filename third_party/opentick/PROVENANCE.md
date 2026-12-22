# OpenTick Provenance

This directory contains a Canvas renderer derived from the OpenTick terminal
and the verbatim upstream MIT license. It is the only third-party code in the
repository, and it is the only place the MIT notice applies. The repository as
a whole is not MIT-licensed and has no project-wide license file.

## Upstream identity

| Item | Value |
|---|---|
| Repository | `https://github.com/RitOnchain/opentick` |
| Commit | `5ca2a77fc4cc3e97cfd19509753653a6c237b265` |
| Tree | `6626cf783ae49424f4efa06e07d719bf81b75a9f` |
| License file | `LICENSE`, Git blob `9b61bca687d973ab6b086522e78dde5ae95fce3d` |
| Chart source | `web/terminal.src.html`, Git blob `1b9ac28078fc212e53c32dae6ac1777e48e9ac01` |
| Excluded source | `web/engine.js`, Git blob `e068441c95b2c587a8d744292d4ebff993b6ee9e` |

`LICENSE` in this directory is the upstream license byte for byte. Nothing
from `web/engine.js` is used: that file implements data providers, indicators,
paper trading, replay and the remote API facade, none of which the chart
viewer needs.

## Extracted regions

`chart.js` derives only from these `web/terminal.src.html` line ranges.

| Upstream lines | Upstream content | Use in `chart.js` |
|---|---|---|
| 405–414 | Canvas sizing, device-pixel-ratio transform, resize observation | `resize`, axis and pane constants |
| 425–428 | Plot width, right padding, `xOf`/`idxOf` coordinate mapping | `plotW`, `RIGHT_PAD`, `xOfSlot`, `slotOfX` |
| 443–449 | Price scale, `yOf`, `pOfY`, visible range | `yScale`, `yOf`, `pOfY` |
| 452–457 | Animation-frame scheduling, `line` helper | `draw`, `line` |
| 463–472 | Paint entry, background, empty state, panes, price range | `paint` prologue |
| 475–476 | Range padding and scale assignment | padding and `yScale` |
| 480–513 | Grid, price axis, time axis, volume bars, candle wicks and bodies | axis, gap shading, volume pane, candles |
| 532 | Drawing-context restore | `ctx.restore()` |
| 545–554 | Crosshair with price and time tags | crosshair block |
| 712–714 | Pointer coordinates to bar index and time | `chartPoint` |

Every adapted block in `chart.js` names its upstream line range in a comment.
The recognizable upstream drawing loops and geometry are preserved: the
`for` loops over grid steps and time steps, the wick-plus-body candle drawing,
the volume bar proportion, the dashed crosshair and the axis tags.

## Adaptations

1. Global terminal state (`S.data`, `S.view`, `S.ind`, `S.maps`, `S.quotes`,
   `S.replay`) is replaced by explicit inputs: a model with closed candles and
   a view with hover and pinned state.
2. Bar-index time is replaced by UTC interval slots (`t / Δ`). Horizontal
   position depends on elapsed time, so a missing candle keeps its real width
   and is shaded as a gap instead of being interpolated or compressed.
3. Floating-point prices are replaced by `BigInt` scaled integers. Only
   bounded pixel ratios are converted to `Number`. Axis ticks follow the exact
   `1–2–5` ladder, and labels are exact strings supplied by the caller.
4. Indicator overlays, sub-panes, bid/ask tags, live quote tags, execution
   markers, drawings and legends are removed. The last-price tag becomes a
   last-closed-price tag.
5. The volume overlay becomes a dedicated volume pane. Constant-price windows
   receive one unit of range, and an all-zero volume window draws no bars.
6. Local-time formatting, two-decimal price formatting and upstream
   two-decimal volume formatting are replaced by caller-supplied exact UTC and
   decimal formatters.
7. The pinned selection outline and gap shading are additions that use the
   same geometry.

## Excluded hazards

No part of the following exists in `chart.js`, `web/app.js` or `web/index.html`:
backend classes, demo or exchange hosts, sockets, browser networking
primitives, browser storage, generated prices, order tickets, account or
equity panels, replay, or any simulated-data fallback. Automated tests in
`src/ui.rs` assert their absence and the presence of the derived renderer and
the MIT notice in the embedded page.

## Verification commands

Run from the repository root:

```sh
git hash-object third_party/opentick/LICENSE
# 9b61bca687d973ab6b086522e78dde5ae95fce3d

curl -fsSL https://raw.githubusercontent.com/RitOnchain/opentick/5ca2a77fc4cc3e97cfd19509753653a6c237b265/web/terminal.src.html | git hash-object --stdin
# 1b9ac28078fc212e53c32dae6ac1777e48e9ac01

git ls-remote --symref https://github.com/RitOnchain/opentick.git HEAD refs/heads/main
# 5ca2a77fc4cc3e97cfd19509753653a6c237b265

"$HOME/.cargo/bin/cargo" test --locked ui::tests
node tests/browser.mjs
```
