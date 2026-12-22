//! Embedded UI resources, strict content security policy, and typed IPC.
//!
//! This module performs no network access. Untrusted text never reaches the
//! page as markup or script: the webview only receives `serde_json`-serialized,
//! typed values through [`render_update_script`].

use serde::{Deserialize, Serialize};

use crate::kraken::{ErrorCategory, Snapshot, SnapshotJson};

/// Authored page shell. Markers are replaced exactly once by [`assemble_html`].
pub const INDEX_HTML: &str = include_str!("../web/index.html");
/// Authored application logic (IPC adapter, state, formatting, interaction).
pub const APP_JS: &str = include_str!("../web/app.js");
/// MIT-derived Canvas renderer; see `third_party/opentick/PROVENANCE.md`.
pub const CHART_JS: &str = include_str!("../third_party/opentick/chart.js");
/// Verbatim upstream MIT notice (Git blob `9b61bca6…`).
pub const OPENTICK_LICENSE: &str = include_str!("../third_party/opentick/LICENSE");

const CSP_MARKER: &str = "<!-- @@CSP@@ -->";
const SCRIPT_MARKER_CHART: &str = "<!-- @@SCRIPT:chart.js@@ -->";
const SCRIPT_MARKER_APP: &str = "<!-- @@SCRIPT:app.js@@ -->";
const LICENSE_MARKER: &str = "<!-- @@LICENSE@@ -->";

/// Required CSP directives. Script and style hashes are appended by
/// [`csp_policy`]; `'unsafe-inline'`, `'unsafe-eval'` and any network or frame
/// source are deliberately absent.
const CSP_BASE: &str = "default-src 'none'; script-src-attr 'none'; img-src 'none'; font-src 'none'; connect-src 'none'; frame-src 'none'; child-src 'none'; object-src 'none'; embed-src 'none'; form-action 'none'; base-uri 'none'; worker-src 'none'; manifest-src 'none'; media-src 'none'; frame-ancestors 'none'";

/// Maximum accepted IPC body size. A refresh request is well under 100 bytes.
const IPC_BODY_LIMIT: usize = 512;

fn replace_once(haystack: &str, needle: &str, replacement: &str) -> String {
    let mut parts = haystack.splitn(2, needle);
    let head = parts.next().unwrap_or_default();
    let tail = match parts.next() {
        Some(tail) => tail,
        None => panic!("marker not found: {needle}"),
    };
    assert!(
        !tail.contains(needle),
        "marker must occur exactly once: {needle}"
    );
    format!("{head}{replacement}{tail}")
}

fn extract_single(haystack: &str, open: &str, close: &str) -> String {
    let start = haystack
        .find(open)
        .unwrap_or_else(|| panic!("missing {open}"));
    let rest = &haystack[start + open.len()..];
    let end = rest
        .find(close)
        .unwrap_or_else(|| panic!("missing {close}"));
    let content = &rest[..end];
    assert!(
        !content.contains(open),
        "expected exactly one {open} block"
    );
    content.to_string()
}

/// Build the strict policy for the given inline script and style contents.
pub fn csp_policy(scripts: &[&str], styles: &[&str]) -> String {
    let mut policy = String::from(CSP_BASE);
    policy.push_str("; script-src");
    for script in scripts {
        policy.push_str(" 'sha256-");
        policy.push_str(&base64(&sha256(script.as_bytes())));
        policy.push('\'');
    }
    policy.push_str("; style-src");
    for style in styles {
        policy.push_str(" 'sha256-");
        policy.push_str(&base64(&sha256(style.as_bytes())));
        policy.push('\'');
    }
    policy
}

