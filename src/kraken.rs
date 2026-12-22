//! Kraken Spot public market-data core: fixed HTTPS endpoints, typed response
//! validation, exact scaled decimals, closed-candle finality, and error
//! classification.
//!
//! Nothing here writes to disk, logs payloads, polls periodically, or retries.
//! Every numeric price or volume is an exact scaled integer (`u128`); binary
//! floating point is never used for market values.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;

use crate::ui::{Interval, Market, SlotKey};

/// Fixed unauthenticated endpoints. Never built from page input.
pub const ASSET_PAIRS_URL: &str = "https://api.kraken.com/0/public/AssetPairs?pair=ADAEUR,XBTEUR";
pub const OHLC_URL_PREFIX: &str = "https://api.kraken.com/0/public/OHLC?pair=";
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub const TOTAL_TIMEOUT: Duration = Duration::from_secs(15);
/// Hard response-body cap (2 MiB) independent of `Content-Length`.
pub const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
/// A usable closed view needs at least the last closed candle plus `U`.
pub const MIN_ROWS: usize = 2;
/// Kraken documents 720 committed entries plus the current one.
pub const MAX_ROWS: usize = 721;
/// Decimal strings longer than this are rejected before any parsing.
const MAX_DECIMAL_LEN: usize = 64;
const USER_AGENT: &str = concat!("ada-accumulation/", env!("CARGO_PKG_VERSION"));

// ---------- pair contract ----------

/// The verified Kraken contract for one market.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairContract {
    pub market: Market,
    /// REST `pair` query value.
    pub rest_pair: &'static str,
    /// Key of the OHLC result dictionary.
    pub result_key: &'static str,
    pub altname: &'static str,
    pub wsname: &'static str,
    pub base: &'static str,
    pub quote: &'static str,
    pub price_decimals: u32,
    pub volume_decimals: u32,
}

pub const ADA: PairContract = PairContract {
    market: Market::ADA,
    rest_pair: "ADAEUR",
    result_key: "ADAEUR",
    altname: "ADAEUR",
    wsname: "ADA/EUR",
    base: "ADA",
    quote: "ZEUR",
    price_decimals: 6,
    volume_decimals: 8,
};

pub const BTC: PairContract = PairContract {
    market: Market::BTC,
    rest_pair: "XBTEUR",
    result_key: "XXBTZEUR",
    altname: "XBTEUR",
    wsname: "XBT/EUR",
    base: "XXBT",
    quote: "ZEUR",
    price_decimals: 1,
    volume_decimals: 8,
};

pub const fn contract(market: Market) -> PairContract {
    match market {
        Market::ADA => ADA,
        Market::BTC => BTC,
    }
}

/// Exact OHLC endpoint for one view.
pub fn ohlc_url(market: Market, interval: Interval) -> String {
    format!(
        "{OHLC_URL_PREFIX}{}&interval={}",
        contract(market).rest_pair,
        interval.seconds() / 60
    )
}

/// AssetPairs metadata retained in memory after successful validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValidatedPairs {
    pub ada: PairContract,
    pub btc: PairContract,
}

// ---------- exact decimals ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecimalError {
    Empty,
    TooLong,
    NotAscii,
    Negative,
    Malformed,
    ExcessPrecision,
    Overflow,
}

/// Parse a decimal string into a scaled integer (`value * 10^scale`).
///
/// Accepts ASCII digits with at most one `.`. A negative sign, any other
/// character, an empty integer or fraction part, and overflow are rejected.
/// Digits beyond `scale` are accepted only when they are all zeroes, so the
/// conversion is always lossless.
pub fn parse_scaled(text: &str, scale: u32) -> Result<u128, DecimalError> {
    use DecimalError::*;
    if text.is_empty() {
        return Err(Empty);
    }
    if text.len() > MAX_DECIMAL_LEN {
        return Err(TooLong);
    }
    if !text.is_ascii() {
        return Err(NotAscii);
    }
    if let Some(stripped) = text.strip_prefix('-') {
        return Err(if stripped.is_empty() { Malformed } else { Negative });
    }
    let (int_part, frac_part) = match text.split_once('.') {
        Some((int_part, frac_part)) => (int_part, Some(frac_part)),
        None => (text, None),
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(int_part) {
        return Err(Malformed);
    }
    let mut frac_kept = String::new();
    if let Some(frac) = frac_part {
        if !digits(frac) {
            return Err(Malformed);
        }
        if frac.len() > scale as usize {
            if !frac.bytes().skip(scale as usize).all(|b| b == b'0') {
                return Err(ExcessPrecision);
            }
            frac_kept.push_str(&frac[..scale as usize]);
        } else {
            frac_kept.push_str(frac);
        }
    }
    while frac_kept.len() < scale as usize {
        frac_kept.push('0');
    }
    let mut value: u128 = 0;
    for b in int_part.bytes().chain(frac_kept.bytes()) {
        value = value
            .checked_mul(10)
            .and_then(|v| v.checked_add(u128::from(b - b'0')))
            .ok_or(Overflow)?;
    }
    Ok(value)
}

/// Inverse of [`parse_scaled`]: exact fixed-point text with `decimals` digits.
pub fn format_scaled(value: u128, decimals: u32) -> String {
    let factor = 10u128
        .checked_pow(decimals)
        .expect("decimals within 8");
    let (int_part, frac_part) = if decimals == 0 {
        (value, 0)
    } else {
        (value / factor, value % factor)
    };
    if decimals == 0 {
        return int_part.to_string();
    }
    format!("{int_part}.{frac_part:0width$}", width = decimals as usize)
}

// ---------- candles and finality ----------

/// One closed candle with exact scaled integers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candle {
    /// UTC opening epoch seconds; aligned to the interval.
    pub t: u64,
    pub open: u128,
    pub high: u128,
    pub low: u128,
    pub close: u128,
    pub vwap: u128,
    /// Base-asset volume scaled by `volume_decimals`.
    pub volume: u128,
    pub count: u64,
    /// Flat row with zero trades, vwap and volume (see `validate_candle`).
    pub zero_trades: bool,
}

/// Request and response UTC clock bounds used to place `U` in time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockBounds {
    pub request_at: u64,
    pub response_at: u64,
}

/// Result of finality validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finalized {
    /// Every retained closed candle, oldest first. Missing slots are simply
    /// absent and are never interpolated.
    pub rows: Vec<Candle>,
    /// `result.last`: opening time of the last committed candle.
    pub cursor: u64,
    /// Opening time of the discarded uncommitted candle.
    pub current_open: u64,
    /// Displayed cutoff `cursor + Δ`: everything before it is closed.
    pub cutoff: u64,
    /// The candle opening at `cutoff` has already closed by the local clock,
    /// so the view is behind and should be refreshed.
    pub boundary_elapsed: bool,
}

