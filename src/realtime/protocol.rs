//! Minimal Centrifugo v2 protobuf client-protocol codec.
//!
//! Centrifugo protobuf WebSocket frames contain one or more length-delimited
//! `Command` or `Reply` messages from the authoritative
//! `centrifugal/protocol/definitions/client.proto` schema. Polyester only needs
//! connect, subscribe (with stream recovery), token renewal, errors, pings,
//! and publications with their stream offsets.

use super::MAX_REALTIME_MESSAGE_BYTES;
use crate::errors::{Error, Result};

const WIRE_VARINT: u8 = 0;
const WIRE_FIXED64: u8 = 1;
const WIRE_LEN: u8 = 2;
const WIRE_FIXED32: u8 = 5;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Incoming {
    Reply {
        id: u32,
        error: Option<ProtoError>,
        /// A connect, subscribe or renewal result's token lifetime: `Some(ttl)`
        /// when the token expires and must be renewed within `ttl` seconds.
        expiry: Option<u32>,
        /// A subscribe result's stream position and recovery outcome.
        subscribed: Option<Subscribed>,
    },
    Publication(Publication),
    Ping,
    Unsubscribe {
        channel: String,
        code: u32,
        reason: String,
    },
}

/// One publication: its payload and its offset in the channel's stream, 0
/// when the channel keeps no stream position.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Publication {
    pub data: Vec<u8>,
    pub offset: u64,
}

/// A channel's stream position: the epoch names one run of the stream, and
/// the offset counts publications within it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct StreamPosition {
    pub epoch: String,
    pub offset: u64,
}

/// What a `SubscribeResult` says about the channel's stream.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Subscribed {
    /// The stream's epoch and offset, or `None` when the channel keeps no
    /// stream position (no epoch).
    pub position: Option<StreamPosition>,
    /// Every publication missed since the position the subscribe asked to
    /// recover from was returned, in `publications`.
    pub recovered: bool,
    pub publications: Vec<Publication>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ProtoError {
    pub code: u32,
    pub message: String,
    pub temporary: bool,
}

pub(super) fn connect_command(id: u32, token: Option<&str>) -> Vec<u8> {
    let mut request = Vec::new();
    if let Some(token) = token {
        put_string(&mut request, 1, token);
    }
    command(id, 4, &request)
}

/// `Command.subscribe = 5`: `SubscribeRequest { channel = 1, token = 2,
/// recover = 3, epoch = 6, offset = 7 }`. With `recover`, the server returns
/// the publications after that position, when it still has all of them.
pub(super) fn subscribe_command(
    id: u32,
    channel: &str,
    token: Option<&str>,
    recover: Option<&StreamPosition>,
) -> Vec<u8> {
    let mut request = Vec::new();
    put_string(&mut request, 1, channel);
    if let Some(token) = token {
        put_string(&mut request, 2, token);
    }
    if let Some(position) = recover {
        put_varint_field(&mut request, 3, 1);
        put_string(&mut request, 6, &position.epoch);
        put_varint_field(&mut request, 7, position.offset);
    }
    command(id, 5, &request)
}

/// Renews the connection token: `Command.refresh = 14`,
/// `RefreshRequest { token = 1 }`.
pub(super) fn refresh_command(id: u32, token: &str) -> Vec<u8> {
    let mut request = Vec::new();
    put_string(&mut request, 1, token);
    command(id, 14, &request)
}

/// Renews a subscription token: `Command.sub_refresh = 15`,
/// `SubRefreshRequest { channel = 1, token = 2 }`.
pub(super) fn sub_refresh_command(id: u32, channel: &str, token: &str) -> Vec<u8> {
    let mut request = Vec::new();
    put_string(&mut request, 1, channel);
    put_string(&mut request, 2, token);
    command(id, 15, &request)
}

pub(super) fn pong_command() -> Vec<u8> {
    // A zero-length, length-delimited Command is the protobuf equivalent of
    // the JSON protocol's `{}` pong.
    vec![0]
}

fn command(id: u32, field: u32, request: &[u8]) -> Vec<u8> {
    let mut message = Vec::new();
    put_varint_field(&mut message, 1, u64::from(id));
    put_bytes(&mut message, field, request);
    length_delimit(&message)
}