/// Minimal HTML escaping for text content. The upstream MIT notice contains
/// none of these characters, so the embedded notice stays byte-identical.
fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Assemble the single in-memory page loaded into the webview.
///
/// Every script and stylesheet is inline and hash-pinned by the CSP; there is
/// no external resource of any kind. The MIT notice is embedded verbatim in
/// the Third-Party Notices view.
pub fn assemble_html() -> String {
    let style = extract_single(INDEX_HTML, "<style>", "</style>");
    let scripts = [CHART_JS, APP_JS];
    for script in scripts {
        assert!(
            !script.contains("</script") && !script.contains("<!--"),
            "embedded script contains markup delimiters"
        );
    }
    let policy = csp_policy(&scripts, &[&style]);
    let html = replace_once(
        INDEX_HTML,
        CSP_MARKER,
        &format!("<meta http-equiv=\"Content-Security-Policy\" content=\"{policy}\">"),
    );
    let html = replace_once(&html, LICENSE_MARKER, &escape_html(OPENTICK_LICENSE));
    let html = replace_once(
        &html,
        SCRIPT_MARKER_CHART,
        &format!("<script>{CHART_JS}</script>"),
    );
    replace_once(&html, SCRIPT_MARKER_APP, &format!("<script>{APP_JS}</script>"))
}

// ---------- market and interval vocabulary ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Market {
    ADA,
    BTC,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Interval {
    #[serde(rename = "1D")]
    D1,
    #[serde(rename = "4H")]
    H4,
}

impl Market {
    /// Display label used in the UI.
    pub const fn label(self) -> &'static str {
        match self {
            Market::ADA => "ADA/EUR",
            Market::BTC => "BTC/EUR",
        }
    }

    /// Stable slot index across the four retained `(market, interval)` slots.
    pub const fn index(self) -> usize {
        match self {
            Market::ADA => 0,
            Market::BTC => 1,
        }
    }
}

impl Interval {
    pub const fn label(self) -> &'static str {
        match self {
            Interval::D1 => "1D",
            Interval::H4 => "4H",
        }
    }

    /// Interval length in seconds (`Δ`).
    pub const fn seconds(self) -> u64 {
        match self {
            Interval::D1 => 86_400,
            Interval::H4 => 14_400,
        }
    }

    pub const fn index(self) -> usize {
        match self {
            Interval::D1 => 0,
            Interval::H4 => 1,
        }
    }
}

/// `(market, interval)` slot key for the four retained snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SlotKey {
    pub market: Market,
    pub interval: Interval,
}

impl SlotKey {
    pub const fn new(market: Market, interval: Interval) -> Self {
        Self { market, interval }
    }

    pub const fn index(self) -> usize {
        self.market.index() * 2 + self.interval.index()
    }
}

// ---------- typed IPC ----------

/// The only request the page may send. Unknown fields, unknown kinds, extra
/// nested values, non-integer generations and oversized bodies are rejected.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RefreshRequest {
    pub kind: String,
    pub generation: u64,
    pub market: Market,
    pub interval: Interval,
}

/// Parse one IPC body into a refresh request.
pub fn parse_request(body: &str) -> Result<RefreshRequest, String> {
    if body.len() > IPC_BODY_LIMIT {
        return Err("ipc body too large".into());
    }
    if !body.is_ascii() {
        return Err("ipc body must be ascii".into());
    }
    let request: RefreshRequest =
        serde_json::from_str(body).map_err(|_| "ipc request malformed".to_string())?;
    if request.kind != "refresh" {
        return Err("ipc kind rejected".into());
    }
    Ok(request)
}

/// Serialize one typed update for delivery to `window.adaReceive`.
///
/// Returns an error instead of a script if the serialized payload is not pure
/// ASCII, which keeps it a safe JavaScript object literal.
pub fn render_update_script<T: Serialize>(update: &T) -> Result<String, String> {
    let json = serde_json::to_string(update).map_err(|_| "update not serializable".to_string())?;
    if !json.is_ascii() || json.contains("</script") {
        return Err("update not ascii-safe".into());
    }
    Ok(format!("window.adaReceive({json});"))
}

// ---------- request-generation state machine ----------

/// Page-visible state of one `(market, interval)` slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotState {
    Loading,
    Ready,
    Refreshing,
    RetainedAfterError,
    Unavailable,
}

/// Typed update delivered to the page.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum IpcUpdate {
    Snapshot(SnapshotJson),
    Failure {
        generation: u64,
        market: Market,
        interval: Interval,
        category: ErrorCategory,
    },
}

