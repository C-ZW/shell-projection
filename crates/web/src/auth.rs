//! Access control primitives for the loopback web server. Pure functions and
//! small state holders; nothing here reads the clock, sleeps or touches a socket.
//!
//! How the server is meant to use this module (hyper 1.x, one task per connection):
//!
//! - At start, after binding, build one [`Loopback`] from the bound port and one
//!   [`Token`] with [`Token::generate`]. Print the URL with [`Token::as_str`]; never
//!   log it otherwise (`Debug` is redacted).
//! - On every request call [`Loopback::check_host`] with *all* `Host` values
//!   (`HeaderLookup::all_values(headers, "host")`); an error answers 421. The server
//!   must also refuse a request target in absolute form (`http://…/path`), because
//!   HTTP/1.1 lets its authority override `Host`.
//! - On `GET /ws` and on every state-changing request call
//!   [`Loopback::check_origin`] with all `Origin` values; an error answers 403.
//! - On `GET /htmlapp/<cap>` call [`check_fetch_site`] and redeem the capability
//!   from a shared [`CapabilityStore`] (behind a mutex), passing `Instant::now()`.
//! - The first WebSocket message carries the token; compare it with
//!   [`Token::verify`]. On a mismatch record the failure in a shared [`FailureLog`]
//!   (behind a mutex) with `Instant::now()`, then sleep [`failure_delay`] of the
//!   returned count *inside that connection's task only*, then close with 4401.
//!   Never sleep while holding the mutex, and never sleep globally.
//!
//! Header values are compared byte for byte, without trimming or case folding.
//! hyper already strips the optional whitespace around a field value, so a value
//! that still contains whitespace is not one a browser sends and is refused.
//! Every check that guards access takes all values of its header and refuses a
//! request that carries the header more than once, including a single line that
//! joins two values with a comma.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use std::fmt;
use std::time::{Duration, Instant};

/// Gives all values of a header, in the order received. `name` is lowercase.
/// Implemented for hyper's `HeaderMap` and for `[(&str, &str)]` (tests).
pub trait HeaderLookup {
    fn all_values(&self, name: &str) -> Vec<&[u8]>;
}

impl HeaderLookup for hyper::HeaderMap {
    fn all_values(&self, name: &str) -> Vec<&[u8]> {
        self.get_all(name).iter().map(|v| v.as_bytes()).collect()
    }
}

impl<'h> HeaderLookup for [(&'h str, &'h str)] {
    fn all_values(&self, name: &str) -> Vec<&[u8]> {
        self.iter()
            .filter(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_bytes())
            .collect()
    }
}

/// Why a security header was refused. Deliberately coarse: the server answers
/// with a status code only and does not tell the client which rule failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderError {
    Missing,
    Duplicate,
    Mismatch,
}

/// The one value of a header that must appear exactly once.
pub fn single_value<'a>(values: &[&'a [u8]]) -> Result<&'a [u8], HeaderError> {
    match values {
        [] => Err(HeaderError::Missing),
        [one] => Ok(one),
        _ => Err(HeaderError::Duplicate),
    }
}

/// The exact `Host` and `Origin` the server accepts for its bound port.
///
/// Only `127.0.0.1` is accepted: not `localhost` (a name the user's resolver or
/// hosts file controls), not `[::1]` (the server does not bind it), not other
/// spellings of the loopback address. The port must be written exactly as a
/// browser serializes it: decimal without leading zeros, and omitted for port 80,
/// because browsers leave the default port out of both `Host` and `Origin`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loopback {
    host: String,
    origin: String,
}

impl Loopback {
    /// `port` is the port actually bound (never 0).
    pub fn new(port: u16) -> Self {
        let host = if port == 80 {
            "127.0.0.1".to_string()
        } else {
            format!("127.0.0.1:{port}")
        };
        let origin = format!("http://{host}");
        Loopback { host, origin }
    }

    /// The accepted `Host` value, such as `127.0.0.1:47321`.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The accepted `Origin` value, such as `http://127.0.0.1:47321`. Also the
    /// base of the printed URL.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// `values` are all `Host` values of the request.
    pub fn check_host(&self, values: &[&[u8]]) -> Result<(), HeaderError> {
        exact(values, self.host.as_bytes())
    }