/// Failure categories shown verbatim in the interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ErrorCategory {
    Connect,
    Tls,
    Timeout,
    Transport,
    HttpStatus { code: u16 },
    RateLimited { retry_after_seconds: Option<u64> },
    KrakenError,
    Contract,
    MalformedJson,
    Schema,
    DecimalPrecision,
    CursorMismatch,
    EmptyHistory,
    OversizedResponse,
    StaleWindow,
    ClockInconsistent,
}

impl ErrorCategory {
    /// Short human-readable label (no payload content).
    pub const fn label(self) -> &'static str {
        match self {
            ErrorCategory::Connect => "connection failed",
            ErrorCategory::Tls => "TLS failure",
            ErrorCategory::Timeout => "request timed out",
            ErrorCategory::Transport => "network transport failure",
            ErrorCategory::HttpStatus { .. } => "unexpected HTTP status",
            ErrorCategory::RateLimited { .. } => "rate limited by Kraken",
            ErrorCategory::KrakenError => "Kraken reported an error",
            ErrorCategory::Contract => "pair contract mismatch",
            ErrorCategory::MalformedJson => "malformed JSON",
            ErrorCategory::Schema => "response schema mismatch",
            ErrorCategory::DecimalPrecision => "unrepresentable decimal",
            ErrorCategory::CursorMismatch => "finality cursor mismatch",
            ErrorCategory::EmptyHistory => "no closed candles",
            ErrorCategory::OversizedResponse => "response too large",
            ErrorCategory::StaleWindow => "stale candle window",
            ErrorCategory::ClockInconsistent => "clock or window inconsistent",
        }
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn as_u64(value: &Value) -> Option<u64> {
    match value {
        Value::Number(n) if n.is_u64() => n.as_u64(),
        _ => None,
    }
}

fn as_str<'a>(value: &'a Value) -> Option<&'a str> {
    value.as_str()
}

/// Validate an `AssetPairs` body against the fixed contract.
pub fn validate_asset_pairs(body: &[u8]) -> Result<ValidatedPairs, ErrorCategory> {
    let text = std::str::from_utf8(body).map_err(|_| ErrorCategory::MalformedJson)?;
    let root: Value = serde_json::from_str(text).map_err(|_| ErrorCategory::MalformedJson)?;
    let obj = root.as_object().ok_or(ErrorCategory::Schema)?;
    match obj.get("error") {
        Some(Value::Array(errors)) if errors.iter().all(|e| e.is_string()) => {
            if !errors.is_empty() {
                return Err(ErrorCategory::KrakenError);
            }
        }
        _ => return Err(ErrorCategory::Schema),
    }
    let result = obj
        .get("result")
        .and_then(Value::as_object)
        .ok_or(ErrorCategory::Schema)?;
    let expect = [ADA, BTC];
    let keys: Vec<&String> = result.keys().collect();
    if keys.len() != expect.len() {
        return Err(ErrorCategory::Contract);
    }
    for pair in expect {
        let entry = result
            .get(pair.result_key)
            .and_then(Value::as_object)
            .ok_or(ErrorCategory::Contract)?;
        let string_field = |name: &str| entry.get(name).and_then(as_str);
        if string_field("altname") != Some(pair.altname)
            || string_field("wsname") != Some(pair.wsname)
            || string_field("base") != Some(pair.base)
            || string_field("quote") != Some(pair.quote)
        {
            return Err(ErrorCategory::Contract);
        }
        for (field, expected) in [
            ("pair_decimals", pair.price_decimals as u64),
            ("lot_decimals", pair.volume_decimals as u64),
        ] {
            if entry.get(field).and_then(as_u64) != Some(expected) {
                return Err(ErrorCategory::Contract);
            }
        }
    }
    Ok(ValidatedPairs { ada: ADA, btc: BTC })
}

/// Validate one raw row into a [`Candle`], enforcing decimal grammar and
/// OHLC consistency. `previous` is the retained candle immediately before it
/// in the response, when adjacent.
fn validate_candle(
    raw: &Value,
    pair: PairContract,
    previous: Option<Candle>,
    delta: u64,
) -> Result<Candle, ErrorCategory> {
    let row = raw.as_array().ok_or(ErrorCategory::Schema)?;
    if row.len() != 8 {
        return Err(ErrorCategory::Schema);
    }
    let t = as_u64(&row[0]).ok_or(ErrorCategory::Schema)?;
    let count = as_u64(&row[7]).ok_or(ErrorCategory::Schema)?;
    let price = |v: &Value| -> Result<u128, ErrorCategory> {
        match v.as_str() {
            Some(s) => parse_scaled(s, pair.price_decimals),
            None => Err(DecimalError::Malformed),
        }
        .map_err(|_| ErrorCategory::DecimalPrecision)
    };
    let volume = match row[6].as_str() {
        Some(s) => parse_scaled(s, pair.volume_decimals),
        None => Err(DecimalError::Malformed),
    }
    .map_err(|_| ErrorCategory::DecimalPrecision)?;
    let open = price(&row[1])?;
    let high = price(&row[2])?;
    let low = price(&row[3])?;
    let close = price(&row[4])?;
    let vwap = price(&row[5])?;
    if !(low <= open && open <= high && low <= close && close <= high) {
        return Err(ErrorCategory::Schema);
    }
    let mut candle = Candle {
        t,
        open,
        high,
        low,
        close,
        vwap,
        volume,
        count,
        zero_trades: false,
    };
    if count == 0 {
        // A genuine zero-trade interval is flat, carries no vwap or volume,
        // and continues the adjacent prior close. Anything else is inconsistent.
        let flat = open == high && high == low && low == close;
        let adjacent_prior_ok = match previous {
            Some(prev) if prev.t + delta == t => prev.close == open,
            _ => true,
        };
        if !flat || vwap != 0 || volume != 0 || !adjacent_prior_ok {
            return Err(ErrorCategory::Schema);
        }
        candle.zero_trades = true;
    }
    Ok(candle)
}