/// Main-thread state: at most one validated snapshot per slot, one active
/// `(generation, slot)`, and a strictly increasing generation counter.
#[derive(Debug)]
pub struct AppCore {
    slots: [Option<Snapshot>; 4],
    /// The latest accepted intent; only its completions may change state.
    active: Option<(u64, SlotKey)>,
    /// `(generation, slot, ok)` of the last completion that was applied.
    applied: Option<(u64, SlotKey, bool)>,
    last_generation: u64,
}

impl Default for AppCore {
    fn default() -> Self {
        Self {
            slots: [None, None, None, None],
            active: None,
            applied: None,
            last_generation: 0,
        }
    }
}

impl AppCore {
    /// Accept a page intent. Replays and older generations are dropped.
    pub fn accept_intent(&mut self, request: RefreshRequest) -> Option<(u64, SlotKey)> {
        if request.generation <= self.last_generation {
            return None;
        }
        self.last_generation = request.generation;
        let slot = SlotKey::new(request.market, request.interval);
        self.active = Some((request.generation, slot));
        self.applied = None;
        Some((request.generation, slot))
    }

    /// Apply a worker completion. Anything that is not the exact active
    /// `(generation, slot)` — a delayed success or a late error for a
    /// superseded view — is discarded without touching any state.
    pub fn on_complete(
        &mut self,
        generation: u64,
        slot: SlotKey,
        result: Result<Snapshot, ErrorCategory>,
    ) -> Option<IpcUpdate> {
        if self.active != Some((generation, slot)) {
            return None;
        }
        match result {
            Ok(snapshot) => {
                self.slots[slot.index()] = Some(snapshot.clone());
                self.applied = Some((generation, slot, true));
                Some(IpcUpdate::Snapshot(snapshot.to_json(generation)))
            }
            Err(category) => {
                self.applied = Some((generation, slot, false));
                Some(IpcUpdate::Failure {
                    generation,
                    market: slot.market,
                    interval: slot.interval,
                    category,
                })
            }
        }
    }

    /// Current state of one slot from the native side's point of view.
    pub fn state(&self, slot: SlotKey) -> SlotState {
        let has_snapshot = self.slots[slot.index()].is_some();
        if let Some((generation, active_slot, ok)) = self.applied {
            if self.active == Some((generation, active_slot)) && active_slot == slot {
                return match (ok, has_snapshot) {
                    (true, _) => SlotState::Ready,
                    (false, true) => SlotState::RetainedAfterError,
                    (false, false) => SlotState::Unavailable,
                };
            }
        }
        match (self.active, has_snapshot) {
            (Some((_, active_slot)), true) if active_slot == slot => SlotState::Refreshing,
            (Some((_, active_slot)), false) if active_slot == slot => SlotState::Loading,
            (_, true) => SlotState::Ready,
            (_, false) => SlotState::Unavailable,
        }
    }

    pub fn snapshot(&self, slot: SlotKey) -> Option<&Snapshot> {
        self.slots[slot.index()].as_ref()
    }

    /// Drop every in-memory snapshot.
    pub fn clear(&mut self) {
        self.slots = [None, None, None, None];
        self.active = None;
        self.applied = None;
    }
}

// ---------- SHA-256 (FIPS 180-4) and base64 ----------