    /// `values` are all `Origin` values of the request. A missing Origin and the
    /// opaque `null` (sandboxed HTML apps, `file:` pages) are refused. So are
    /// `https`, other ports, a trailing slash or path, userinfo, and upper case in
    /// the scheme: a browser serializes an origin as lowercase
    /// `scheme://host[:port]` and never sends any of those forms, so accepting
    /// them would only widen what a non-browser client can try.
    pub fn check_origin(&self, values: &[&[u8]]) -> Result<(), HeaderError> {
        exact(values, self.origin.as_bytes())
    }
}

fn exact(values: &[&[u8]], expected: &[u8]) -> Result<(), HeaderError> {
    let value = single_value(values)?;
    if value == expected {
        Ok(())
    } else {
        Err(HeaderError::Mismatch)
    }
}

/// `Sec-Fetch-Site` rule for HTML-app documents: absent is allowed (older
/// browsers do not send it); present must be exactly one `same-origin`.
pub fn check_fetch_site(values: &[&[u8]]) -> Result<(), HeaderError> {
    if values.is_empty() {
        return Ok(());
    }
    exact(values, b"same-origin")
}

/// Compares two byte strings in time that depends only on their lengths, never
/// on their content, and without an early exit when the lengths differ.
pub fn constant_time_eq(expected: &[u8], candidate: &[u8]) -> bool {
    // A length difference is folded into the accumulator instead of returning.
    let len_diff = (expected.len() ^ candidate.len()) as u64;
    let mut diff = std::hint::black_box(len_diff);
    let n = expected.len().max(candidate.len());
    for i in 0..n {
        // Branches here depend on `i` and the lengths only.
        let a = expected.get(i).copied().unwrap_or(0);
        let b = candidate.get(i).copied().unwrap_or(0);
        // black_box keeps the optimiser from proving the result early and
        // leaving the loop once `diff` is non-zero.
        diff = std::hint::black_box(diff | u64::from(a ^ b));
    }
    std::hint::black_box(diff) == 0
}

/// Number of random bytes in the access token.
pub const TOKEN_BYTES: usize = 32;

/// The access token. Holding it is equivalent to a shell on this PC.
/// Text form: URL-safe base64 without padding (43 characters).
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    /// 32 bytes from the operating system's random source.
    pub fn generate() -> Result<Token, getrandom::Error> {
        let mut bytes = [0u8; TOKEN_BYTES];
        getrandom::fill(&mut bytes)?;
        Ok(Token::from_bytes(bytes))
    }

    /// A token from given bytes, for tests that need a known value.
    pub fn from_bytes(bytes: [u8; TOKEN_BYTES]) -> Token {
        Token(URL_SAFE_NO_PAD.encode(bytes))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Constant-time comparison with a candidate sent by a client.
    pub fn verify(&self, candidate: &[u8]) -> bool {
        constant_time_eq(self.0.as_bytes(), candidate)
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(<redacted>)")
    }
}

/// Failures allowed in the window before a delay grows.
pub const FREE_FAILURES: u32 = 5;
/// Window over which [`FailureLog`] counts failures.
pub const FAILURE_WINDOW: Duration = Duration::from_secs(60);
/// Longest delay [`failure_delay`] returns.
pub const MAX_FAILURE_DELAY: Duration = Duration::from_secs(10);

/// How long a connection waits before it is told its token was wrong, given
/// the number of failures in the current window including this one.
///
/// 0 → none; 1..=5 → 250 ms; then doubling per further failure (500 ms, 1 s,
/// 2 s, …) up to 10 s. The delay is applied in the failing connection's own
/// task, so it slows guessing without blocking other connections.
pub fn failure_delay(failures: u32) -> Duration {
    const BASE_MS: u64 = 250;
    if failures == 0 {
        return Duration::ZERO;
    }
    if failures <= FREE_FAILURES {
        return Duration::from_millis(BASE_MS);
    }
    let shift = (failures - FREE_FAILURES).min(16);
    Duration::from_millis(BASE_MS << shift).min(MAX_FAILURE_DELAY)
}

/// Remembers recent authentication failures to feed [`failure_delay`].
/// Time is passed in; memory is bounded by `capacity` timestamps.
#[derive(Debug)]
pub struct FailureLog {
    window: Duration,
    capacity: usize,
    times: std::collections::VecDeque<Instant>,
}

impl FailureLog {
    /// Counts failures over [`FAILURE_WINDOW`], keeping at most 64 timestamps.
    pub fn new() -> Self {
        FailureLog::with_window(FAILURE_WINDOW, 64)
    }

    pub fn with_window(window: Duration, capacity: usize) -> Self {
        FailureLog {
            window,
            capacity: capacity.max(1),
            times: std::collections::VecDeque::new(),
        }
    }