/// Full finality validation of one OHLC response body.
///
/// 1. HTTP status was already checked; here `error` must be empty, the result
///    dictionary must contain exactly the expected key and an integer `last`,
///    and the rows must number `MIN_ROWS..=MAX_ROWS`.
/// 2. Tuple types, decimal grammar, alignment, strict increase and OHLC
///    consistency are validated for every row before anything is retained.
/// 3. The final row `U` is always discarded.
/// 4. The penultimate row must open at `last`, and every retained row `t`
///    satisfies `t + Δ <= U`.
/// 5. `U` is checked against the request and response UTC buckets: it may not
///    be in the future, may not be more than one interval behind, and the
///    request may cross at most one boundary. An already-rolled boundary is
///    flagged, not hidden.
/// 6. The displayed cutoff is `last + Δ`, never `U`.
pub fn validate_ohlc(
    body: &[u8],
    market: Market,
    interval: Interval,
    clock: ClockBounds,
) -> Result<Finalized, ErrorCategory> {
    let pair = contract(market);
    let delta = interval.seconds();
    if body.len() > MAX_BODY_BYTES {
        return Err(ErrorCategory::OversizedResponse);
    }
    let text = std::str::from_utf8(body).map_err(|_| ErrorCategory::MalformedJson)?;
    let root: Value = serde_json::from_str(text).map_err(|_| ErrorCategory::MalformedJson)?;
    let obj = root.as_object().ok_or(ErrorCategory::Schema)?;
    match obj.get("error") {
        Some(Value::Array(errors)) if errors.iter().all(|e| e.is_string()) => {
            if let Some(rate) = errors
                .iter()
                .filter_map(|e| e.as_str())
                .find(|e| e.to_ascii_lowercase().contains("rate limit"))
            {
                let _ = rate;
                return Err(ErrorCategory::RateLimited {
                    retry_after_seconds: None,
                });
            }
            if !errors.is_empty() {
                return Err(ErrorCategory::KrakenError);
            }
        }
        _ => return Err(ErrorCategory::Schema),
    }
    let result = obj
        .get("result")
        .and_then(Value::as_object)
        .ok_or(ErrorCategory::Schema)?;
    if result.len() != 2 || !result.contains_key(pair.result_key) || !result.contains_key("last") {
        return Err(ErrorCategory::Schema);
    }
    let cursor = as_u64(&result["last"]).ok_or(ErrorCategory::Schema)?;
    let raw_rows = result[pair.result_key]
        .as_array()
        .ok_or(ErrorCategory::Schema)?;
    if raw_rows.len() < MIN_ROWS {
        return Err(ErrorCategory::EmptyHistory);
    }
    if raw_rows.len() > MAX_ROWS {
        return Err(ErrorCategory::Schema);
    }
    let mut rows = Vec::with_capacity(raw_rows.len());
    for raw in raw_rows {
        let previous = rows.last().copied();
        rows.push(validate_candle(raw, pair, previous, delta)?);
    }
    for (i, candle) in rows.iter().enumerate() {
        if candle.t % delta != 0 {
            return Err(ErrorCategory::Schema);
        }
        if i > 0 && candle.t <= rows[i - 1].t {
            return Err(ErrorCategory::Schema);
        }
    }
    // Step 3: the final row is the uncommitted current candle.
    let current_open = rows[rows.len() - 1].t;
    rows.pop();
    let retained = rows;
    // Step 4: cursor and interval arithmetic must agree.
    if retained[retained.len() - 1].t != cursor {
        return Err(ErrorCategory::CursorMismatch);
    }
    if retained
        .iter()
        .any(|c| c.t.checked_add(delta).is_none_or(|end| end > current_open))
    {
        return Err(ErrorCategory::CursorMismatch);
    }
    // Step 5: clock bounds.
    if clock.response_at < clock.request_at {
        return Err(ErrorCategory::ClockInconsistent);
    }
    let bucket = |t: u64| t - t % delta;
    let request_bucket = bucket(clock.request_at);
    let response_bucket = bucket(clock.response_at);
    if response_bucket - request_bucket > delta {
        return Err(ErrorCategory::ClockInconsistent);
    }
    if current_open > response_bucket {
        return Err(ErrorCategory::ClockInconsistent);
    }
    if current_open + delta < request_bucket {
        return Err(ErrorCategory::StaleWindow);
    }
    // Step 6: cutoff is `last + Δ`, lower than `U` only when a trailing
    // slot is missing.
    let cutoff = cursor + delta;
    Ok(Finalized {
        boundary_elapsed: cutoff.saturating_add(delta) <= response_bucket,
        rows: retained,
        cursor,
        current_open,
        cutoff,
    })
}

/// One validated, memory-only view of a `(market, interval)` slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub slot: SlotKey,
    /// UTC epoch seconds when the response passed validation.
    pub fetched_at: u64,
    pub finalized: Finalized,
    pub pair: PairContract,
    pub interval: Interval,
}

// ---------- transport ----------

/// Incremental body-size guard independent of `Content-Length`.
#[derive(Debug)]
pub struct BodyCap {
    limit: usize,
    pub len: usize,
}

impl BodyCap {
    pub const fn new(limit: usize) -> Self {
        Self { limit, len: 0 }
    }

    /// Record one received chunk.
    pub fn push(&mut self, chunk: &[u8]) -> Result<(), ErrorCategory> {
        self.len = self.len.saturating_add(chunk.len());
        if self.len > self.limit {
            return Err(ErrorCategory::OversizedResponse);
        }
        Ok(())
    }
}

/// Map an HTTP status to its category. Only 200 is accepted.
pub fn classify_status(status: u16, retry_after: Option<u64>) -> Result<(), ErrorCategory> {
    match status {
        200 => Ok(()),
        429 => Err(ErrorCategory::RateLimited {
            retry_after_seconds: retry_after,
        }),
        code => Err(ErrorCategory::HttpStatus { code }),
    }
}

/// Parse a `Retry-After` header expressed as delta-seconds. Any other form
/// (including HTTP-date) yields `None`; the value is surfaced, never acted on
/// automatically.
pub fn parse_retry_after(value: Option<&str>) -> Option<u64> {
    let text = value?;
    if text.is_empty() || text.len() > 12 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// Classify a `reqwest` failure by its error chain text into a category.
pub fn classify_error_text(chain: &str) -> ErrorCategory {
    let lower = chain.to_ascii_lowercase();
    if lower.contains("timed out") || lower.contains("timeout") {
        ErrorCategory::Timeout
    } else if lower.contains("tls") || lower.contains("certificate") || lower.contains("alert") {
        ErrorCategory::Tls
    } else if lower.contains("dns")
        || lower.contains("lookup")
        || lower.contains("refused")
        || lower.contains("trying to connect")
        || lower.contains("tcp connect")
    {
        ErrorCategory::Connect
    } else {
        ErrorCategory::Transport
    }
}

fn chain_text(err: &dyn std::error::Error) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(e) = source {
        text.push_str(": ");
        text.push_str(&e.to_string());
        source = e.source();
    }
    text
}

/// HTTPS client restricted to the two fixed public endpoints.
pub struct Client {
    http: reqwest::Client,
    /// Validated once, then retained in memory for the process lifetime.
    pairs: Option<ValidatedPairs>,
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl Client {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(TOTAL_TIMEOUT)
            .user_agent(USER_AGENT)
            .build()
            .expect("static client configuration");
        Self { http, pairs: None }
    }