pub(super) fn decode_replies(frame: &[u8]) -> Result<Vec<Incoming>> {
    if frame.len() > MAX_REALTIME_MESSAGE_BYTES {
        return Err(Error::realtime(format!(
            "centrifugo protobuf message exceeds {MAX_REALTIME_MESSAGE_BYTES} bytes"
        )));
    }
    let mut cursor = Cursor::new(frame);
    let mut out = Vec::new();
    while !cursor.is_empty() {
        let length = cursor.varint()?;
        if length > MAX_REALTIME_MESSAGE_BYTES as u64 {
            return Err(Error::realtime(format!(
                "centrifugo protobuf record exceeds {MAX_REALTIME_MESSAGE_BYTES} bytes"
            )));
        }
        let length = usize::try_from(length)
            .map_err(|_| Error::realtime("centrifugo protobuf length exceeds usize".to_owned()))?;
        let reply = cursor.take(length)?;
        decode_reply(reply, &mut out)?;
    }
    Ok(out)
}

fn decode_reply(bytes: &[u8], out: &mut Vec<Incoming>) -> Result<()> {
    if bytes.is_empty() {
        out.push(Incoming::Ping);
        return Ok(());
    }

    let mut cursor = Cursor::new(bytes);
    let mut id = 0_u32;
    let mut error = None;
    let mut expiry = None;
    let mut subscribed = None;
    let mut saw_payload = false;
    while !cursor.is_empty() {
        let (field, wire) = cursor.key()?;
        match (field, wire) {
            (1, WIRE_VARINT) => id = to_u32(cursor.varint()?, "reply id")?,
            (2, WIRE_LEN) => error = Some(decode_error(cursor.len_bytes()?)?),
            (4, WIRE_LEN) => {
                saw_payload = true;
                decode_push(cursor.len_bytes()?, out)?;
            }
            (6, WIRE_LEN) => {
                let result = cursor.len_bytes()?;
                expiry = decode_expiry(result, field)?;
                subscribed = Some(decode_subscribed(result)?);
            }
            (5 | 14 | 15, WIRE_LEN) => expiry = decode_expiry(cursor.len_bytes()?, field)?,
            _ => cursor.skip(wire)?,
        }
    }
    if id != 0 || error.is_some() || !saw_payload {
        out.push(Incoming::Reply {
            id,
            error,
            expiry,
            subscribed,
        });
    }
    Ok(())
}

/// The token lifetime of a reply result: `ConnectResult` (Reply field 5) and
/// `RefreshResult` (14) carry `expires = 3` and `ttl = 4`; `SubscribeResult`
/// (6) and `SubRefreshResult` (15) carry `expires = 1` and `ttl = 2`.
fn decode_expiry(bytes: &[u8], result_field: u32) -> Result<Option<u32>> {
    let (expires_field, ttl_field) = if matches!(result_field, 5 | 14) {
        (3, 4)
    } else {
        (1, 2)
    };
    let mut cursor = Cursor::new(bytes);
    let mut expires = false;
    let mut ttl = 0;
    while !cursor.is_empty() {
        let (field, wire) = cursor.key()?;
        match (field, wire) {
            (f, WIRE_VARINT) if f == expires_field => expires = cursor.varint()? != 0,
            (f, WIRE_VARINT) if f == ttl_field => ttl = to_u32(cursor.varint()?, "token ttl")?,
            _ => cursor.skip(wire)?,
        }
    }
    Ok(expires.then_some(ttl))
}

/// `SubscribeResult { epoch = 6, publications = 7, recovered = 8, offset = 9 }`.
fn decode_subscribed(bytes: &[u8]) -> Result<Subscribed> {
    let mut cursor = Cursor::new(bytes);
    let mut epoch = String::new();
    let mut offset = 0;
    let mut subscribed = Subscribed::default();
    while !cursor.is_empty() {
        let (field, wire) = cursor.key()?;
        match (field, wire) {
            (6, WIRE_LEN) => {
                epoch = String::from_utf8(cursor.len_bytes()?.to_vec())
                    .map_err(|e| Error::realtime(format!("centrifugo epoch utf-8: {e}")))?;
            }
            (7, WIRE_LEN) => subscribed
                .publications
                .extend(decode_publication(cursor.len_bytes()?)?),
            (8, WIRE_VARINT) => subscribed.recovered = cursor.varint()? != 0,
            (9, WIRE_VARINT) => offset = cursor.varint()?,
            _ => cursor.skip(wire)?,
        }
    }
    if !epoch.is_empty() {
        subscribed.position = Some(StreamPosition { epoch, offset });
    }
    Ok(subscribed)
}