    /// Records a failure at `now` and returns the number of failures within the
    /// window, this one included. Saturates at the capacity.
    pub fn record(&mut self, now: Instant) -> u32 {
        self.forget_old(now);
        if self.times.len() == self.capacity {
            self.times.pop_front();
        }
        self.times.push_back(now);
        u32::try_from(self.times.len()).unwrap_or(u32::MAX)
    }

    /// Failures within the window ending at `now`.
    pub fn count(&mut self, now: Instant) -> u32 {
        self.forget_old(now);
        u32::try_from(self.times.len()).unwrap_or(u32::MAX)
    }

    fn forget_old(&mut self, now: Instant) {
        while let Some(&t) = self.times.front() {
            // Entries from the future (a caller passing an older `now`) count as recent.
            if now.saturating_duration_since(t) >= self.window {
                self.times.pop_front();
            } else {
                break;
            }
        }
    }
}

impl Default for FailureLog {
    fn default() -> Self {
        FailureLog::new()
    }
}

/// Number of random bytes in a capability (128 bits).
pub const CAPABILITY_BYTES: usize = 16;
/// Longest lifetime a capability can be issued with; longer TTLs are clamped.
pub const MAX_CAPABILITY_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Single-use, expiring capabilities (for example HTML-app document URLs).
///
/// A capability is 16 random bytes in URL-safe base64 without padding
/// (22 characters). [`CapabilityStore::redeem`] returns the value once; an
/// expired capability and one never issued give the same `None`, and the lookup
/// compares the candidate with every stored entry in constant time, so neither
/// the answer nor its timing tells which case applied. When the store is full,
/// issuing evicts the entry closest to expiry.
pub struct CapabilityStore<T> {
    capacity: usize,
    entries: Vec<Entry<T>>,
}

struct Entry<T> {
    key: String,
    expires: Instant,
    value: T,
}

impl<T> CapabilityStore<T> {
    /// `capacity` is the most live capabilities kept (at least 1).
    pub fn new(capacity: usize) -> Self {
        CapabilityStore {
            capacity: capacity.max(1),
            entries: Vec::new(),
        }
    }

    /// Issues a capability that [`redeem`](Self::redeem) accepts at instants
    /// strictly before `now + ttl` (TTL clamped to [`MAX_CAPABILITY_TTL`]).
    pub fn issue(
        &mut self,
        value: T,
        ttl: Duration,
        now: Instant,
    ) -> Result<String, getrandom::Error> {
        let mut bytes = [0u8; CAPABILITY_BYTES];
        getrandom::fill(&mut bytes)?;
        Ok(self.insert(URL_SAFE_NO_PAD.encode(bytes), value, ttl, now))
    }

