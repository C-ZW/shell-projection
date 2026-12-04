//! Server side of a WebSocket (RFC 6455) subset, free of sockets and async code.
//!
//! How the server is meant to use this module (hyper 1.x, one task per connection):
//!
//! 1. Handshake. For `GET /ws`, after the Host and Origin checks in
//!    [`crate::auth`], call [`validate_upgrade`] with the request headers. On
//!    `Err(e)` answer `e.status()` (426 also carries `Sec-WebSocket-Version: 13`).
//!    On `Ok(accept)` answer 101 with `Upgrade: websocket`, `Connection: Upgrade`
//!    and `Sec-WebSocket-Accept: <accept>`, and nothing else: no extension and no
//!    subprotocol is ever negotiated, whatever the client offers. Then take the
//!    upgraded IO with `hyper::upgrade::on`.
//! 2. Reading. Keep one [`Decoder`] per connection. After each read, call
//!    [`Decoder::decode`] in a loop with a `&mut &[u8]` over the bytes read until
//!    it returns `Ok(None)` (all bytes consumed, more needed). For each event:
//!    - [`Event::Text`]: one complete, UTF-8 checked message (at most 8 MiB);
//!    - [`Event::Ping`]: write [`encode_pong`] with the same payload;
//!    - [`Event::Pong`]: liveness for the server's own pings ([`encode_ping`]);
//!    - [`Event::Close`]: write [`encode_close_reply`], flush, and close the TCP
//!      connection. The decoder ignores any later input.
//!
//!    On `Err(e)` write `e.close_frame()`, flush, and close the TCP connection;
//!    the decoder keeps returning the same error.
//! 3. Writing. Every outbound frame is produced by an `encode_*` function: a
//!    single unfragmented, unmasked frame. Application close codes are the
//!    [`CloseCode`] constants, for example [`CloseCode::UNAUTHORIZED`] (4401).
//!
//! Scope: text messages only (binary closes with 1003); client frames must be
//! masked (1002); reserved bits and opcodes close with 1002; fragmented text may
//! be interleaved with control frames; control frames carry at most 125 bytes
//! and are never fragmented; 7, 16 and 64-bit lengths are accepted without
//! requiring the minimal encoding, but a 64-bit length with the high bit set
//! closes with 1002; a message larger than the cap closes with 1009 as soon as a
//! frame header announces it, before anything is allocated; invalid UTF-8 closes
//! with 1007. Memory held by a decoder never exceeds the message cap plus 125
//! bytes plus a 14-byte header, and grows only as payload bytes actually arrive.

use crate::auth::{HeaderLookup, single_value};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sha1::{Digest, Sha1};
use std::fmt;

/// The GUID appended to the client key (RFC 6455 section 1.3).
pub const ACCEPT_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
/// Largest inbound message, summed over its fragments.
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
/// Largest control frame payload.
pub const MAX_CONTROL_PAYLOAD: usize = 125;

const OP_CONTINUATION: u8 = 0x0;
const OP_TEXT: u8 = 0x1;
const OP_BINARY: u8 = 0x2;
const OP_CLOSE: u8 = 0x8;
const OP_PING: u8 = 0x9;
const OP_PONG: u8 = 0xA;

/// A close status code that may appear in a close frame on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CloseCode(u16);

impl CloseCode {
    pub const NORMAL: CloseCode = CloseCode(1000);
    pub const GOING_AWAY: CloseCode = CloseCode(1001);
    pub const PROTOCOL_ERROR: CloseCode = CloseCode(1002);
    pub const UNSUPPORTED_DATA: CloseCode = CloseCode(1003);
    pub const INVALID_PAYLOAD: CloseCode = CloseCode(1007);
    pub const POLICY_VIOLATION: CloseCode = CloseCode(1008);
    pub const MESSAGE_TOO_BIG: CloseCode = CloseCode(1009);
    pub const INTERNAL_ERROR: CloseCode = CloseCode(1011);
    /// Too many connections; the page may retry.
    pub const TRY_AGAIN_LATER: CloseCode = CloseCode(1013);
    /// Missing, late or wrong token in the first message.
    pub const UNAUTHORIZED: CloseCode = CloseCode(4401);

    /// A code allowed on the wire: 1000–1003, 1007–1014 (registered codes),
    /// 3000–4999 (libraries and applications). 1004, 1005, 1006 and 1015 are
    /// reserved and never sent, so they are refused here and when received.
    pub const fn new(code: u16) -> Option<CloseCode> {
        match code {
            1000..=1003 | 1007..=1014 | 3000..=4999 => Some(CloseCode(code)),
            _ => None,
        }
    }

    pub const fn get(self) -> u16 {
        self.0
    }
}

/// Status code and reason of a close frame the peer sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseFrame {
    pub code: CloseCode,
    pub reason: String,
}

/// A complete inbound unit produced by the [`Decoder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Text(String),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    /// `None` when the close frame had no payload.
    Close(Option<CloseFrame>),
}

/// The connection must be closed with this code; send [`Self::close_frame`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtocolError {
    pub code: CloseCode,
    pub reason: &'static str,
}

impl ProtocolError {
    const fn new(code: CloseCode, reason: &'static str) -> Self {
        ProtocolError { code, reason }
    }

    /// The close frame to send before closing the TCP connection.
    pub fn close_frame(&self) -> Vec<u8> {
        encode_close(self.code, self.reason)
    }
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "websocket {}: {}", self.code.0, self.reason)
    }
}

impl std::error::Error for ProtocolError {}

const RESERVED_BITS: ProtocolError =
    ProtocolError::new(CloseCode::PROTOCOL_ERROR, "reserved bits set");
const RESERVED_OPCODE: ProtocolError =
    ProtocolError::new(CloseCode::PROTOCOL_ERROR, "reserved opcode");
const BINARY: ProtocolError = ProtocolError::new(
    CloseCode::UNSUPPORTED_DATA,
    "binary messages are not supported",
);
const STRAY_CONTINUATION: ProtocolError = ProtocolError::new(
    CloseCode::PROTOCOL_ERROR,
    "continuation frame without a message",
);
const NESTED_MESSAGE: ProtocolError = ProtocolError::new(
    CloseCode::PROTOCOL_ERROR,
    "new message inside a fragmented message",
);
const FRAGMENTED_CONTROL: ProtocolError =
    ProtocolError::new(CloseCode::PROTOCOL_ERROR, "fragmented control frame");
const UNMASKED: ProtocolError =
    ProtocolError::new(CloseCode::PROTOCOL_ERROR, "client frame is not masked");