fn decode_error(bytes: &[u8]) -> Result<ProtoError> {
    let mut cursor = Cursor::new(bytes);
    let mut error = ProtoError {
        code: 0,
        message: String::new(),
        temporary: false,
    };
    while !cursor.is_empty() {
        let (field, wire) = cursor.key()?;
        match (field, wire) {
            (1, WIRE_VARINT) => error.code = to_u32(cursor.varint()?, "error code")?,
            (2, WIRE_LEN) => {
                error.message = String::from_utf8(cursor.len_bytes()?.to_vec())
                    .map_err(|e| Error::realtime(format!("centrifugo error utf-8: {e}")))?;
            }
            (3, WIRE_VARINT) => error.temporary = cursor.varint()? != 0,
            _ => cursor.skip(wire)?,
        }
    }
    Ok(error)
}

fn decode_push(bytes: &[u8], out: &mut Vec<Incoming>) -> Result<()> {
    let mut cursor = Cursor::new(bytes);
    let mut channel = String::new();
    let mut unsubscribe = None;
    while !cursor.is_empty() {
        let (field, wire) = cursor.key()?;
        match (field, wire) {
            (2, WIRE_LEN) => channel = String::from_utf8_lossy(cursor.len_bytes()?).into_owned(),
            (4, WIRE_LEN) => {
                out.extend(decode_publication(cursor.len_bytes()?)?.map(Incoming::Publication))
            }
            (7, WIRE_LEN) => unsubscribe = Some(decode_unsubscribe(cursor.len_bytes()?)?),
            _ => cursor.skip(wire)?,
        }
    }
    if let Some((code, reason)) = unsubscribe {
        out.push(Incoming::Unsubscribe {
            channel,
            code,
            reason,
        });
    }
    Ok(())
}

/// `Unsubscribe { code = 2, reason = 3 }`.
fn decode_unsubscribe(bytes: &[u8]) -> Result<(u32, String)> {
    let mut cursor = Cursor::new(bytes);
    let mut code = 0;
    let mut reason = String::new();
    while !cursor.is_empty() {
        let (field, wire) = cursor.key()?;
        match (field, wire) {
            (2, WIRE_VARINT) => {
                code = u32::try_from(cursor.varint()?).map_err(|_| {
                    Error::realtime("centrifugo unsubscribe code exceeds u32".to_owned())
                })?;
            }
            (3, WIRE_LEN) => reason = String::from_utf8_lossy(cursor.len_bytes()?).into_owned(),
            _ => cursor.skip(wire)?,
        }
    }
    Ok((code, reason))
}

/// `Publication { data = 4, offset = 6 }`; `None` without a payload.
fn decode_publication(bytes: &[u8]) -> Result<Option<Publication>> {
    let mut cursor = Cursor::new(bytes);
    let mut data = None;
    let mut offset = 0;
    while !cursor.is_empty() {
        let (field, wire) = cursor.key()?;
        match (field, wire) {
            (4, WIRE_LEN) => data = Some(cursor.len_bytes()?.to_vec()),
            (6, WIRE_VARINT) => offset = cursor.varint()?,
            _ => cursor.skip(wire)?,
        }
    }
    Ok(data.map(|data| Publication { data, offset }))
}

fn length_delimit(message: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(message.len() + 5);
    put_varint(&mut out, message.len() as u64);
    out.extend_from_slice(message);
    out
}

fn put_key(out: &mut Vec<u8>, field: u32, wire: u8) {
    put_varint(out, u64::from((field << 3) | u32::from(wire)));
}

fn put_varint_field(out: &mut Vec<u8>, field: u32, value: u64) {
    put_key(out, field, WIRE_VARINT);
    put_varint(out, value);
}

fn put_string(out: &mut Vec<u8>, field: u32, value: &str) {
    put_bytes(out, field, value.as_bytes());
}