const K: [u32; 64] = [
    0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5, 0x3956_c25b, 0x59f1_11f1, 0x923f_82a4,
    0xab1c_5ed5, 0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3, 0x72be_5d74, 0x80de_b1fe,
    0x9bdc_06a7, 0xc19b_f174, 0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc, 0x2de9_2c6f,
    0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da, 0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7,
    0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967, 0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc,
    0x5338_0d13, 0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85, 0xa2bf_e8a1, 0xa81a_664b,
    0xc24b_8b70, 0xc76c_51a3, 0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070, 0x19a4_c116,
    0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5, 0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
    0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208, 0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7,
    0xc671_78f2,
];

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09_e667, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a, 0x510e_527f, 0x9b05_688c, 0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i)) as usize & 0x3f] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEX: &[u8; 16] = b"0123456789abcdef";

    fn hex(bytes: &[u8]) -> String {
        bytes
            .iter()
            .flat_map(|b| [HEX[(b >> 4) as usize], HEX[(b & 0xf) as usize]])
            .map(char::from)
            .collect()
    }

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn base64_known_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
    }

    #[test]
    fn assembled_html_pins_every_inline_resource() {
        let html = assemble_html();
        let style = extract_single(INDEX_HTML, "<style>", "</style>");
        let policy = csp_policy(&[CHART_JS, APP_JS], &[&style]);
        assert!(html.contains(&format!(
            "<meta http-equiv=\"Content-Security-Policy\" content=\"{policy}\">"
        )));
        assert!(html.contains(&format!("<script>{APP_JS}</script>")));
        assert!(html.contains(&format!("<script>{CHART_JS}</script>")));
        assert!(html.contains("<pre id=\"mitNotice\">MIT License"));
        assert!(!html.contains("@@"));
        for needle in [
            "connect-src 'none'",
            "frame-src 'none'",
            "form-action 'none'",
            "default-src 'none'",
        ] {
            assert!(html.contains(needle), "missing {needle}");
        }
        for forbidden in ["'unsafe-inline'", "'unsafe-eval'", "http:", "https:", "src=\"", "href=\""] {
            assert!(!html.contains(forbidden), "forbidden {forbidden}");
        }
    }

    #[test]
    fn parse_request_accepts_exactly_the_refresh_shape() {
        let ok = r#"{"kind":"refresh","generation":1,"market":"ADA","interval":"1D"}"#;
        let parsed = parse_request(ok).unwrap();
        assert_eq!(parsed, RefreshRequest { kind: "refresh".into(), generation: 1, market: Market::ADA, interval: Interval::D1 });
        assert_eq!(parsed.market.index(), 0);
        assert_eq!(SlotKey::new(Market::BTC, Interval::H4).index(), 3);
        assert_eq!(Interval::H4.seconds(), 14_400);
        assert_eq!(Interval::D1.seconds(), 86_400);
        for bad in [
            r#"{"kind":"refresh","generation":1,"market":"ADA","interval":"1W"}"#,
            r#"{"kind":"refresh","generation":1,"market":"ETH","interval":"1D"}"#,
            r#"{"kind":"refresh","generation":-1,"market":"ADA","interval":"1D"}"#,
            r#"{"kind":"refresh","generation":1.5,"market":"ADA","interval":"1D"}"#,
            r#"{"kind":"refresh","generation":1,"market":"ADA","interval":"1D","url":"x"}"#,
            r#"{"kind":"refresh","generation":1}"#,
            r#"{"kind":"navigate","generation":1,"market":"ADA","interval":"1D"}"#,
            r#"[{"kind":"refresh","generation":1,"market":"ADA","interval":"1D"}]"#,
            "not json",
            "",
        ] {
            assert!(parse_request(bad).is_err(), "accepted {bad}");
        }
        let huge = format!("{{\"kind\":\"refresh\",\"generation\":1,\"market\":\"ADA\",\"interval\":\"1D\",\"x\":\"{}\"}}", "a".repeat(600));
        assert!(parse_request(&huge).is_err());
    }

    #[test]
    fn update_script_wraps_typed_json_only() {
        #[derive(Serialize)]
        struct Demo {
            text: String,
            number: u64,
        }
        let script = render_update_script(&Demo { text: "Closed through 2026-01-01 00:00 UTC".into(), number: 720 }).unwrap();
        assert_eq!(script, "window.adaReceive({\"text\":\"Closed through 2026-01-01 00:00 UTC\",\"number\":720});");
        let bad = render_update_script(&Demo { text: "é".into(), number: 1 });
        assert!(bad.is_err());
    }

    // ---------- static hazard exclusion and provenance ----------

    /// Lowercased identifier tokens of a script or markup asset.
    fn tokens(text: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut current = String::new();
        for c in text.chars() {
            if c.is_ascii_alphanumeric() || c == '_' {
                current.push(c.to_ascii_lowercase());
            } else if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
        }
        if !current.is_empty() {
            out.push(current);
        }
        out
    }

    const FORBIDDEN_SUBSTRINGS: &[&str] = &[
        "fetch(",
        "XMLHttpRequest",
        "WebSocket",
        "EventSource",
        "sendBeacon",
        "localStorage",
        "sessionStorage",
        "indexedDB",
        "Math.random",
        "eval(",
        "new Function",
        "innerHTML",
        "insertAdjacentHTML",
        "outerHTML",
        "document.write",
        "import(",
        "window.open",
        "location.href",
        "location.assign",
        "location.replace",
        "http:",
        "https:",
        "LiveBackend",
        "LocalBackend",
        "RemoteBackend",
        "PaperEngine",
        "binance",
        "javascript:",
        " onclick",
        " onload",
        " oninput",
        " onchange",
        " onsubmit",
        " onerror",
        "<form",
        "<iframe",
        "<img",
        "<link",
        "<a ",
        " src=",
        "integrity=",
    ];

    const FORBIDDEN_IDENTIFIERS: &[&str] = &[
        "order", "orders", "ticket", "tickets", "equity", "account", "accounts", "leverage",
        "replay", "paper", "simulation", "simulated", "simulate", "balance",
    ];

    fn assert_clean(name: &str, text: &str) {
        for needle in FORBIDDEN_SUBSTRINGS {
            assert!(!text.contains(needle), "{name} contains forbidden {needle:?}");
        }
        let found = tokens(text);
        for identifier in FORBIDDEN_IDENTIFIERS {
            assert!(
                !found.iter().any(|t| t == identifier),
                "{name} contains forbidden identifier {identifier:?}"
            );
        }
    }

    #[test]
    fn production_assets_exclude_every_upstream_hazard() {
        assert_clean("index.html", INDEX_HTML);
        assert_clean("app.js", APP_JS);
        assert_clean("chart.js", CHART_JS);
        for timer in ["setInterval", "setTimeout", "requestIdleCallback"] {
            assert!(!CHART_JS.contains(timer), "chart.js timer {timer}");
        }
        let html = assemble_html();
        assert_clean("assembled", &html);
        assert!(!html.contains("@@"));
    }

    #[test]
    fn production_assets_contain_the_derived_renderer_and_notice() {
        for needle in [
            "Copyright (c) 2026 RitOnchain",
            "5ca2a77fc4cc3e97cfd19509753653a6c237b265",
            "1b9ac28078fc212e53c32dae6ac1777e48e9ac01",
            "'#16c784'",
            "'#ea3943'",
            "requestAnimationFrame",
            "setLineDash",
            "measureText",
            "devicePixelRatio",
            "getBoundingClientRect",
            "AXIS_W",
            "TIME_H",
            "RIGHT_PAD",
            "Upstream lines 408-413",
            "Upstream lines 427-428",
            "Upstream lines 443-445",
            "Upstream lines 453-454",
            "Upstream lines 463-513",
            "Upstream line 475",
            "Upstream lines 480-487",
            "Upstream lines 488-496",
            "Upstream lines 508-513",
            "Upstream line 532",
            "Upstream lines 545-554",
            "Upstream lines 712-716",
            "niceStep",
            "BigInt",
            "hitTest",
        ] {
            assert!(CHART_JS.contains(needle), "chart.js missing {needle:?}");
        }
        assert!(OPENTICK_LICENSE.starts_with("MIT License\n\nCopyright (c) 2026 RitOnchain\n"));
        assert!(OPENTICK_LICENSE.contains("Permission is hereby granted, free of charge, to any person obtaining a copy"));
        assert!(OPENTICK_LICENSE.contains("THE SOFTWARE IS PROVIDED \"AS IS\""));
        assert_eq!(OPENTICK_LICENSE.len(), 1067);
        let html = assemble_html();
        assert!(html.contains(OPENTICK_LICENSE), "verbatim MIT notice missing from page");
        assert!(html.contains("Third-Party Notices"));
        assert!(html.contains("<script>/*!\n * chart.js"));
        assert!(html.contains("window.AdaChart = (function () {"));
        assert!(APP_JS.contains("adaReceive"));
    }

    #[test]
    fn csp_hashes_cover_both_scripts_and_the_style() {
        let html = assemble_html();
        let style = extract_single(INDEX_HTML, "<style>", "</style>");
        let expected = csp_policy(&[CHART_JS, APP_JS], &[&style]);
        assert!(html.contains(&format!("content=\"{expected}\"")));
        assert!(expected.matches("sha256-").count() == 3);
        assert!(expected.contains("; script-src 'sha256-"));
    }
}