const CONTROL_TOO_LONG: ProtocolError =
    ProtocolError::new(CloseCode::PROTOCOL_ERROR, "control frame too long");
const BAD_LENGTH: ProtocolError =
    ProtocolError::new(CloseCode::PROTOCOL_ERROR, "invalid frame length");
const TOO_BIG: ProtocolError = ProtocolError::new(CloseCode::MESSAGE_TOO_BIG, "message too big");
const BAD_UTF8: ProtocolError = ProtocolError::new(CloseCode::INVALID_PAYLOAD, "invalid UTF-8");
const BAD_CLOSE: ProtocolError =
    ProtocolError::new(CloseCode::PROTOCOL_ERROR, "invalid close frame");

enum State {
    Header,
    Payload,
    Closed,
    Failed(ProtocolError),
}

/// Incremental decoder of client-to-server frames.
pub struct Decoder {
    max_message: usize,
    state: State,
    header: [u8; 14],
    header_len: usize,
    fin: bool,
    opcode: u8,
    mask: [u8; 4],
    mask_pos: usize,
    remaining: u64,
    in_message: bool,
    message: Vec<u8>,
    control: Vec<u8>,
}

impl Default for Decoder {
    fn default() -> Self {
        Decoder::new()
    }
}

impl fmt::Debug for Decoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Decoder")
            .field("max_message", &self.max_message)
            .field("buffered", &self.message.len())
            .finish()
    }
}

impl Decoder {
    /// A decoder with the [`MAX_MESSAGE_BYTES`] cap.
    pub fn new() -> Self {
        Decoder::with_max_message(MAX_MESSAGE_BYTES)
    }

    /// A decoder with another message cap (tests, or a stricter pre-auth cap).
    pub fn with_max_message(max_message: usize) -> Self {
        Decoder {
            max_message,
            state: State::Header,
            header: [0; 14],
            header_len: 0,
            fin: false,
            opcode: 0,
            mask: [0; 4],
            mask_pos: 0,
            remaining: 0,
            in_message: false,
            message: Vec::new(),
            control: Vec::new(),
        }
    }

    /// Consumes bytes from the front of `input` until one event is complete.
    ///
    /// `Ok(Some(event))` may leave bytes in `input`; call again. `Ok(None)` means
    /// `input` is now empty and more bytes are needed. `Err` is final: the same
    /// error is returned on every later call. After an [`Event::Close`], every
    /// later call consumes its input and returns `Ok(None)`.
    pub fn decode(&mut self, input: &mut &[u8]) -> Result<Option<Event>, ProtocolError> {
        match self.step(input) {
            Ok(event) => Ok(event),
            Err(e) => {
                self.state = State::Failed(e);
                self.message = Vec::new();
                self.control = Vec::new();
                Err(e)
            }
        }
    }

    /// Bytes of a fragmented message received so far.
    pub fn buffered_len(&self) -> usize {
        self.message.len()
    }

    fn step(&mut self, input: &mut &[u8]) -> Result<Option<Event>, ProtocolError> {
        loop {
            match self.state {
                State::Failed(e) => return Err(e),
                State::Closed => {
                    *input = &[];
                    return Ok(None);
                }
                State::Header => {
                    let Some((&byte, rest)) = input.split_first() else {
                        return Ok(None);
                    };
                    *input = rest;
                    self.header_byte(byte)?;
                }
                State::Payload => {
                    if self.remaining == 0 {
                        if let Some(event) = self.finish_frame()? {
                            return Ok(Some(event));
                        }
                        continue;
                    }
                    if input.is_empty() {
                        return Ok(None);
                    }
                    let n = usize::try_from(self.remaining)
                        .unwrap_or(usize::MAX)
                        .min(input.len());
                    let (chunk, rest) = input.split_at(n);
                    *input = rest;
                    self.take_payload(chunk);
                }
            }
        }
    }

    fn is_control(&self) -> bool {
        self.opcode & 0x8 != 0
    }

    fn header_byte(&mut self, byte: u8) -> Result<(), ProtocolError> {
        self.header[self.header_len] = byte;
        self.header_len += 1;
        match self.header_len {
            1 => return self.check_first_byte(byte),
            2 => self.check_second_byte(byte)?,
            _ => {}
        }
        let ext = match self.header[1] & 0x7f {
            126 => 2,
            127 => 8,
            _ => 0,
        };
        if ext > 0 && self.header_len == 2 + ext {
            let len = if ext == 2 {
                u64::from(u16::from_be_bytes([self.header[2], self.header[3]]))
            } else {
                let mut b = [0u8; 8];
                b.copy_from_slice(&self.header[2..10]);
                u64::from_be_bytes(b)
            };
            if len & (1 << 63) != 0 {
                return Err(BAD_LENGTH);
            }
            self.check_length(len)?;
        }
        if self.header_len >= 2 && self.header_len == 2 + ext + 4 {
            let start = 2 + ext;
            self.mask.copy_from_slice(&self.header[start..start + 4]);
            self.mask_pos = 0;
            self.header_len = 0;
            self.state = State::Payload;
            if self.is_control() {
                // At most 125 bytes, known from the header.
                self.control = Vec::with_capacity(self.remaining as usize);
            }
        }
        Ok(())
    }

    fn check_first_byte(&mut self, byte: u8) -> Result<(), ProtocolError> {
        if byte & 0x70 != 0 {
            return Err(RESERVED_BITS);
        }
        self.fin = byte & 0x80 != 0;
        self.opcode = byte & 0x0f;
        match self.opcode {
            OP_CONTINUATION if !self.in_message => Err(STRAY_CONTINUATION),
            OP_CONTINUATION => Ok(()),
            OP_TEXT if self.in_message => Err(NESTED_MESSAGE),
            OP_TEXT => Ok(()),
            OP_BINARY => Err(BINARY),
            OP_CLOSE | OP_PING | OP_PONG if !self.fin => Err(FRAGMENTED_CONTROL),
            OP_CLOSE | OP_PING | OP_PONG => Ok(()),
            _ => Err(RESERVED_OPCODE),
        }
    }

    fn check_second_byte(&mut self, byte: u8) -> Result<(), ProtocolError> {
        if byte & 0x80 == 0 {
            return Err(UNMASKED);
        }
        let len7 = byte & 0x7f;
        if self.is_control() && usize::from(len7) > MAX_CONTROL_PAYLOAD {
            return Err(CONTROL_TOO_LONG);
        }
        if len7 < 126 {
            self.check_length(u64::from(len7))?;
        }
        Ok(())
    }