fn put_bytes(out: &mut Vec<u8>, field: u32, value: &[u8]) {
    put_key(out, field, WIRE_LEN);
    put_varint(out, value.len() as u64);
    out.extend_from_slice(value);
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn to_u32(value: u64, label: &str) -> Result<u32> {
    u32::try_from(value).map_err(|_| Error::realtime(format!("centrifugo {label} exceeds uint32")))
}

struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn is_empty(&self) -> bool {
        self.offset == self.bytes.len()
    }

    fn key(&mut self) -> Result<(u32, u8)> {
        let key = self.varint()?;
        let field = u32::try_from(key >> 3)
            .map_err(|_| Error::realtime("centrifugo protobuf field overflow".to_owned()))?;
        if field == 0 {
            return Err(Error::realtime(
                "centrifugo protobuf field number is zero".to_owned(),
            ));
        }
        Ok((field, (key & 0x07) as u8))
    }

    fn varint(&mut self) -> Result<u64> {
        let mut value = 0_u64;
        for shift in (0..70).step_by(7) {
            let byte = *self
                .bytes
                .get(self.offset)
                .ok_or_else(|| Error::realtime("truncated centrifugo protobuf".to_owned()))?;
            self.offset += 1;
            if shift == 63 && byte > 1 {
                return Err(Error::realtime(
                    "centrifugo protobuf varint overflow".to_owned(),
                ));
            }
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(Error::realtime(
            "centrifugo protobuf varint overflow".to_owned(),
        ))
    }

    fn len_bytes(&mut self) -> Result<&'a [u8]> {
        let length = self.varint()?;
        if length > MAX_REALTIME_MESSAGE_BYTES as u64 {
            return Err(Error::realtime(format!(
                "centrifugo protobuf field exceeds {MAX_REALTIME_MESSAGE_BYTES} bytes"
            )));
        }
        let length = usize::try_from(length)
            .map_err(|_| Error::realtime("centrifugo protobuf length exceeds usize".to_owned()))?;
        self.take(length)
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        let end = self
            .offset
            .checked_add(length)
            .filter(|end| *end <= self.bytes.len())
            .ok_or_else(|| Error::realtime("truncated centrifugo protobuf".to_owned()))?;
        let value = &self.bytes[self.offset..end];
        self.offset = end;
        Ok(value)
    }

    fn skip(&mut self, wire: u8) -> Result<()> {
        match wire {
            WIRE_VARINT => {
                self.varint()?;
            }
            WIRE_FIXED64 => {
                self.take(8)?;
            }
            WIRE_LEN => {
                self.len_bytes()?;
            }
            WIRE_FIXED32 => {
                self.take(4)?;
            }
            _ => {
                return Err(Error::realtime(format!(
                    "unsupported centrifugo protobuf wire type {wire}"
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_length_delimited_protobuf() {
        assert_eq!(connect_command(1, None), vec![4, 8, 1, 34, 0]);
        assert_eq!(
            subscribe_command(2, "x", None, None),
            vec![7, 8, 2, 42, 3, 10, 1, b'x']
        );
        assert_eq!(pong_command(), vec![0]);
    }

    #[test]
    fn subscribe_asks_to_recover_from_a_stream_position() {
        // Command{id:2, subscribe:{channel:"x", token:"t", recover:true, epoch:"e", offset:300}}
        let position = StreamPosition {
            epoch: "e".to_owned(),
            offset: 300,
        };
        assert_eq!(
            subscribe_command(2, "x", Some("t"), Some(&position)),
            vec![
                18, 8, 2, 42, 14, 10, 1, b'x', 18, 1, b't', 24, 1, 50, 1, b'e', 56, 0xac, 0x02
            ]
        );
        // Offset 0 is still sent: the stream was empty at that epoch.
        let empty = StreamPosition {
            epoch: "e".to_owned(),
            offset: 0,
        };
        assert_eq!(
            subscribe_command(2, "x", None, Some(&empty)),
            vec![14, 8, 2, 42, 10, 10, 1, b'x', 24, 1, 50, 1, b'e', 56, 0]
        );
    }

    #[test]
    fn decodes_subscribe_result_position_and_recovered_publications() {
        // Reply{id:2, subscribe:{recoverable:true, epoch:"e", publications:[
        //   {data:"a", offset:4}, {data:"b", offset:5}], recovered:true, offset:5}}
        let frame = [
            27, 8, 2, 50, 23, 24, 1, 50, 1, b'e', 58, 5, 34, 1, b'a', 48, 4, 58, 5, 34, 1, b'b',
            48, 5, 64, 1, 72, 5,
        ];
        assert_eq!(
            decode_replies(&frame).unwrap(),
            vec![Incoming::Reply {
                id: 2,
                error: None,
                expiry: None,
                subscribed: Some(Subscribed {
                    position: Some(StreamPosition {
                        epoch: "e".to_owned(),
                        offset: 5,
                    }),
                    recovered: true,
                    publications: vec![
                        Publication {
                            data: b"a".to_vec(),
                            offset: 4,
                        },
                        Publication {
                            data: b"b".to_vec(),
                            offset: 5,
                        },
                    ],
                }),
            }]
        );
        // A channel without history answers no epoch: no position to keep.
        assert_eq!(
            decode_replies(&[4, 8, 2, 50, 0]).unwrap(),
            vec![Incoming::Reply {
                id: 2,
                error: None,
                expiry: None,
                subscribed: Some(Subscribed::default()),
            }]
        );
    }

    #[test]
    fn decodes_ack_error_ping_and_publication_batch() {
        // Reply{id:1}, Reply{}, Reply{push:Push{pub:Publication{data:"abc"}}},
        // Reply{push:Push{pub:Publication{data:"d", offset:7}}}
        let frame = [
            2, 8, 1, // ack
            0, // ping
            9, 34, 7, 34, 5, 34, 3, 97, 98, 99, // publication
            9, 34, 7, 34, 5, 34, 1, b'd', 48, 7, // publication with an offset
        ];
        assert_eq!(
            decode_replies(&frame).unwrap(),
            vec![
                Incoming::Reply {
                    id: 1,
                    error: None,
                    expiry: None,
                    subscribed: None,
                },
                Incoming::Ping,
                Incoming::Publication(Publication {
                    data: b"abc".to_vec(),
                    offset: 0,
                }),
                Incoming::Publication(Publication {
                    data: b"d".to_vec(),
                    offset: 7,
                }),
            ]
        );

        // Reply{id:2,error:{code:103,message:"denied",temporary:true}}
        let error = [
            16, 8, 2, 18, 12, 8, 103, 18, 6, 100, 101, 110, 105, 101, 100, 24, 1,
        ];
        assert_eq!(
            decode_replies(&error).unwrap(),
            vec![Incoming::Reply {
                id: 2,
                error: Some(ProtoError {
                    code: 103,
                    message: "denied".to_owned(),
                    temporary: true,
                }),
                expiry: None,
                subscribed: None,
            }]
        );
    }

    #[test]
    fn encodes_renewals_and_decodes_result_expiry() {
        // Command{id:3, refresh:{token:"t"}}, Command{id:4, sub_refresh:{channel:"c", token:"t"}}
        assert_eq!(refresh_command(3, "t"), vec![7, 8, 3, 114, 3, 10, 1, b't']);
        assert_eq!(
            sub_refresh_command(4, "c", "t"),
            vec![10, 8, 4, 122, 6, 10, 1, b'c', 18, 1, b't']
        );
        // Reply{id:1, connect:{expires:true, ttl:60}}, Reply{id:2, subscribe:{expires:true, ttl:30}},
        // Reply{id:3, refresh:{}}, Reply{id:4, sub_refresh:{expires:true, ttl:0}}
        let frame = [
            8, 8, 1, 42, 4, 24, 1, 32, 60, // connect
            8, 8, 2, 50, 4, 8, 1, 16, 30, // subscribe
            4, 8, 3, 114, 0, // refresh without expiry
            6, 8, 4, 122, 2, 8, 1, // sub_refresh expiring now
        ];
        let expiries: Vec<_> = decode_replies(&frame)
            .unwrap()
            .into_iter()
            .map(|incoming| match incoming {
                Incoming::Reply { id, expiry, .. } => (id, expiry),
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(
            expiries,
            vec![(1, Some(60)), (2, Some(30)), (3, None), (4, Some(0))]
        );
    }

    #[test]
    fn rejects_declared_record_above_message_limit_without_allocating() {
        let mut frame = Vec::new();
        put_varint(&mut frame, MAX_REALTIME_MESSAGE_BYTES as u64 + 1);
        let err = decode_replies(&frame).expect_err("oversized record must fail closed");
        assert!(err.to_string().contains("exceeds"), "{err}");
    }

    #[test]
    fn rejects_truncated_frames() {
        assert!(decode_replies(&[5, 8, 1]).is_err());
        assert!(decode_replies(&[0x80]).is_err());
    }
}