    /// Perform one bounded GET and return the body.
    async fn get(&self, url: &str) -> Result<Vec<u8>, ErrorCategory> {
        let mut response = self
            .http
            .get(url)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| classify_error_text(&chain_text(&e)))?;
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| parse_retry_after(Some(v)));
        classify_status(response.status().as_u16(), retry_after)?;
        let mut cap = BodyCap::new(MAX_BODY_BYTES);
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| classify_error_text(&chain_text(&e)))?
        {
            cap.push(&chunk)?;
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    /// Validate the pair contract once and retain it.
    pub async fn ensure_pairs(&mut self) -> Result<ValidatedPairs, ErrorCategory> {
        if let Some(pairs) = self.pairs {
            return Ok(pairs);
        }
        let body = self.get(ASSET_PAIRS_URL).await?;
        let pairs = validate_asset_pairs(&body)?;
        self.pairs = Some(pairs);
        Ok(pairs)
    }

    /// Fetch and validate one complete recent OHLC window.
    pub async fn refresh(
        &mut self,
        market: Market,
        interval: Interval,
    ) -> Result<Snapshot, ErrorCategory> {
        self.ensure_pairs().await?;
        let request_at = now_unix();
        let body = self.get(&ohlc_url(market, interval)).await?;
        let response_at = now_unix();
        let finalized = validate_ohlc(
            &body,
            market,
            interval,
            ClockBounds {
                request_at,
                response_at,
            },
        )?;
        Ok(Snapshot {
            slot: SlotKey::new(market, interval),
            fetched_at: response_at,
            finalized,
            pair: contract(market),
            interval,
        })
    }
}

// ---------- IPC projection ----------

/// Exact decimal projection of one candle for the page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CandleJson {
    pub t: u64,
    pub open: String,
    pub high: String,
    pub low: String,
    pub close: String,
    pub vwap: String,
    pub volume: String,
    pub count: u64,
    pub zero_trades: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SnapshotJson {
    pub generation: u64,
    pub market: Market,
    pub interval: Interval,
    pub interval_seconds: u64,
    pub price_decimals: u32,
    pub volume_decimals: u32,
    pub base_asset: &'static str,
    pub quote_asset: &'static str,
    pub fetched_at: u64,
    pub cutoff: u64,
    pub current_open: u64,
    pub boundary_elapsed: bool,
    pub rows: Vec<CandleJson>,
}

impl Snapshot {
    /// Build the typed page projection with exact normalized strings.
    pub fn to_json(&self, generation: u64) -> SnapshotJson {
        let p = self.pair.price_decimals;
        let v = self.pair.volume_decimals;
        SnapshotJson {
            generation,
            market: self.slot.market,
            interval: self.interval,
            interval_seconds: self.interval.seconds(),
            price_decimals: p,
            volume_decimals: v,
            base_asset: self.pair.base,
            quote_asset: "EUR",
            fetched_at: self.fetched_at,
            cutoff: self.finalized.cutoff,
            current_open: self.finalized.current_open,
            boundary_elapsed: self.finalized.boundary_elapsed,
            rows: self
                .finalized
                .rows
                .iter()
                .map(|c| CandleJson {
                    t: c.t,
                    open: format_scaled(c.open, p),
                    high: format_scaled(c.high, p),
                    low: format_scaled(c.low, p),
                    close: format_scaled(c.close, p),
                    vwap: format_scaled(c.vwap, p),
                    volume: format_scaled(c.volume, v),
                    count: c.count,
                    zero_trades: c.zero_trades,
                })
                .collect(),
        }
    }
}

// ---------- civil date (for diagnostics only) ----------

/// SYNTHETIC snapshot for state-machine tests in other modules. Every value
/// is fabricated; nothing here comes from a market.
#[cfg(test)]
pub fn synthetic_snapshot(market: Market, interval: Interval, closed_rows: u64) -> Snapshot {
    let delta = interval.seconds();
    let pair = contract(market);
    let now = 1_800_000_000u64 - 1_800_000_000 % delta + 3_600;
    let current_open = now - now % delta;
    let start = current_open - closed_rows * delta;
    let text_rows = (0..=closed_rows)
        .map(|i| {
            let price = format_scaled(350_000 + i as u128 * 7, pair.price_decimals);
            format!("[{},{price},{price},{price},{price},{price},\"1.00000000\",3]", start + i * delta)
        })
        .collect::<Vec<_>>()
        .join(",");
    let body = format!(
        "{{\"error\":[],\"result\":{{\"{}\":[{}],\"last\":{}}}}}",
        pair.result_key,
        text_rows,
        current_open - delta
    );
    let finalized = validate_ohlc(
        body.as_bytes(),
        market,
        interval,
        ClockBounds {
            request_at: now,
            response_at: now,
        },
    )
    .expect("SYNTHETIC fixture validates");
    Snapshot {
        slot: SlotKey::new(market, interval),
        fetched_at: now,
        finalized,
        pair,
        interval,
    }
}