    fn check_length(&mut self, len: u64) -> Result<(), ProtocolError> {
        if !self.is_control() {
            let total = (self.message.len() as u64).saturating_add(len);
            if total > self.max_message as u64 {
                return Err(TOO_BIG);
            }
        }
        self.remaining = len;
        Ok(())
    }

    fn take_payload(&mut self, chunk: &[u8]) {
        let mask = self.mask;
        let mut pos = self.mask_pos;
        let target = if self.is_control() {
            &mut self.control
        } else {
            // Grow geometrically, but never past the end this frame announced
            // (which is within the cap), so capacity stays below the cap.
            let needed = self.message.len() + chunk.len();
            if needed > self.message.capacity() {
                let frame_end = self
                    .message
                    .len()
                    .saturating_add(usize::try_from(self.remaining).unwrap_or(usize::MAX));
                let target = needed
                    .max(self.message.capacity().saturating_mul(2))
                    .min(frame_end);
                self.message.reserve_exact(target - self.message.len());
            }
            &mut self.message
        };
        target.extend(chunk.iter().map(|&b| {
            let out = b ^ mask[pos];
            pos = (pos + 1) & 3;
            out
        }));
        self.mask_pos = pos;
        self.remaining -= chunk.len() as u64;
    }

    fn finish_frame(&mut self) -> Result<Option<Event>, ProtocolError> {
        self.state = State::Header;
        match self.opcode {
            OP_TEXT | OP_CONTINUATION => {
                if !self.fin {
                    self.in_message = true;
                    return Ok(None);
                }
                self.in_message = false;
                let bytes = std::mem::take(&mut self.message);
                String::from_utf8(bytes)
                    .map(|s| Some(Event::Text(s)))
                    .map_err(|_| BAD_UTF8)
            }
            OP_PING => Ok(Some(Event::Ping(std::mem::take(&mut self.control)))),
            OP_PONG => Ok(Some(Event::Pong(std::mem::take(&mut self.control)))),
            OP_CLOSE => {
                let payload = std::mem::take(&mut self.control);
                let frame = parse_close(&payload)?;
                self.state = State::Closed;
                self.message = Vec::new();
                Ok(Some(Event::Close(frame)))
            }
            // Unreachable: other opcodes are refused in the header.
            _ => Err(RESERVED_OPCODE),
        }
    }
}

fn parse_close(payload: &[u8]) -> Result<Option<CloseFrame>, ProtocolError> {
    match payload {
        [] => Ok(None),
        [_] => Err(BAD_CLOSE),
        [hi, lo, reason @ ..] => {
            let code = CloseCode::new(u16::from_be_bytes([*hi, *lo])).ok_or(BAD_CLOSE)?;
            let reason = std::str::from_utf8(reason).map_err(|_| BAD_UTF8)?;
            Ok(Some(CloseFrame {
                code,
                reason: reason.to_string(),
            }))
        }
    }
}

fn encode_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let len = payload.len();
    let mut out = Vec::with_capacity(len + 10);
    out.push(0x80 | opcode);
    if len < 126 {
        out.push(len as u8);
    } else if let Ok(len16) = u16::try_from(len) {
        out.push(126);
        out.extend_from_slice(&len16.to_be_bytes());
    } else {
        out.push(127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    out.extend_from_slice(payload);
    out
}

/// One unmasked, unfragmented text frame.
pub fn encode_text(text: &str) -> Vec<u8> {
    encode_frame(OP_TEXT, text.as_bytes())
}

/// A ping frame; a payload over 125 bytes is cut to 125.
pub fn encode_ping(payload: &[u8]) -> Vec<u8> {
    encode_frame(OP_PING, &payload[..payload.len().min(MAX_CONTROL_PAYLOAD)])
}

/// A pong frame; a payload over 125 bytes is cut to 125. The payload of a
/// decoded [`Event::Ping`] always fits.
pub fn encode_pong(payload: &[u8]) -> Vec<u8> {
    encode_frame(OP_PONG, &payload[..payload.len().min(MAX_CONTROL_PAYLOAD)])
}

/// A close frame with a code and a reason. The reason is cut at a character
/// boundary to fit the 123 bytes a control frame leaves for it.
pub fn encode_close(code: CloseCode, reason: &str) -> Vec<u8> {
    let mut end = reason.len().min(MAX_CONTROL_PAYLOAD - 2);
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    let mut payload = Vec::with_capacity(2 + end);
    payload.extend_from_slice(&code.0.to_be_bytes());
    payload.extend_from_slice(&reason.as_bytes()[..end]);
    encode_frame(OP_CLOSE, &payload)
}

/// The answer to a close frame from the peer: echoes its status code with an
/// empty reason, or an empty close frame if it carried no code.
pub fn encode_close_reply(received: Option<&CloseFrame>) -> Vec<u8> {
    match received {
        Some(frame) => encode_close(frame.code, ""),
        None => encode_frame(OP_CLOSE, &[]),
    }
}

/// Why an upgrade request was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandshakeError {
    /// `Upgrade` does not list `websocket`.
    NotWebSocket,
    /// `Connection` does not list `upgrade`.
    ConnectionNotUpgrade,
    /// `Sec-WebSocket-Version` is missing, repeated or not `13`.
    UnsupportedVersion,
    /// `Sec-WebSocket-Key` is missing, repeated or not base64 of 16 bytes.
    BadKey,
}

impl HandshakeError {
    /// HTTP status to answer with. 426 must carry `Sec-WebSocket-Version: 13`.
    pub fn status(self) -> u16 {
        match self {
            HandshakeError::UnsupportedVersion => 426,
            _ => 400,
        }
    }
}

/// `Sec-WebSocket-Accept` for a client key: base64(SHA-1(key + GUID)).
pub fn accept_key(key: &[u8]) -> String {
    let mut sha = Sha1::new();
    sha.update(key);
    sha.update(ACCEPT_GUID.as_bytes());
    STANDARD.encode(sha.finalize())
}