    fn insert(&mut self, key: String, value: T, ttl: Duration, now: Instant) -> String {
        self.purge_expired(now);
        if self.entries.len() >= self.capacity
            && let Some(oldest) = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.expires)
                .map(|(i, _)| i)
        {
            self.entries.swap_remove(oldest);
        }
        let expires = now.checked_add(ttl.min(MAX_CAPABILITY_TTL)).unwrap_or(now);
        self.entries.push(Entry {
            key: key.clone(),
            expires,
            value,
        });
        key
    }

    /// Takes the value of a live capability, removing it. `None` for unknown,
    /// already redeemed and expired capabilities alike.
    pub fn redeem(&mut self, candidate: &[u8], now: Instant) -> Option<T> {
        let mut found = None;
        for (i, e) in self.entries.iter().enumerate() {
            // Compare with every entry; no early exit on a match.
            if constant_time_eq(e.key.as_bytes(), candidate) {
                found = Some(i);
            }
        }
        let live = found.filter(|&i| now < self.entries[i].expires);
        let value = found.map(|i| self.entries.swap_remove(i).value);
        self.purge_expired(now);
        live.and(value)
    }

    /// Drops every capability that has expired at `now`.
    pub fn purge_expired(&mut self, now: Instant) {
        self.entries.retain(|e| now < e.expires);
    }

    /// Number of stored capabilities (expired ones are dropped lazily).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl<T> fmt::Debug for CapabilityStore<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CapabilityStore")
            .field("capacity", &self.capacity)
            .field("len", &self.entries.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORT: u16 = 47321;

    fn v(values: &[&'static str]) -> Vec<&'static [u8]> {
        values.iter().map(|s| s.as_bytes()).collect()
    }

    #[test]
    fn host_matrix() {
        let lb = Loopback::new(PORT);
        assert_eq!(lb.host(), "127.0.0.1:47321");
        assert_eq!(lb.check_host(&v(&["127.0.0.1:47321"])), Ok(()));
        let mismatches = [
            "localhost:47321",
            "LOCALHOST:47321",
            "[::1]:47321",
            "127.0.0.1",
            "127.0.0.1:",
            "127.0.0.1:47322",
            "127.0.0.1:80",
            "127.0.0.1:047321",
            "127.0.0.1:47321.",
            "127.0.0.1.:47321",
            "127.1:47321",
            "2130706433:47321",
            "0x7f.0.0.1:47321",
            " 127.0.0.1:47321",
            "127.0.0.1:47321 ",
            "127.0.0.1 :47321",
            "\t127.0.0.1:47321",
            "127.0.0.1:47321, 127.0.0.1:47321",
            "user@127.0.0.1:47321",
            "evil.example:47321",
            "",
        ];
        for m in mismatches {
            assert_eq!(lb.check_host(&v(&[m])), Err(HeaderError::Mismatch), "{m:?}");
        }
        assert_eq!(lb.check_host(&[]), Err(HeaderError::Missing));
        assert_eq!(
            lb.check_host(&v(&["127.0.0.1:47321", "127.0.0.1:47321"])),
            Err(HeaderError::Duplicate)
        );
        assert_eq!(
            lb.check_host(&v(&["evil.example", "127.0.0.1:47321"])),
            Err(HeaderError::Duplicate)
        );
        assert_eq!(
            lb.check_host(&[b"127.0.0.1:47321\xff".as_slice()]),
            Err(HeaderError::Mismatch)
        );
    }

    #[test]
    fn origin_matrix() {
        let lb = Loopback::new(PORT);
        assert_eq!(lb.origin(), "http://127.0.0.1:47321");
        assert_eq!(lb.check_origin(&v(&["http://127.0.0.1:47321"])), Ok(()));
        let mismatches = [
            "null",
            "NULL",
            "",
            "https://127.0.0.1:47321",
            "ws://127.0.0.1:47321",
            "file://",
            "HTTP://127.0.0.1:47321",
            "Http://127.0.0.1:47321",
            "http://localhost:47321",
            "http://LOCALHOST:47321",
            "http://[::1]:47321",
            "http://127.0.0.1",
            "http://127.0.0.1:",
            "http://127.0.0.1:47322",
            "http://127.0.0.1:047321",
            "http://127.0.0.1:47321/",
            "http://127.0.0.1:47321/path",
            "http://127.0.0.1:47321?q",
            "http://127.0.0.1:47321#f",
            "http://user@127.0.0.1:47321",
            "http://user:pw@127.0.0.1:47321",
            "http://127.0.0.1:47321@evil.example",
            "http://127.0.0.1:47321.evil.example",
            "127.0.0.1:47321",
            "//127.0.0.1:47321",
            " http://127.0.0.1:47321",
            "http://127.0.0.1:47321 ",
            "http://127.0.0.1:47321, http://127.0.0.1:47321",
        ];
        for m in mismatches {
            assert_eq!(
                lb.check_origin(&v(&[m])),
                Err(HeaderError::Mismatch),
                "{m:?}"
            );
        }
        assert_eq!(lb.check_origin(&[]), Err(HeaderError::Missing));
        assert_eq!(
            lb.check_origin(&v(&["http://127.0.0.1:47321", "http://127.0.0.1:47321"])),
            Err(HeaderError::Duplicate)
        );
        assert_eq!(
            lb.check_origin(&v(&["null", "http://127.0.0.1:47321"])),
            Err(HeaderError::Duplicate)
        );
    }

    #[test]
    fn default_port_follows_browser_serialization() {
        let lb = Loopback::new(80);
        assert_eq!(lb.check_host(&v(&["127.0.0.1"])), Ok(()));
        assert_eq!(
            lb.check_host(&v(&["127.0.0.1:80"])),
            Err(HeaderError::Mismatch)
        );
        assert_eq!(lb.check_origin(&v(&["http://127.0.0.1"])), Ok(()));
        assert_eq!(
            lb.check_origin(&v(&["http://127.0.0.1:80"])),
            Err(HeaderError::Mismatch)
        );
        let lb = Loopback::new(1);
        assert_eq!(lb.check_host(&v(&["127.0.0.1:1"])), Ok(()));
        let lb = Loopback::new(65535);
        assert_eq!(lb.check_origin(&v(&["http://127.0.0.1:65535"])), Ok(()));
    }

    #[test]
    fn header_lookup_collects_every_value() {
        let mut map = hyper::HeaderMap::new();
        map.append(
            hyper::header::HOST,
            hyper::header::HeaderValue::from_static("127.0.0.1:47321"),
        );
        map.append(
            hyper::header::HOST,
            hyper::header::HeaderValue::from_static("evil.example"),
        );
        let lb = Loopback::new(PORT);
        assert_eq!(map.all_values("host").len(), 2);
        assert_eq!(
            lb.check_host(&map.all_values("host")),
            Err(HeaderError::Duplicate)
        );
        assert!(map.all_values("origin").is_empty());

        let pairs: &[(&str, &str)] = &[("Origin", "http://127.0.0.1:47321"), ("ORIGIN", "null")];
        assert_eq!(
            lb.check_origin(&pairs.all_values("origin")),
            Err(HeaderError::Duplicate)
        );
    }

    #[test]
    fn fetch_site_rule() {
        assert_eq!(check_fetch_site(&[]), Ok(()));
        assert_eq!(check_fetch_site(&v(&["same-origin"])), Ok(()));
        for bad in [
            "same-site",
            "cross-site",
            "none",
            "Same-Origin",
            "same-origin ",
        ] {
            assert_eq!(
                check_fetch_site(&v(&[bad])),
                Err(HeaderError::Mismatch),
                "{bad}"
            );
        }
        assert_eq!(
            check_fetch_site(&v(&["same-origin", "same-origin"])),
            Err(HeaderError::Duplicate)
        );
    }

    #[test]
    fn constant_time_compare() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"xbc"));
        assert!(!constant_time_eq(b"abc", b"ab"));
        assert!(!constant_time_eq(b"ab", b"abc"));
        assert!(!constant_time_eq(b"abc", b""));
        assert!(!constant_time_eq(b"", b"abc"));
        // A prefix padded with zero bytes must not match a shorter value.
        assert!(!constant_time_eq(b"ab", b"ab\0"));
        assert!(!constant_time_eq(b"ab\0", b"ab"));
        // Lengths whose XOR has only high bits set still differ.
        let a = vec![0u8; 256];
        let b = vec![0u8; 512];
        assert!(!constant_time_eq(&a, &b));
    }

    #[test]
    fn token_format_and_verify() {
        let t = Token::generate().unwrap();
        assert_eq!(t.as_str().len(), 43);
        assert!(
            t.as_str()
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        let decoded = URL_SAFE_NO_PAD.decode(t.as_str()).unwrap();
        assert_eq!(decoded.len(), TOKEN_BYTES);
        assert!(t.verify(t.as_str().as_bytes()));
        assert_ne!(Token::generate().unwrap(), t);

        // 0xfb 0xff 0xbf encodes as "-_-_": the URL-safe alphabet, no '+' or '/'.
        let mut bytes = [0u8; TOKEN_BYTES];
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = [0xfb, 0xff, 0xbf][i % 3];
        }
        let known = Token::from_bytes(bytes);
        assert!(known.as_str().starts_with("-_-_"));
        assert_eq!(known.as_str().len(), 43);
        assert!(!known.verify(b""));
        assert!(!known.verify(&known.as_str().as_bytes()[..42]));
        let mut longer = known.as_str().as_bytes().to_vec();
        longer.push(b'A');
        assert!(!known.verify(&longer));
        let mut flipped = known.as_str().as_bytes().to_vec();
        flipped[42] ^= 1;
        assert!(!known.verify(&flipped));
        assert_eq!(format!("{known:?}"), "Token(<redacted>)");
    }

    #[test]
    fn failure_delay_policy() {
        assert_eq!(failure_delay(0), Duration::ZERO);
        for n in 1..=5 {
            assert_eq!(failure_delay(n), Duration::from_millis(250));
        }
        assert_eq!(failure_delay(6), Duration::from_millis(500));
        assert_eq!(failure_delay(7), Duration::from_secs(1));
        assert_eq!(failure_delay(8), Duration::from_secs(2));
        assert_eq!(failure_delay(10), Duration::from_secs(8));
        assert_eq!(failure_delay(11), MAX_FAILURE_DELAY);
        assert_eq!(failure_delay(u32::MAX), MAX_FAILURE_DELAY);
        let mut last = Duration::ZERO;
        for n in 0..100 {
            let d = failure_delay(n);
            assert!(d >= last && d <= MAX_FAILURE_DELAY);
            last = d;
        }
    }

    #[test]
    fn failure_log_window() {
        let t0 = Instant::now();
        let mut log = FailureLog::new();
        assert_eq!(log.count(t0), 0);
        for i in 1..=5 {
            assert_eq!(log.record(t0 + Duration::from_secs(i)), i as u32);
        }
        assert_eq!(log.count(t0 + Duration::from_secs(59)), 5);
        // The first failure (t0+1s) leaves the window at t0+61s.
        assert_eq!(log.count(t0 + Duration::from_secs(61)), 4);
        assert_eq!(log.record(t0 + Duration::from_secs(200)), 1);
        // A `now` older than stored entries does not panic and keeps them.
        assert_eq!(log.count(t0), 1);

        let mut small = FailureLog::with_window(Duration::from_secs(60), 3);
        for _ in 0..10 {
            small.record(t0);
        }
        assert_eq!(small.count(t0), 3);
    }

    #[test]
    fn capability_single_use() {
        let t0 = Instant::now();
        let mut store = CapabilityStore::new(8);
        let cap = store.issue("app-1", Duration::from_secs(60), t0).unwrap();
        assert_eq!(cap.len(), 22);
        assert_eq!(
            URL_SAFE_NO_PAD.decode(&cap).unwrap().len(),
            CAPABILITY_BYTES
        );
        assert_eq!(
            store.redeem(cap.as_bytes(), t0 + Duration::from_secs(59)),
            Some("app-1")
        );
        assert_eq!(
            store.redeem(cap.as_bytes(), t0 + Duration::from_secs(59)),
            None
        );
        assert!(store.is_empty());
    }

    #[test]
    fn capability_expired_and_unknown_look_alike() {
        let t0 = Instant::now();
        let mut store = CapabilityStore::new(8);
        let cap = store.issue(1u32, Duration::from_secs(60), t0).unwrap();
        let other = store.issue(2u32, Duration::from_secs(600), t0).unwrap();
        // Exactly at the expiry instant the capability is no longer valid.
        let expired = store.redeem(cap.as_bytes(), t0 + Duration::from_secs(60));
        let unknown = store.redeem(b"AAAAAAAAAAAAAAAAAAAAAA", t0 + Duration::from_secs(60));
        assert_eq!(expired, None);
        assert_eq!(unknown, None);
        assert_eq!(expired, unknown);
        // The expired entry is gone; the live one is untouched.
        assert_eq!(store.len(), 1);
        assert_eq!(store.redeem(b"", t0), None);
        assert_eq!(store.redeem(&other.as_bytes()[..21], t0), None);
        assert_eq!(
            store.redeem(other.as_bytes(), t0 + Duration::from_secs(599)),
            Some(2)
        );
    }

    #[test]
    fn capability_capacity_and_ttl_bounds() {
        let t0 = Instant::now();
        let mut store = CapabilityStore::new(2);
        let a = store.issue('a', Duration::from_secs(10), t0).unwrap();
        let b = store.issue('b', Duration::from_secs(20), t0).unwrap();
        let c = store.issue('c', Duration::from_secs(30), t0).unwrap();
        assert_eq!(store.len(), 2);
        assert_eq!(
            store.redeem(a.as_bytes(), t0),
            None,
            "soonest expiry evicted"
        );
        assert_eq!(store.redeem(b.as_bytes(), t0), Some('b'));
        assert_eq!(store.redeem(c.as_bytes(), t0), Some('c'));

        let huge = store.issue('h', Duration::MAX, t0).unwrap();
        assert_eq!(store.redeem(huge.as_bytes(), t0 + MAX_CAPABILITY_TTL), None);
        let zero = store.issue('z', Duration::ZERO, t0).unwrap();
        assert_eq!(store.redeem(zero.as_bytes(), t0), None);

        let mut purge = CapabilityStore::new(4);
        purge.issue((), Duration::from_secs(1), t0).unwrap();
        purge.issue((), Duration::from_secs(5), t0).unwrap();
        purge.purge_expired(t0 + Duration::from_secs(2));
        assert_eq!(purge.len(), 1);
    }

    #[test]
    fn capabilities_are_distinct() {
        let t0 = Instant::now();
        let mut store = CapabilityStore::new(64);
        let mut seen = std::collections::HashSet::new();
        for i in 0..64 {
            assert!(seen.insert(store.issue(i, Duration::from_secs(60), t0).unwrap()));
        }
    }
}