/// `YYYY-MM-DD HH:MM` from UTC epoch seconds (proleptic Gregorian).
pub fn format_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", rem / 3_600, rem % 3_600 / 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Every fixture below is SYNTHETIC. No value comes from a real market.
    const SYNTHETIC: &str = "SYNTHETIC";

    struct Fixture {
        key: &'static str,
        rows: Vec<(u64, &'static str, &'static str, &'static str, &'static str, &'static str, &'static str, u64)>,
        last: u64,
    }

    fn ada_row(t: u64, price: u128) -> (u64, &'static str, &'static str, &'static str, &'static str, &'static str, &'static str, u64) {
        // Flat SYNTHETIC candle at `price` scaled by 1e6 with tiny volume.
        let p = format_scaled(price, 6).leak();
        (t, p, p, p, p, p, "1.00000000", 3)
    }

    /// SYNTHETIC flat candle for any pair, at `price` scaled by that pair's
    /// price decimals, with tiny volume.
    fn pair_row(pair: PairContract, t: u64, price: u128) -> (u64, &'static str, &'static str, &'static str, &'static str, &'static str, &'static str, u64) {
        let p: &'static str = format_scaled(price, pair.price_decimals).leak();
        (t, p, p, p, p, p, "1.00000000", 3)
    }

    fn json(fixture: &Fixture) -> Vec<u8> {
        let mut rows = String::new();
        for (i, r) in fixture.rows.iter().enumerate() {
            if i > 0 {
                rows.push(',');
            }
            rows.push_str(&format!(
                "[{},\"{}\",\"{}\",\"{}\",\"{}\",\"{}\",\"{}\",{}]",
                r.0, r.1, r.2, r.3, r.4, r.5, r.6, r.7
            ));
        }
        format!(
            "{{\"error\":[],\"result\":{{\"{}\":[{}],\"last\":{}}}}}",
            fixture.key, rows, fixture.last
        )
        .into_bytes()
    }

    fn ada_fixture(n: u64, delta: u64, end_open: u64) -> Fixture {
        let start = end_open - (n - 1) * delta;
        let rows = (0..n)
            .map(|i| ada_row(start + i * delta, 350_000 + i as u128 * 7))
            .collect();
        let last = end_open - delta;
        Fixture { key: ADA.result_key, rows, last }
    }

    fn clock(request_at: u64, response_at: u64) -> ClockBounds {
        ClockBounds { request_at, response_at }
    }

    #[test]
    fn parse_scaled_exact_and_lossless() {
        assert_eq!(parse_scaled("0.352100", 6), Ok(352_100));
        assert_eq!(parse_scaled("0.3521", 6), Ok(352_100));
        assert_eq!(parse_scaled("27123.0", 1), Ok(271_230));
        assert_eq!(parse_scaled("27123", 1), Ok(271_230));
        assert_eq!(parse_scaled("1234.5678", 8), Ok(123_456_780_000));
        assert_eq!(parse_scaled("0", 8), Ok(0));
        assert_eq!(parse_scaled("1.00000000", 8), Ok(100_000_000));
        assert_eq!(parse_scaled("1.500", 1), Ok(15));
        assert_eq!(parse_scaled("340282366920938463463374607431768211455", 0), Ok(u128::MAX));
        for (text, scale, err) in [
            ("", 6, DecimalError::Empty),
            ("-0.5", 6, DecimalError::Negative),
            ("-0", 6, DecimalError::Negative),
            ("+", 6, DecimalError::Malformed),
            (".5", 6, DecimalError::Malformed),
            ("1.", 6, DecimalError::Malformed),
            ("1.2.3", 6, DecimalError::Malformed),
            ("1e5", 6, DecimalError::Malformed),
            (" 1", 6, DecimalError::Malformed),
            ("1 ", 6, DecimalError::Malformed),
            ("NaN", 6, DecimalError::Malformed),
            ("inf", 6, DecimalError::Malformed),
            ("0x10", 6, DecimalError::Malformed),
            ("1,5", 6, DecimalError::Malformed),
            ("１", 6, DecimalError::NotAscii),
            ("1.2345678", 6, DecimalError::ExcessPrecision),
            ("1.0000001", 6, DecimalError::ExcessPrecision),
            ("340282366920938463463374607431768211456", 0, DecimalError::Overflow),
            ("340282366920938463463374607431768211455", 1, DecimalError::Overflow),
            ("1000000000000000000000000000000000000000000", 0, DecimalError::Overflow),
            ("10000000000000000000000000000000000000000000000000000000000000000", 0, DecimalError::TooLong),
        ] {
            assert_eq!(parse_scaled(text, scale), Err(err), "{SYNTHETIC} {text:?}");
        }
    }

    #[test]
    fn format_scaled_round_trips() {
        assert_eq!(format_scaled(352_100, 6), "0.352100");
        assert_eq!(format_scaled(271_230, 1), "27123.0");
        assert_eq!(format_scaled(0, 8), "0.00000000");
        assert_eq!(format_scaled(100_000_000, 8), "1.00000000");
        assert_eq!(format_scaled(7, 0), "7");
        for (text, scale) in [("0.352100", 6), ("27123.0", 1), ("999.99999999", 8)] {
            assert_eq!(
                format_scaled(parse_scaled(text, scale).unwrap(), scale),
                text,
                "{SYNTHETIC}"
            );
        }
    }

    #[test]
    fn asset_pairs_contract_accepted_and_rejected() {
        let ok = br#"{"error":[],"result":{"ADAEUR":{"altname":"ADAEUR","wsname":"ADA/EUR","base":"ADA","quote":"ZEUR","pair_decimals":6,"lot_decimals":8},"XXBTZEUR":{"altname":"XBTEUR","wsname":"XBT/EUR","base":"XXBT","quote":"ZEUR","pair_decimals":1,"lot_decimals":8}}}"#;
        assert_eq!(validate_asset_pairs(ok), Ok(ValidatedPairs { ada: ADA, btc: BTC }));
        for (name, body) in [
            ("wrong key", br#"{"error":[],"result":{"ADAEUR":{"altname":"ADAEUR","wsname":"ADA/EUR","base":"ADA","quote":"ZEUR","pair_decimals":6,"lot_decimals":8},"XBTEUR":{"altname":"XBTEUR","wsname":"XBT/EUR","base":"XXBT","quote":"ZEUR","pair_decimals":1,"lot_decimals":8}}}"#.as_slice()),
            ("mixed decimals", br#"{"error":[],"result":{"ADAEUR":{"altname":"ADAEUR","wsname":"ADA/EUR","base":"ADA","quote":"ZEUR","pair_decimals":1,"lot_decimals":8},"XXBTZEUR":{"altname":"XBTEUR","wsname":"XBT/EUR","base":"XXBT","quote":"ZEUR","pair_decimals":6,"lot_decimals":8}}}"#.as_slice()),
            ("missing field", br#"{"error":[],"result":{"ADAEUR":{"altname":"ADAEUR","wsname":"ADA/EUR","base":"ADA","quote":"ZEUR","pair_decimals":6},"XXBTZEUR":{"altname":"XBTEUR","wsname":"XBT/EUR","base":"XXBT","quote":"ZEUR","pair_decimals":1,"lot_decimals":8}}}"#.as_slice()),
            ("extra pair", br#"{"error":[],"result":{"ADAEUR":{"altname":"ADAEUR","wsname":"ADA/EUR","base":"ADA","quote":"ZEUR","pair_decimals":6,"lot_decimals":8},"XXBTZEUR":{"altname":"XBTEUR","wsname":"XBT/EUR","base":"XXBT","quote":"ZEUR","pair_decimals":1,"lot_decimals":8},"ADAXBT":{"altname":"ADAXBT","wsname":"ADA/XBT","base":"ADA","quote":"XXBT","pair_decimals":6,"lot_decimals":8}}}"#.as_slice()),
            ("float decimals", br#"{"error":[],"result":{"ADAEUR":{"altname":"ADAEUR","wsname":"ADA/EUR","base":"ADA","quote":"ZEUR","pair_decimals":6.0,"lot_decimals":8},"XXBTZEUR":{"altname":"XBTEUR","wsname":"XBT/EUR","base":"XXBT","quote":"ZEUR","pair_decimals":1,"lot_decimals":8}}}"#.as_slice()),
            ("kraken error", br#"{"error":["EGeneral:Unknown asset pair"],"result":{}}"#.as_slice()),
            ("not json", b"nope".as_slice()),
        ] {
            assert!(validate_asset_pairs(body).is_err(), "{SYNTHETIC} {name}");
        }
    }

    #[test]
    fn finality_retains_genuinely_closed_candles_for_both_intervals() {
        for (interval, delta, market) in [
            (Interval::D1, 86_400u64, Market::ADA),
            (Interval::H4, 14_400u64, Market::ADA),
            (Interval::D1, 86_400u64, Market::BTC),
            (Interval::H4, 14_400u64, Market::BTC),
        ] {
            let pair = contract(market);
            let now = 1_800_000_000u64 - 1_800_000_000 % delta + 3_600;
            let current_open = now - now % delta;
            let start = current_open - 720 * delta;
            let rows = (0..721)
                .map(|i| pair_row(pair, start + i * delta, 350_000 + i as u128 * 7))
                .collect();
            let fixture = Fixture { key: pair.result_key, rows, last: current_open - delta };
            let finalized = validate_ohlc(&json(&fixture), market, interval, clock(now, now + 1)).unwrap();
            assert_eq!(finalized.rows.len(), 720, "{SYNTHETIC}");
            assert_eq!(finalized.cursor, current_open - delta);
            assert_eq!(finalized.cutoff, current_open);
            assert_eq!(finalized.current_open, current_open);
            assert!(!finalized.boundary_elapsed);
            // The discarded final row never appears; the last retained row is the
            // penultimate row of the response.
            assert_eq!(finalized.rows.last().unwrap().t, current_open - delta);
            assert!(finalized.rows.iter().all(|c| c.t + delta <= current_open));
        }
    }

    #[test]
    fn finality_exact_boundary_and_single_crossing() {
        let delta = 14_400u64;
        let boundary = 1_800_000_000 - 1_800_000_000 % delta;
        // Server still on the bucket that ends at `boundary`.
        let previous = ada_fixture(721, delta, boundary - delta);
        // Server already on the bucket that opens at `boundary`.
        let rolled = ada_fixture(721, delta, boundary);
        // Both clock bounds before the boundary: the last closed candle ends
        // at `boundary - Δ` and the candle closing at `boundary` is still open.
        let ok = validate_ohlc(&json(&previous), Market::ADA, Interval::H4, clock(boundary - 10, boundary - 5)).unwrap();
        assert_eq!(ok.cutoff, boundary - delta);
        assert!(!ok.boundary_elapsed);
        // Request before, response after the boundary: one crossing is allowed.
        let ok = validate_ohlc(&json(&previous), Market::ADA, Interval::H4, clock(boundary - 10, boundary + 5)).unwrap();
        assert_eq!(ok.cutoff, boundary - delta);
        // The server-side window is now one closed candle behind the local clock.
        assert!(ok.boundary_elapsed);
        // The server already rolled to the new bucket during the request: the
        // candle that opened at `boundary - Δ` is now closed.
        let ok = validate_ohlc(&json(&rolled), Market::ADA, Interval::H4, clock(boundary - 10, boundary + 5)).unwrap();
        assert_eq!(ok.cutoff, boundary);
        assert!(!ok.boundary_elapsed);
        // Local clock slightly ahead of the server across the boundary: one
        // interval behind is tolerated and visibly flagged.
        let ok = validate_ohlc(&json(&previous), Market::ADA, Interval::H4, clock(boundary + 5, boundary + 6)).unwrap();
        assert!(ok.boundary_elapsed);
        // Two intervals behind is materially stale.
        let stale = ada_fixture(721, delta, boundary - 2 * delta);
        assert_eq!(
            validate_ohlc(&json(&stale), Market::ADA, Interval::H4, clock(boundary + 5, boundary + 6)),
            Err(ErrorCategory::StaleWindow)
        );
        // A current candle that has not started by the local clock is rejected.
        let future = ada_fixture(721, delta, boundary + delta);
        assert_eq!(
            validate_ohlc(&json(&future), Market::ADA, Interval::H4, clock(boundary + 5, boundary + 6)),
            Err(ErrorCategory::ClockInconsistent)
        );
    }

    #[test]
    fn finality_rejects_future_stale_and_clock_inconsistent_windows() {
        let delta = 86_400u64;
        let day = 1_800_000_000 - 1_800_000_000 % delta;
        let f = ada_fixture(721, delta, day);
        // Future: the server's current candle has not started by the local clock.
        let f_future = ada_fixture(721, delta, day + delta);
        assert_eq!(
            validate_ohlc(&json(&f_future), Market::ADA, Interval::D1, clock(day + 100, day + 200)),
            Err(ErrorCategory::ClockInconsistent)
        );
        // Materially stale: two or more intervals behind.
        let f_stale = ada_fixture(721, delta, day - 2 * delta);
        assert_eq!(
            validate_ohlc(&json(&f_stale), Market::ADA, Interval::D1, clock(day + 100, day + 200)),
            Err(ErrorCategory::StaleWindow)
        );
        // Clock ran backwards between request and response.
        assert_eq!(
            validate_ohlc(&json(&f), Market::ADA, Interval::D1, clock(day + 500, day + 100)),
            Err(ErrorCategory::ClockInconsistent)
        );
        // Request spanned more than one boundary (impossible with a 15 s
        // timeout, but still rejected).
        assert_eq!(
            validate_ohlc(&json(&f), Market::ADA, Interval::D1, clock(day - 2 * delta + 1, day + 1)),
            Err(ErrorCategory::ClockInconsistent)
        );
    }

    #[test]
    fn finality_rejects_current_only_incorrect_cursor_and_shape_errors() {
        let delta = 14_400u64;
        let now = 1_800_000_000 - 1_800_000_000 % delta + 3_600;
        let current_open = now - now % delta;
        // Current-only response: nothing is closed.
        let only = Fixture { key: ADA.result_key, rows: vec![ada_row(current_open, 1)], last: 0 };
        assert_eq!(
            validate_ohlc(&json(&only), Market::ADA, Interval::H4, clock(now, now)),
            Err(ErrorCategory::EmptyHistory)
        );
        // Incorrect cursor.
        let mut wrong = ada_fixture(721, delta, current_open);
        wrong.last = current_open - 2 * delta;
        assert_eq!(
            validate_ohlc(&json(&wrong), Market::ADA, Interval::H4, clock(now, now)),
            Err(ErrorCategory::CursorMismatch)
        );
        // Wrong dictionary key.
        let mut wrong_key = ada_fixture(721, delta, current_open);
        wrong_key.key = BTC.result_key;
        assert_eq!(
            validate_ohlc(&json(&wrong_key), Market::ADA, Interval::H4, clock(now, now)),
            Err(ErrorCategory::Schema)
        );
        // Missing key.
        let missing = String::from("{\"error\":[],\"result\":{\"last\":")
            + &(current_open - delta).to_string()
            + "}}";
        assert_eq!(
            validate_ohlc(missing.as_bytes(), Market::ADA, Interval::H4, clock(now, now)),
            Err(ErrorCategory::Schema)
        );
        // Non-integer cursor.
        let row = |t: u64| {
            format!(
                "[{},\"1.000000\",\"1.000000\",\"1.000000\",\"1.000000\",\"1.000000\",\"1.00000000\",1]",
                t
            )
        };
        let float_last = String::from("{\"error\":[],\"result\":{\"ADAEUR\":[")
            + &row(current_open - delta)
            + ","
            + &row(current_open)
            + "],\"last\":"
            + &(current_open - delta).to_string()
            + ".0}}";
        assert_eq!(
            validate_ohlc(float_last.as_bytes(), Market::ADA, Interval::H4, clock(now, now)),
            Err(ErrorCategory::Schema)
        );
        // Kraken error array.
        let err = br#"{"error":["EGeneral:Unknown asset pair"],"result":{"ADAEUR":[],"last":0}}"#;
        assert_eq!(
            validate_ohlc(err, Market::ADA, Interval::H4, clock(now, now)),
            Err(ErrorCategory::KrakenError)
        );
        let limited = br#"{"error":["EAPI:Rate limit exceeded"],"result":{"ADAEUR":[],"last":0}}"#;
        assert_eq!(
            validate_ohlc(limited, Market::ADA, Interval::H4, clock(now, now)),
            Err(ErrorCategory::RateLimited { retry_after_seconds: None })
        );
        // Malformed JSON and oversized body.
        assert_eq!(
            validate_ohlc(b"{", Market::ADA, Interval::H4, clock(now, now)),
            Err(ErrorCategory::MalformedJson)
        );
        assert_eq!(
            validate_ohlc(&vec![b' '; MAX_BODY_BYTES + 1], Market::ADA, Interval::H4, clock(now, now)),
            Err(ErrorCategory::OversizedResponse)
        );
        // Too many rows.
        let mut too_many = ada_fixture(721, delta, current_open);
        too_many.rows.insert(0, ada_row(current_open - 721 * delta, 1));
        assert_eq!(
            validate_ohlc(&json(&too_many), Market::ADA, Interval::H4, clock(now, now)),
            Err(ErrorCategory::Schema)
        );
    }

    #[test]
    fn rows_reject_bad_tuples_and_timestamps() {
        let delta = 14_400u64;
        let now = 1_800_000_000 - 1_800_000_000 % delta + 3_600;
        let current_open = now - now % delta;
        let build = |rows: Vec<Vec<Value>>| -> Vec<u8> {
            let mut text = String::from("{\"error\":[],\"result\":{\"ADAEUR\":[");
            for (i, r) in rows.iter().enumerate() {
                if i > 0 {
                    text.push(',');
                }
                text.push_str(&Value::Array(r.clone()).to_string());
            }
            text.push_str(&format!("],\"last\":{}}}}}", current_open - delta));
            text.into_bytes()
        };
        let v = |s: &str| Value::String(s.to_string());
        let t = current_open - delta;
        let good = |t: u64| vec![Value::from(t), v("1.000000"), v("1.100000"), v("0.900000"), v("1.050000"), v("1.000000"), v("1.00000000"), Value::from(3u64)];
        let cases: Vec<(&str, Vec<Vec<Value>>)> = vec![
            ("short tuple", vec![{ let mut r = good(t - delta); r.pop(); r }, good(current_open)]),
            ("string count", vec![good(t - delta), { let mut r = good(current_open); r[7] = v("3"); r }]),
            ("string time", vec![good(t - delta), { let mut r = good(current_open); r[0] = v("x"); r }]),
            ("float time", vec![good(t - delta), { let mut r = good(current_open); r[0] = Value::from(current_open as f64 + 0.5); r }]),
            ("number price", vec![good(t - delta), { let mut r = good(current_open); r[1] = Value::from(1); r }]),
            ("high below open", vec![good(t - delta), { let mut r = good(current_open); r[2] = v("0.500000"); r }]),
            ("negative", vec![good(t - delta), { let mut r = good(current_open); r[3] = v("-0.100000"); r }]),
            ("excess precision", vec![good(t - delta), { let mut r = good(current_open); r[4] = v("1.0500001"); r }]),
            ("duplicate timestamp", vec![good(t), good(t), good(current_open)]),
            ("unsorted", vec![good(t), good(t - delta), good(current_open)]),
            ("misaligned", vec![good(t - delta), good(t + 1), good(current_open)]),
        ];
        for (name, rows) in cases {
            let result = validate_ohlc(&build(rows), Market::ADA, Interval::H4, clock(now, now));
            assert!(result.is_err(), "{SYNTHETIC} {name}");
            assert_ne!(result, Err(ErrorCategory::CursorMismatch), "{SYNTHETIC} {name} must fail before cursor");
        }
    }

    #[test]
    fn zero_trade_rows_are_preserved_and_inconsistent_ones_rejected() {
        let delta = 14_400u64;
        let now = 1_800_000_000 - 1_800_000_000 % delta + 3_600;
        let current_open = now - now % delta;
        let t0 = current_open - 3 * delta;
        let flat: &'static str = format_scaled(400_000, 6).leak();
        let rows = vec![
            (t0, "0.400000", "0.410000", "0.390000", "0.400000", "0.400000", "5.00000000", 9),
            (t0 + delta, flat, flat, flat, flat, "0", "0", 0),
            (current_open, "0.400000", "0.420000", "0.400000", "0.410000", "0.410000", "2.00000000", 4),
        ];
        let f = Fixture { key: ADA.result_key, rows: rows.clone(), last: t0 + delta };
        let finalized = validate_ohlc(&json(&f), Market::ADA, Interval::H4, clock(now, now)).unwrap();
        assert_eq!(finalized.rows.len(), 2);
        assert!(finalized.rows[1].zero_trades);
        assert!(!finalized.rows[0].zero_trades);
        assert_eq!(finalized.rows[1].volume, 0);
        // Non-flat zero-count row.
        let bad = vec![rows[0].clone(), (t0 + delta, "0.400000", "0.410000", "0.390000", "0.400000", "0.400000", "0", 0), rows[2].clone()];
        let f = Fixture { key: ADA.result_key, rows: bad, last: t0 + delta };
        assert_eq!(validate_ohlc(&json(&f), Market::ADA, Interval::H4, clock(now, now)), Err(ErrorCategory::Schema));
        // Zero-count row with volume.
        let bad = vec![rows[0].clone(), (t0 + delta, flat, flat, flat, flat, "0", "1.00000000", 0), rows[2].clone()];
        let f = Fixture { key: ADA.result_key, rows: bad, last: t0 + delta };
        assert_eq!(validate_ohlc(&json(&f), Market::ADA, Interval::H4, clock(now, now)), Err(ErrorCategory::Schema));
        // Zero-count row that does not continue the adjacent prior close.
        let other: &'static str = format_scaled(399_000, 6).leak();
        let bad = vec![rows[0].clone(), (t0 + delta, other, other, other, other, "0", "0", 0), rows[2].clone()];
        let f = Fixture { key: ADA.result_key, rows: bad, last: t0 + delta };
        assert_eq!(validate_ohlc(&json(&f), Market::ADA, Interval::H4, clock(now, now)), Err(ErrorCategory::Schema));
        // The same flat row after a gap has no adjacent prior close to match.
        let gapped = vec![rows[0].clone(), (t0 + 2 * delta, other, other, other, other, "0", "0", 0), (current_open, "0.400000", "0.420000", "0.400000", "0.410000", "0.410000", "2.00000000", 4)];
        let f = Fixture { key: ADA.result_key, rows: gapped, last: t0 + 2 * delta };
        let finalized = validate_ohlc(&json(&f), Market::ADA, Interval::H4, clock(now, now)).unwrap();
        assert_eq!(finalized.rows.len(), 2);
        assert!(finalized.rows[1].zero_trades);
    }

    #[test]
    fn missing_slots_are_left_as_real_gaps_and_cutoff_uses_cursor() {
        let delta = 86_400u64;
        let now = 1_800_000_000 - 1_800_000_000 % delta + 3_600;
        let current_open = now - now % delta;
        // A trailing gap: the row at `current_open - Δ` is absent.
        let mut f = ada_fixture(721, delta, current_open);
        f.rows.remove(f.rows.len() - 2);
        f.last = current_open - 2 * delta;
        let finalized = validate_ohlc(&json(&f), Market::ADA, Interval::D1, clock(now, now)).unwrap();
        assert_eq!(finalized.rows.len(), 719);
        assert_eq!(finalized.cutoff, current_open - delta);
        assert_eq!(finalized.current_open, current_open);
        assert!(finalized.boundary_elapsed);
        // An interior gap is retained as a real hole: nothing is interpolated.
        let mut f = ada_fixture(721, delta, current_open);
        f.rows.remove(300);
        let finalized = validate_ohlc(&json(&f), Market::ADA, Interval::D1, clock(now, now)).unwrap();
        assert_eq!(finalized.rows.len(), 719);
        assert_eq!(finalized.rows[299].t + delta, finalized.rows[300].t - delta);
    }

    #[test]
    fn transport_mapping_and_body_cap() {
        assert_eq!(classify_status(200, None), Ok(()));
        assert_eq!(classify_status(429, Some(7)), Err(ErrorCategory::RateLimited { retry_after_seconds: Some(7) }));
        assert_eq!(classify_status(429, None), Err(ErrorCategory::RateLimited { retry_after_seconds: None }));
        assert_eq!(classify_status(503, None), Err(ErrorCategory::HttpStatus { code: 503 }));
        assert_eq!(classify_status(404, None), Err(ErrorCategory::HttpStatus { code: 404 }));
        assert_eq!(parse_retry_after(Some("30")), Some(30));
        assert_eq!(parse_retry_after(Some("Wed, 21 Oct 2015 07:28:00 GMT")), None);
        assert_eq!(parse_retry_after(Some("-1")), None);
        assert_eq!(parse_retry_after(None), None);
        let mut cap = BodyCap::new(10);
        assert_eq!(cap.push(b"12345"), Ok(()));
        assert_eq!(cap.push(b"67890"), Ok(()));
        assert_eq!(cap.push(b"1"), Err(ErrorCategory::OversizedResponse));
        let mut cap = BodyCap::new(MAX_BODY_BYTES);
        let chunk = vec![0u8; 1024 * 1024];
        assert_eq!(cap.push(&chunk), Ok(()));
        assert_eq!(cap.push(&chunk), Ok(()));
        assert_eq!(cap.push(&chunk), Err(ErrorCategory::OversizedResponse));
        assert_eq!(classify_error_text("operation timed out"), ErrorCategory::Timeout);
        assert_eq!(classify_error_text("error sending request: received fatal alert: BadCertificate"), ErrorCategory::Tls);
        assert_eq!(classify_error_text("error sending request: dns error: failed to lookup address information"), ErrorCategory::Connect);
        assert_eq!(classify_error_text("error decoding response body"), ErrorCategory::Transport);
        assert_eq!(classify_error_text("connection closed before message completed"), ErrorCategory::Transport);
        assert_eq!(ErrorCategory::RateLimited { retry_after_seconds: None }.label(), "rate limited by Kraken");
    }

    #[test]
    fn snapshot_projection_uses_exact_strings() {
        let delta = 14_400u64;
        let now = 1_800_000_000 - 1_800_000_000 % delta + 3_600;
        let current_open = now - now % delta;
        let f = ada_fixture(721, delta, current_open);
        let finalized = validate_ohlc(&json(&f), Market::ADA, Interval::H4, clock(now, now)).unwrap();
        let snapshot = Snapshot { slot: SlotKey::new(Market::ADA, Interval::H4), fetched_at: now, finalized, pair: ADA, interval: Interval::H4 };
        let json_text = serde_json::to_string(&snapshot.to_json(42)).unwrap();
        assert!(json_text.contains("\"price_decimals\":6"));
        assert!(json_text.contains("\"volume_decimals\":8"));
        assert!(json_text.contains("\"generation\":42"));
        assert!(json_text.contains("\"interval_seconds\":14400"));
        assert!(json_text.contains("\"zero_trades\":false"));
        assert_eq!(snapshot.to_json(42).rows.len(), 720);
        assert_eq!(snapshot.to_json(42).rows[0].open, "0.350000");
        assert_eq!(snapshot.to_json(42).rows[0].volume, "1.00000000");
    }

    #[test]
    fn utc_formatting() {
        assert_eq!(format_utc(0), "1970-01-01 00:00");
        assert_eq!(format_utc(951_782_400), "2000-02-29 00:00");
        assert_eq!(format_utc(1_767_225_599), "2025-12-31 23:59");
        assert_eq!(format_utc(1_767_225_600), "2026-01-01 00:00");
    }
}