/// Validates the WebSocket headers of an upgrade request and returns the
/// `Sec-WebSocket-Accept` value. The caller checks the method (GET), the HTTP
/// version (1.1), the path, Host and Origin.
///
/// `Upgrade` and `Connection` are token lists, compared case-insensitively, and
/// may span several header lines (`Connection: keep-alive, Upgrade`).
/// `Sec-WebSocket-Version` and `Sec-WebSocket-Key` must appear exactly once.
/// The key must be canonical, padded standard base64 of exactly 16 bytes.
/// `Sec-WebSocket-Extensions` and `Sec-WebSocket-Protocol` are ignored: the
/// response never selects one.
pub fn validate_upgrade<H: HeaderLookup + ?Sized>(headers: &H) -> Result<String, HandshakeError> {
    if !has_token(&headers.all_values("upgrade"), b"websocket") {
        return Err(HandshakeError::NotWebSocket);
    }
    if !has_token(&headers.all_values("connection"), b"upgrade") {
        return Err(HandshakeError::ConnectionNotUpgrade);
    }
    let version = single_value(&headers.all_values("sec-websocket-version"))
        .map_err(|_| HandshakeError::UnsupportedVersion)?;
    if version != b"13" {
        return Err(HandshakeError::UnsupportedVersion);
    }
    let key = single_value(&headers.all_values("sec-websocket-key"))
        .map_err(|_| HandshakeError::BadKey)?;
    match STANDARD.decode(key) {
        Ok(raw) if raw.len() == 16 => Ok(accept_key(key)),
        _ => Err(HandshakeError::BadKey),
    }
}

fn has_token(values: &[&[u8]], token: &[u8]) -> bool {
    values
        .iter()
        .flat_map(|v| v.split(|&b| b == b','))
        .any(|t| trim_ows(t).eq_ignore_ascii_case(token))
}

fn trim_ows(mut s: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = s {
        s = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = s {
        s = rest;
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 4] = [0x37, 0xfa, 0x21, 0x3d];

    /// A client frame: `first` is the first byte (FIN, RSV, opcode).
    fn client_frame(first: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
        let len = payload.len();
        let mut out = vec![first];
        if len < 126 {
            out.push(0x80 | len as u8);
        } else if len <= 0xffff {
            out.push(0x80 | 126);
            out.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            out.push(0x80 | 127);
            out.extend_from_slice(&(len as u64).to_be_bytes());
        }
        out.extend_from_slice(&mask);
        out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        out
    }

    fn text(payload: &[u8]) -> Vec<u8> {
        client_frame(0x81, payload, KEY)
    }

    /// Decodes all of `bytes`, collecting events until the input is consumed
    /// or an error occurs.
    fn decode_all(dec: &mut Decoder, bytes: &[u8]) -> (Vec<Event>, Option<ProtocolError>) {
        let mut input = bytes;
        let mut events = Vec::new();
        loop {
            match dec.decode(&mut input) {
                Ok(Some(e)) => events.push(e),
                Ok(None) => return (events, None),
                Err(e) => return (events, Some(e)),
            }
        }
    }

    fn error_of(bytes: &[u8]) -> ProtocolError {
        let (_, err) = decode_all(&mut Decoder::new(), bytes);
        err.expect("expected a protocol error")
    }

    fn text_event(s: &str) -> Event {
        Event::Text(s.to_string())
    }

    #[test]
    fn rfc_accept_key_vector() {
        assert_eq!(
            accept_key(b"dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    fn upgrade_headers() -> Vec<(&'static str, &'static str)> {
        vec![
            ("Host", "127.0.0.1:47321"),
            ("Upgrade", "websocket"),
            ("Connection", "Upgrade"),
            ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
            ("Sec-WebSocket-Version", "13"),
        ]
    }

    fn with(name: &'static str, values: &[&'static str]) -> Vec<(&'static str, &'static str)> {
        let mut h: Vec<_> = upgrade_headers()
            .into_iter()
            .filter(|(n, _)| !n.eq_ignore_ascii_case(name))
            .collect();
        h.extend(values.iter().map(|v| (name, *v)));
        h
    }

    #[test]
    fn handshake_accepts_valid_requests() {
        let ok = Ok("s3pPLMBiTxaQ9kYGzzhZRbK+xOo=".to_string());
        assert_eq!(validate_upgrade(upgrade_headers().as_slice()), ok);
        assert_eq!(
            validate_upgrade(with("Upgrade", &["WebSocket"]).as_slice()),
            ok
        );
        assert_eq!(
            validate_upgrade(with("Connection", &["keep-alive, Upgrade"]).as_slice()),
            ok
        );
        assert_eq!(
            validate_upgrade(with("Connection", &["keep-alive", "upgrade"]).as_slice()),
            ok
        );
        assert_eq!(
            validate_upgrade(with("Connection", &["keep-alive,\tUPGRADE "]).as_slice()),
            ok
        );
        let mut offered = upgrade_headers();
        offered.push((
            "Sec-WebSocket-Extensions",
            "permessage-deflate; client_max_window_bits",
        ));
        offered.push(("Sec-WebSocket-Protocol", "chat, superchat"));
        assert_eq!(validate_upgrade(offered.as_slice()), ok);

        let mut map = hyper::HeaderMap::new();
        for (n, v) in upgrade_headers() {
            let name = hyper::header::HeaderName::from_bytes(n.as_bytes()).unwrap();
            map.append(name, hyper::header::HeaderValue::from_static(v));
        }
        assert_eq!(validate_upgrade(&map), ok);
    }

    #[test]
    fn handshake_refusals() {
        use HandshakeError::*;
        let cases: Vec<(Vec<(&str, &str)>, HandshakeError)> = vec![
            (with("Upgrade", &[]), NotWebSocket),
            (with("Upgrade", &["h2c"]), NotWebSocket),
            (with("Upgrade", &["websocket/13"]), NotWebSocket),
            (with("Connection", &[]), ConnectionNotUpgrade),
            (with("Connection", &["keep-alive"]), ConnectionNotUpgrade),
            (with("Connection", &["upgraded"]), ConnectionNotUpgrade),
            (with("Sec-WebSocket-Version", &[]), UnsupportedVersion),
            (with("Sec-WebSocket-Version", &["8"]), UnsupportedVersion),
            (
                with("Sec-WebSocket-Version", &["13, 8"]),
                UnsupportedVersion,
            ),
            (
                with("Sec-WebSocket-Version", &["13", "13"]),
                UnsupportedVersion,
            ),
            (with("Sec-WebSocket-Key", &[]), BadKey),
            (
                with(
                    "Sec-WebSocket-Key",
                    &["dGhlIHNhbXBsZSBub25jZQ==", "dGhlIHNhbXBsZSBub25jZQ=="],
                ),
                BadKey,
            ),
            (
                with("Sec-WebSocket-Key", &["dGhlIHNhbXBsZSBub25jZQ"]),
                BadKey,
            ),
            (
                with("Sec-WebSocket-Key", &["dGhlIHNhbXBsZSBub25jZQ=== "]),
                BadKey,
            ),
            (with("Sec-WebSocket-Key", &["dGhlIHNhbXBsZSBub25j"]), BadKey), // 15 bytes
            (
                with("Sec-WebSocket-Key", &["dGhlIHNhbXBsZSBub25jZTE="]),
                BadKey,
            ), // 17 bytes
            (
                with("Sec-WebSocket-Key", &["dGhlIHNhbXBsZSBub25jZR=="]),
                BadKey,
            ), // non-canonical
            (
                with("Sec-WebSocket-Key", &["dGhl_HNhbXBsZSBub25jZQ=="]),
                BadKey,
            ), // URL-safe alphabet
            (with("Sec-WebSocket-Key", &[""]), BadKey),
        ];
        for (headers, expected) in cases {
            assert_eq!(
                validate_upgrade(headers.as_slice()),
                Err(expected),
                "{headers:?}"
            );
        }
        assert_eq!(UnsupportedVersion.status(), 426);
        assert_eq!(BadKey.status(), 400);
        assert_eq!(NotWebSocket.status(), 400);
    }

    #[test]
    fn rfc_5_7_examples() {
        // A single-frame unmasked text message: what the server sends, and what it
        // refuses from a client.
        let unmasked_hello = [0x81, 0x05, 0x48, 0x65, 0x6c, 0x6c, 0x6f];
        assert_eq!(encode_text("Hello"), unmasked_hello);
        assert_eq!(error_of(&unmasked_hello), UNMASKED);

        // A single-frame masked text message.
        let masked_hello = [
            0x81, 0x85, 0x37, 0xfa, 0x21, 0x3d, 0x7f, 0x9f, 0x4d, 0x51, 0x58,
        ];
        assert_eq!(
            decode_all(&mut Decoder::new(), &masked_hello),
            (vec![text_event("Hello")], None)
        );

        // A fragmented unmasked text message is refused; the same, masked, decodes.
        let fragmented = [0x01, 0x03, 0x48, 0x65, 0x6c, 0x80, 0x02, 0x6c, 0x6f];
        assert_eq!(error_of(&fragmented), UNMASKED);
        let mut masked = client_frame(0x01, b"Hel", KEY);
        masked.extend(client_frame(0x80, b"lo", KEY));
        assert_eq!(
            decode_all(&mut Decoder::new(), &masked),
            (vec![text_event("Hello")], None)
        );

        // Unmasked ping (server form) and masked pong (client form).
        assert_eq!(
            encode_ping(b"Hello"),
            [0x89, 0x05, 0x48, 0x65, 0x6c, 0x6c, 0x6f]
        );
        let masked_pong = [
            0x8a, 0x85, 0x37, 0xfa, 0x21, 0x3d, 0x7f, 0x9f, 0x4d, 0x51, 0x58,
        ];
        assert_eq!(
            decode_all(&mut Decoder::new(), &masked_pong),
            (vec![Event::Pong(b"Hello".to_vec())], None)
        );

        // 256 bytes and 64 KiB binary messages: the length forms are understood,
        // and binary is refused with 1003 at the first byte.
        let mut bin256 = vec![0x82, 0x7e, 0x01, 0x00];
        bin256.extend_from_slice(&[0u8; 256]);
        assert_eq!(error_of(&bin256), BINARY);
        let bin64k = [0x82, 0x7f, 0, 0, 0, 0, 0, 1, 0, 0];
        assert_eq!(error_of(&bin64k), BINARY);
        assert_eq!(encode_text(&"a".repeat(256))[..4], [0x81, 0x7e, 0x01, 0x00]);
        assert_eq!(
            encode_text(&"a".repeat(65536))[..10],
            [0x81, 0x7f, 0, 0, 0, 0, 0, 1, 0, 0]
        );
    }

    #[test]
    fn round_trip_around_length_boundaries() {
        for size in [0, 1, 124, 125, 126, 127, 65534, 65535, 65536, 65537] {
            let message: String = (0..size)
                .map(|i| char::from(b'a' + (i % 26) as u8))
                .collect();
            let server = encode_text(&message);
            // Header form chosen by the encoder.
            let (ext, len_field) = match size {
                0..=125 => (0, size as u64),
                126..=65535 => (2, u64::from(u16::from_be_bytes([server[2], server[3]]))),
                _ => (8, u64::from_be_bytes(server[2..10].try_into().unwrap())),
            };
            assert_eq!(server[0], 0x81);
            assert_eq!(server[1] & 0x80, 0, "server frames are unmasked");
            match ext {
                0 => assert_eq!(server[1] as usize, size),
                2 => assert_eq!(server[1], 126),
                _ => assert_eq!(server[1], 127),
            }
            assert_eq!(len_field, size as u64);
            assert_eq!(server.len(), 2 + ext + size);

            // Turn the server frame into a masked client frame.
            let mut client = server[..2 + ext].to_vec();
            client[1] |= 0x80;
            let mask = [0xa1, 0x02, 0xf3, 0x44];
            client.extend_from_slice(&mask);
            client.extend(
                server[2 + ext..]
                    .iter()
                    .enumerate()
                    .map(|(i, b)| b ^ mask[i % 4]),
            );
            assert_eq!(client, client_frame(0x81, message.as_bytes(), mask));

            let (events, err) = decode_all(&mut Decoder::new(), &client);
            assert_eq!(err, None, "size {size}");
            assert_eq!(events, vec![Event::Text(message.clone())], "size {size}");

            // The same bytes fed in uneven pieces.
            let mut dec = Decoder::new();
            let mut got = Vec::new();
            for piece in client.chunks(7) {
                let (mut e, err) = decode_all(&mut dec, piece);
                assert_eq!(err, None);
                got.append(&mut e);
            }
            assert_eq!(got, vec![Event::Text(message)], "size {size} in pieces");
        }
    }

    #[test]
    fn byte_at_a_time_and_several_frames_per_read() {
        let mut stream = text(b"one");
        stream.extend(client_frame(0x89, b"p", KEY));
        stream.extend(text("två".as_bytes()));
        stream.extend(client_frame(0x88, &[0x03, 0xe8], KEY));
        let expected = vec![
            text_event("one"),
            Event::Ping(b"p".to_vec()),
            text_event("två"),
            Event::Close(Some(CloseFrame {
                code: CloseCode::NORMAL,
                reason: String::new(),
            })),
        ];
        assert_eq!(
            decode_all(&mut Decoder::new(), &stream),
            (expected.clone(), None)
        );
        let mut dec = Decoder::new();
        let mut got = Vec::new();
        for b in &stream {
            let (mut e, err) = decode_all(&mut dec, std::slice::from_ref(b));
            assert_eq!(err, None);
            got.append(&mut e);
        }
        assert_eq!(got, expected);
    }

    #[test]
    fn unmasked_client_frames_close_1002() {
        for first in [0x81u8, 0x01, 0x89, 0x8a, 0x88] {
            let e = error_of(&[first, 0x00]);
            assert_eq!(e.code, CloseCode::PROTOCOL_ERROR, "{first:#x}");
            assert_eq!(e, UNMASKED);
        }
    }

    #[test]
    fn reserved_bits_close_1002() {
        for rsv in [0x40u8, 0x20, 0x10, 0x70] {
            assert_eq!(
                error_of(&client_frame(0x81 | rsv, b"x", KEY)),
                RESERVED_BITS
            );
            assert_eq!(error_of(&client_frame(0x89 | rsv, b"", KEY)), RESERVED_BITS);
        }
    }

    #[test]
    fn reserved_opcodes_close_1002() {
        for op in [3u8, 4, 5, 6, 7, 0xb, 0xc, 0xd, 0xe, 0xf] {
            assert_eq!(
                error_of(&client_frame(0x80 | op, b"", KEY)),
                RESERVED_OPCODE,
                "{op:#x}"
            );
        }
    }

    #[test]
    fn binary_closes_1003() {
        let e = error_of(&client_frame(0x82, b"\x00\x01", KEY));
        assert_eq!(e.code, CloseCode::UNSUPPORTED_DATA);
        // Also as the first fragment of a fragmented message.
        assert_eq!(error_of(&client_frame(0x02, b"\x00", KEY)), BINARY);
    }

    #[test]
    fn fragmentation_rules() {
        // Continuation with no message started.
        assert_eq!(error_of(&client_frame(0x80, b"x", KEY)), STRAY_CONTINUATION);
        assert_eq!(error_of(&client_frame(0x00, b"x", KEY)), STRAY_CONTINUATION);
        // A new text frame while a message is open.
        let mut s = client_frame(0x01, b"a", KEY);
        s.extend(text(b"b"));
        assert_eq!(error_of(&s), NESTED_MESSAGE);
        // A continuation after a complete message.
        let mut s = text(b"a");
        s.extend(client_frame(0x80, b"b", KEY));
        let (events, err) = decode_all(&mut Decoder::new(), &s);
        assert_eq!(events, vec![text_event("a")]);
        assert_eq!(err, Some(STRAY_CONTINUATION));
    }

    #[test]
    fn interleaved_control_frames_in_fragmented_message() {
        let mut s = client_frame(0x01, b"Hel", KEY);
        s.extend(client_frame(0x89, b"ping-1", [1, 2, 3, 4]));
        s.extend(client_frame(0x00, b"", KEY));
        s.extend(client_frame(0x8a, b"", KEY));
        s.extend(client_frame(0x00, b"l", [9, 9, 9, 9]));
        s.extend(client_frame(0x89, b"", KEY));
        s.extend(client_frame(0x80, b"o", KEY));
        let (events, err) = decode_all(&mut Decoder::new(), &s);
        assert_eq!(err, None);
        assert_eq!(
            events,
            vec![
                Event::Ping(b"ping-1".to_vec()),
                Event::Pong(Vec::new()),
                Event::Ping(Vec::new()),
                text_event("Hello"),
            ]
        );
        // A close in the middle of a fragmented message ends the connection.
        let mut s = client_frame(0x01, b"Hel", KEY);
        s.extend(client_frame(0x88, &[0x03, 0xe9], KEY));
        s.extend(client_frame(0x80, b"lo", KEY));
        let (events, err) = decode_all(&mut Decoder::new(), &s);
        assert_eq!(err, None);
        assert_eq!(
            events,
            vec![Event::Close(Some(CloseFrame {
                code: CloseCode::GOING_AWAY,
                reason: String::new()
            }))]
        );
    }

    #[test]
    fn control_frame_limits() {
        let ok = client_frame(0x89, &[7u8; 125], KEY);
        assert_eq!(
            decode_all(&mut Decoder::new(), &ok),
            (vec![Event::Ping(vec![7u8; 125])], None)
        );
        assert_eq!(
            error_of(&client_frame(0x89, &[7u8; 126], KEY)),
            CONTROL_TOO_LONG
        );
        assert_eq!(
            error_of(&client_frame(0x8a, &[7u8; 65536], KEY)),
            CONTROL_TOO_LONG
        );
        assert_eq!(
            error_of(&client_frame(0x88, &[0u8; 200], KEY)),
            CONTROL_TOO_LONG
        );
        // Control frames must not be fragmented.
        for op in [0x08u8, 0x09, 0x0a] {
            assert_eq!(error_of(&client_frame(op, b"", KEY)), FRAGMENTED_CONTROL);
        }
    }

    #[test]
    fn length_encodings() {
        // Non-minimal encodings are accepted: 5 bytes in the 16 and 64-bit forms.
        let mut s16 = vec![0x81, 0x80 | 126, 0, 5];
        s16.extend_from_slice(&[0; 4]);
        s16.extend_from_slice(b"hello");
        assert_eq!(
            decode_all(&mut Decoder::new(), &s16),
            (vec![text_event("hello")], None)
        );
        let mut s64 = vec![0x81, 0x80 | 127, 0, 0, 0, 0, 0, 0, 0, 5];
        s64.extend_from_slice(&[0; 4]);
        s64.extend_from_slice(b"hello");
        assert_eq!(
            decode_all(&mut Decoder::new(), &s64),
            (vec![text_event("hello")], None)
        );
        // The 64-bit high bit is refused, with or without other bits.
        let high = [0x81, 0x80 | 127, 0x80, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(error_of(&high), BAD_LENGTH);
        let all = [
            0x81,
            0x80 | 127,
            0xff,
            0xff,
            0xff,
            0xff,
            0xff,
            0xff,
            0xff,
            0xff,
        ];
        assert_eq!(error_of(&all), BAD_LENGTH);
        // Largest legal 64-bit length: refused by the cap, not as malformed.
        let max = [
            0x81,
            0x80 | 127,
            0x7f,
            0xff,
            0xff,
            0xff,
            0xff,
            0xff,
            0xff,
            0xff,
        ];
        assert_eq!(error_of(&max), TOO_BIG);
    }

    #[test]
    fn message_cap_before_allocation() {
        // The header alone triggers 1009, before any payload byte or allocation.
        let mut dec = Decoder::new();
        let over = (MAX_MESSAGE_BYTES + 1) as u64;
        let mut header = vec![0x81, 0x80 | 127];
        header.extend_from_slice(&over.to_be_bytes());
        let (_, err) = decode_all(&mut dec, &header);
        assert_eq!(err, Some(TOO_BIG));
        assert_eq!(TOO_BIG.code, CloseCode::MESSAGE_TOO_BIG);
        assert_eq!(dec.message.capacity(), 0);

        // Exactly at the cap is accepted.
        let exact = vec![b'x'; MAX_MESSAGE_BYTES];
        let (events, err) = decode_all(&mut Decoder::new(), &text(&exact));
        assert_eq!(err, None);
        assert_eq!(events.len(), 1);

        // The cap applies to the sum of fragments, checked at each header.
        let mut dec = Decoder::with_max_message(10);
        let mut s = client_frame(0x01, b"12345", KEY);
        s.extend(client_frame(0x00, b"6789", KEY));
        let (events, err) = decode_all(&mut dec, &s);
        assert_eq!((events, err), (vec![], None));
        assert_eq!(dec.buffered_len(), 9);
        let (_, err) = decode_all(&mut dec, &[0x80, 0x82]);
        assert_eq!(err, Some(TOO_BIG));
        let mut dec = Decoder::with_max_message(10);
        let mut s = client_frame(0x01, b"12345", KEY);
        s.extend(client_frame(0x80, b"67890", KEY));
        assert_eq!(
            decode_all(&mut dec, &s),
            (vec![text_event("1234567890")], None)
        );

        // Control frames do not count against the message cap.
        let mut dec = Decoder::with_max_message(4);
        let mut s = client_frame(0x01, b"ab", KEY);
        s.extend(client_frame(0x89, &[1u8; 100], KEY));
        s.extend(client_frame(0x80, b"cd", KEY));
        let (events, err) = decode_all(&mut dec, &s);
        assert_eq!(err, None);
        assert_eq!(
            events,
            vec![Event::Ping(vec![1u8; 100]), text_event("abcd")]
        );
    }

    #[test]
    fn invalid_utf8_closes_1007() {
        for bad in [
            &b"\xff"[..],
            b"\xc0\xaf",         // overlong
            b"\xed\xa0\x80",     // surrogate
            b"\xf4\x90\x80\x80", // above U+10FFFF
            b"ok\xe2\x82",       // truncated at the end
        ] {
            let e = error_of(&text(bad));
            assert_eq!(e, BAD_UTF8, "{bad:?}");
            assert_eq!(e.code, CloseCode::INVALID_PAYLOAD);
        }
    }

    #[test]
    fn code_points_split_across_fragments() {
        let euro = "€".as_bytes(); // e2 82 ac
        let emoji = "😀".as_bytes(); // f0 9f 98 80
        let mut s = client_frame(0x01, &euro[..1], KEY);
        s.extend(client_frame(0x00, &euro[1..2], KEY));
        s.extend(client_frame(0x89, b"", KEY));
        s.extend(client_frame(0x00, &[euro[2], emoji[0], emoji[1]], KEY));
        s.extend(client_frame(0x80, &emoji[2..], KEY));
        assert_eq!(
            decode_all(&mut Decoder::new(), &s),
            (vec![Event::Ping(vec![]), text_event("€😀")], None)
        );
        // A code point left incomplete by the final fragment is refused.
        let mut s = client_frame(0x01, b"a", KEY);
        s.extend(client_frame(0x80, &emoji[..3], KEY));
        assert_eq!(error_of(&s), BAD_UTF8);
    }

    #[test]
    fn ping_gets_pong_with_same_payload() {
        let payload = b"\x00\x01binary\xffok";
        let (events, _) = decode_all(&mut Decoder::new(), &client_frame(0x89, payload, KEY));
        let Event::Ping(p) = &events[0] else {
            panic!("expected ping, got {events:?}")
        };
        assert_eq!(p, payload);
        let mut expected = vec![0x8a, payload.len() as u8];
        expected.extend_from_slice(payload);
        assert_eq!(encode_pong(p), expected);
        assert_eq!(encode_pong(&[0u8; 200]).len(), 2 + 125);
        assert_eq!(encode_ping(&[0u8; 200]).len(), 2 + 125);
    }

    #[test]
    fn close_handshake() {
        // Empty close.
        let (events, _) = decode_all(&mut Decoder::new(), &client_frame(0x88, b"", KEY));
        assert_eq!(events, vec![Event::Close(None)]);
        assert_eq!(encode_close_reply(None), [0x88, 0x00]);

        // Code and reason.
        let mut payload = 1000u16.to_be_bytes().to_vec();
        payload.extend_from_slice("bye 👋".as_bytes());
        let mut dec = Decoder::new();
        let mut stream = client_frame(0x88, &payload, KEY);
        stream.extend(text(b"ignored after close"));
        stream.extend_from_slice(&[0xff; 32]);
        let (events, err) = decode_all(&mut dec, &stream);
        assert_eq!(err, None);
        let frame = CloseFrame {
            code: CloseCode::NORMAL,
            reason: "bye 👋".to_string(),
        };
        assert_eq!(events, vec![Event::Close(Some(frame.clone()))]);
        assert_eq!(encode_close_reply(Some(&frame)), [0x88, 0x02, 0x03, 0xe8]);
        // Later input stays ignored.
        assert_eq!(decode_all(&mut dec, &text(b"x")), (vec![], None));

        // Application code received (3000-4999) and echoed.
        let (events, _) = decode_all(
            &mut Decoder::new(),
            &client_frame(0x88, &4999u16.to_be_bytes(), KEY),
        );
        assert_eq!(
            events,
            vec![Event::Close(Some(CloseFrame {
                code: CloseCode::new(4999).unwrap(),
                reason: String::new()
            }))]
        );

        // Malformed close frames.
        assert_eq!(error_of(&client_frame(0x88, &[0x03], KEY)), BAD_CLOSE);
        for code in [0u16, 999, 1004, 1005, 1006, 1015, 1016, 2999, 5000, 65535] {
            assert_eq!(
                error_of(&client_frame(0x88, &code.to_be_bytes(), KEY)),
                BAD_CLOSE,
                "{code}"
            );
        }
        let mut bad_reason = 1000u16.to_be_bytes().to_vec();
        bad_reason.push(0xff);
        assert_eq!(error_of(&client_frame(0x88, &bad_reason, KEY)), BAD_UTF8);
    }

    #[test]
    fn server_close_frames() {
        assert_eq!(
            encode_close(CloseCode::UNAUTHORIZED, "unauthorized"),
            [&[0x88, 14, 0x11, 0x31][..], b"unauthorized"].concat()
        );
        assert_eq!(CloseCode::UNAUTHORIZED.get(), 4401);
        assert_eq!(TOO_BIG.close_frame()[2..4], 1009u16.to_be_bytes());
        // A long reason is cut at a character boundary to fit 125 bytes.
        let long = "é".repeat(100); // 200 bytes
        let frame = encode_close(CloseCode::GOING_AWAY, &long);
        assert_eq!(frame[1] as usize, frame.len() - 2);
        assert!(frame.len() - 2 <= 125);
        let reason = std::str::from_utf8(&frame[4..]).unwrap();
        assert_eq!(reason.len(), 122);
        // A server close frame is understood by the decoder once masked.
        let (events, _) = decode_all(&mut Decoder::new(), &client_frame(0x88, &frame[2..], KEY));
        assert!(matches!(&events[0], Event::Close(Some(f)) if f.code == CloseCode::GOING_AWAY));
    }

    #[test]
    fn close_code_validity() {
        for ok in [
            1000u16, 1001, 1002, 1003, 1007, 1008, 1009, 1010, 1011, 1012, 1013, 1014, 3000, 4401,
            4999,
        ] {
            assert_eq!(CloseCode::new(ok).map(CloseCode::get), Some(ok));
        }
        for bad in [0u16, 999, 1004, 1005, 1006, 1015, 2000, 2999, 5000] {
            assert_eq!(CloseCode::new(bad), None, "{bad}");
        }
        for c in [
            CloseCode::NORMAL,
            CloseCode::GOING_AWAY,
            CloseCode::PROTOCOL_ERROR,
            CloseCode::UNSUPPORTED_DATA,
            CloseCode::INVALID_PAYLOAD,
            CloseCode::POLICY_VIOLATION,
            CloseCode::MESSAGE_TOO_BIG,
            CloseCode::INTERNAL_ERROR,
            CloseCode::TRY_AGAIN_LATER,
            CloseCode::UNAUTHORIZED,
        ] {
            assert_eq!(CloseCode::new(c.get()), Some(c));
        }
    }

    #[test]
    fn errors_are_sticky() {
        let mut dec = Decoder::new();
        let (_, err) = decode_all(&mut dec, &[0x81, 0x05]);
        assert_eq!(err, Some(UNMASKED));
        let (events, err) = decode_all(&mut dec, &text(b"fine"));
        assert_eq!((events, err), (vec![], Some(UNMASKED)));
        // Events completed before the error in the same read are delivered first.
        let mut s = text(b"first");
        s.extend_from_slice(&[0x81, 0x01, b'x']);
        let (events, err) = decode_all(&mut Decoder::new(), &s);
        assert_eq!(events, vec![text_event("first")]);
        assert_eq!(err, Some(UNMASKED));
    }

    /// xorshift64*: deterministic, no dependency.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n.max(1) as u64) as usize
        }
        fn bytes(&mut self, n: usize) -> Vec<u8> {
            (0..n).map(|_| self.next() as u8).collect()
        }
    }

    /// A plausible client byte stream: valid and nearly valid frames.
    fn plausible_stream(rng: &mut Rng) -> Vec<u8> {
        let mut out = Vec::new();
        for _ in 0..rng.below(6) + 1 {
            let first = match rng.below(8) {
                0 => 0x01,
                1 => 0x00,
                2 => 0x80,
                3 => 0x89,
                4 => 0x8a,
                5 => 0x88,
                6 => rng.next() as u8,
                _ => 0x81,
            };
            let len = match rng.below(6) {
                0 => 0,
                1 => 125,
                2 => 126,
                3 => rng.below(300),
                4 => rng.below(2000),
                _ => rng.below(20),
            };
            let payload = if rng.below(2) == 0 {
                rng.bytes(len)
            } else {
                "aé€😀".repeat(len / 10 + 1).into_bytes()[..len.min(10 * (len / 10 + 1))].to_vec()
            };
            let mask = [rng.next() as u8, 1, 2, 3];
            out.extend(client_frame(first, &payload, mask));
        }
        // Mutations: flip bits, truncate, or forge a huge length.
        match rng.below(5) {
            0 if !out.is_empty() => {
                for _ in 0..rng.below(4) + 1 {
                    let i = rng.below(out.len());
                    out[i] ^= 1 << rng.below(8);
                }
            }
            1 => {
                let cut = rng.below(out.len() + 1);
                out.truncate(cut);
            }
            2 => {
                let mut forged = vec![0x81, 0x80 | 127];
                forged.extend_from_slice(&(rng.next() >> rng.below(64)).to_be_bytes());
                let tail_len = rng.below(64);
                forged.extend_from_slice(&rng.bytes(tail_len));
                out.extend(forged);
            }
            _ => {}
        }
        out
    }

    #[test]
    fn random_and_truncated_input_never_panics_and_stays_bounded() {
        let mut rng = Rng(0x005e_ed0f_5be1_1001);
        for case in 0..20_000 {
            let input = match case % 3 {
                0 => {
                    let n = rng.below(64);
                    rng.bytes(n)
                }
                _ => plausible_stream(&mut rng),
            };
            let small_cap = case % 2 == 0;
            let cap = if small_cap { 512 } else { MAX_MESSAGE_BYTES };
            let mut dec = Decoder::with_max_message(cap);
            let mut fed = 0usize;
            let mut calls = 0usize;
            let mut rest = &input[..];
            while !rest.is_empty() {
                let take = (rng.below(40) + 1).min(rest.len());
                let (mut piece, tail) = rest.split_at(take);
                rest = tail;
                fed += take;
                loop {
                    calls += 1;
                    assert!(
                        calls <= 2 * input.len() + 16,
                        "decoder does not make progress"
                    );
                    let result = dec.decode(&mut piece);
                    // Memory never exceeds the cap, nor what has actually arrived.
                    assert!(dec.message.capacity() <= cap);
                    assert!(dec.message.capacity() <= 2 * fed + 16);
                    assert!(dec.control.capacity() <= MAX_CONTROL_PAYLOAD);
                    match result {
                        Ok(Some(Event::Text(t))) => assert!(t.len() <= cap),
                        Ok(Some(Event::Ping(p) | Event::Pong(p))) => {
                            assert!(p.len() <= MAX_CONTROL_PAYLOAD)
                        }
                        Ok(Some(Event::Close(_))) => {}
                        Ok(None) => {
                            assert!(piece.is_empty());
                            break;
                        }
                        Err(e) => {
                            assert_eq!(dec.decode(&mut piece), Err(e));
                            break;
                        }
                    }
                }
            }
        }
    }
}
