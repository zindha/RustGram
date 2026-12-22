//! Telegram secret-chat TL objects are separate from the public API schema.
use super::secret_chats::{History, SecretMessage};
use std::io::Read;

const WRAPPER: u32 = 0x1be31789;
const TEXT: u32 = 0x91cc4674;
const SERVICE: u32 = 0x73164160;
const NOTIFY: u32 = 0xf3048883;
const DELETE_MESSAGES: u32 = 0x65614304;
const FLUSH_HISTORY: u32 = 0x6719e45c;
const VECTOR: u32 = 0x1cb5c415;
const LAYER: i32 = 73;
const REQUEST: u32 = 0xf3c9611b;
const ACCEPT: u32 = 0x6fe1735b;
const COMMIT: u32 = 0xec2e0b9b;
const ABORT: u32 = 0xdd05ec6b;
const NOOP: u32 = 0xa82fdd63;
const SET_TTL: u32 = 0xa1733aec;
const RESEND: u32 = 0x511110b0;

/// Telegram uses inclusive wire sequence numbers, two apart for each sender.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Resend {
    pub start: i32,
    pub end: i32,
}

impl Resend {
    fn checked(start: i32, end: i32, next: i32) -> Result<Self, String> {
        if start < 0 || start > end || end >= next || start % 2 != next % 2 || end % 2 != next % 2 {
            return Err("Invalid secret resend range".into());
        }
        Ok(Self { start, end })
    }
}

/// Request the gap before the first queued message, excluding that message.
pub(super) fn encode_resend(
    id: i64,
    received: i32,
    sent: i32,
    queued: i32,
) -> Result<Vec<u8>, String> {
    let end = queued.checked_sub(2).ok_or("Invalid secret resend range")?;
    let range = Resend::checked(received, end, queued)?;
    let mut out = header(received, sent)?;
    out.extend(SERVICE.to_le_bytes());
    out.extend(id.to_le_bytes());
    out.extend(RESEND.to_le_bytes());
    out.extend(range.start.to_le_bytes());
    out.extend(range.end.to_le_bytes());
    Ok(out)
}
pub(super) const MAX_TTL: i32 = 365 * 86400;

pub(super) fn encode_timer(id: i64, ack: i32, seq: i32, ttl: i32) -> Result<Vec<u8>, String> {
    if !(0..=MAX_TTL).contains(&ttl) {
        return Err("Invalid secret message timer".into());
    }
    let mut out = header(ack, seq)?;
    out.extend(SERVICE.to_le_bytes());
    out.extend(id.to_le_bytes());
    out.extend(SET_TTL.to_le_bytes());
    out.extend(ttl.to_le_bytes());
    Ok(out)
}

#[derive(PartialEq, Eq)]
pub(super) enum KeyAction {
    Request(i64, Vec<u8>),
    Accept(i64, Vec<u8>, i64),
    Commit(i64, i64),
    Abort(i64),
    Noop,
}

fn put_bytes(out: &mut Vec<u8>, value: &[u8]) {
    if value.len() < 254 {
        out.push(value.len() as u8);
    } else {
        out.push(254);
        out.extend(&value.len().to_le_bytes()[..3]);
    }
    out.extend(value);
    out.resize(out.len().next_multiple_of(4), 0);
}

pub(super) fn encode_key(
    id: i64,
    ack: i32,
    seq: i32,
    action: &KeyAction,
) -> Result<Vec<u8>, String> {
    use KeyAction::*;
    let mut out = header(ack, seq)?;
    out.extend(SERVICE.to_le_bytes());
    out.extend(id.to_le_bytes());
    let tag = match action {
        Request(..) => REQUEST,
        Accept(..) => ACCEPT,
        Commit(..) => COMMIT,
        Abort(_) => ABORT,
        Noop => NOOP,
    };
    out.extend(tag.to_le_bytes());
    match action {
        Request(x, _) | Accept(x, ..) | Commit(x, _) | Abort(x) => out.extend(x.to_le_bytes()),
        Noop => (),
    }
    if let Request(_, g) | Accept(_, g, _) = action {
        if !(1..=256).contains(&g.len()) {
            return Err("Invalid public value length".into());
        }
        put_bytes(&mut out, g);
    }
    if let Accept(_, _, fp) | Commit(_, fp) = action {
        out.extend(fp.to_le_bytes());
    }
    Ok(out)
}

fn key_action(tag: u32, mut input: &[u8]) -> Result<KeyAction, String> {
    let mut long = || take(&mut input).map(i64::from_le_bytes);
    let action = match tag {
        REQUEST | ACCEPT => {
            let x = long()?;
            // TL bytes occupy at most 260 bytes here, plus the accept fingerprint.
            if input.len() > 260 + if tag == ACCEPT { 8 } else { 0 } {
                return Err("Oversized key action".into());
            }
            let extended = input.first() == Some(&254);
            let public = bytes(&mut input)?;
            if !(1..=256).contains(&public.len()) || extended != (public.len() >= 254) {
                return Err("Invalid public value length".into());
            }
            if tag == REQUEST {
                KeyAction::Request(x, public)
            } else {
                KeyAction::Accept(x, public, i64::from_le_bytes(take(&mut input)?))
            }
        }
        COMMIT => KeyAction::Commit(long()?, long()?),
        ABORT => KeyAction::Abort(long()?),
        NOOP => KeyAction::Noop,
        _ => return Err("Unknown key action".into()),
    };
    if !input.is_empty() {
        return Err("Unexpected key action data".into());
    }
    Ok(action)
}

fn bytes(input: &mut &[u8]) -> Result<Vec<u8>, String> {
    let first = take::<1>(input)?[0];
    let (header, len) = match first {
        255 => return Err("Invalid TL length".into()),
        254 => {
            let [a, b, c] = take(input)?;
            (4, u32::from_le_bytes([a, b, c, 0]) as usize)
        }
        n => (1, n as usize),
    };
    let padded = (len + header).next_multiple_of(4) - header;
    let field = input.get(..padded).ok_or("Truncated TL bytes")?;
    *input = &input[padded..];
    Ok(field[..len].to_vec())
}

fn take<const N: usize>(input: &mut &[u8]) -> Result<[u8; N], String> {
    let mut buf = [0; N];
    input
        .read_exact(&mut buf)
        .map_err(|_| "Truncated secret message")?;
    Ok(buf)
}

fn int(input: &mut &[u8]) -> Result<i32, String> {
    Ok(i32::from_le_bytes(take(input)?))
}

fn header(ack: i32, seq: i32) -> Result<Vec<u8>, String> {
    let mut out = WRAPPER.to_le_bytes().to_vec();
    out.push(15);
    let mut random = [0; 15];
    getrandom::fill(&mut random).map_err(|_| "Missing system entropy")?;
    out.extend(random);
    for n in [LAYER, ack, seq] {
        out.extend(n.to_le_bytes());
    }
    Ok(out)
}

pub(super) fn encode(id: i64, ack: i32, seq: i32, text: Option<&str>) -> Result<Vec<u8>, String> {
    encode_with_ttl(id, ack, seq, text, 0)
}

pub(super) fn encode_with_ttl(
    id: i64,
    ack: i32,
    seq: i32,
    text: Option<&str>,
    ttl: i32,
) -> Result<Vec<u8>, String> {
    if !(0..=MAX_TTL).contains(&ttl) {
        return Err("Invalid secret message timer".into());
    }
    let mut out = header(ack, seq)?;
    if let Some(text) = text {
        if text.is_empty() || text.chars().count() > 4096 {
            return Err("Invalid secret message length".into());
        }
        out.extend(TEXT.to_le_bytes());
        out.extend(0i32.to_le_bytes()); // flags
        out.extend(id.to_le_bytes());
        out.extend(ttl.to_le_bytes());
        put_bytes(&mut out, text.as_bytes());
    } else {
        out.extend(SERVICE.to_le_bytes());
        out.extend(id.to_le_bytes());
        out.extend(NOTIFY.to_le_bytes());
        out.extend(LAYER.to_le_bytes());
    }
    Ok(out)
}

pub(super) fn decode(
    mut input: &[u8],
    received: i32,
    sent: i32,
    last_ack: i32,
) -> Result<(i32, History, Option<KeyAction>), String> {
    if u32::from_le_bytes(take(&mut input)?) != WRAPPER
        || bytes(&mut input)?.len() < 15
        || int(&mut input)? < 73
    {
        return Err("Unsupported secret layer".into());
    }
    let ack = int(&mut input)?;
    if ack < last_ack || ack > sent || ack % 2 != sent % 2 || int(&mut input)? != received {
        return Err("Unexpected secret sequence".into());
    }
    let kind = u32::from_le_bytes(take(&mut input)?);
    if kind == TEXT
        && int(&mut input)? & !((1 << 5) | (1 << 7) | (1 << 9) | (1 << 11) | (1 << 17)) != 0
    {
        return Err("Unsupported secret message flags".into());
    }
    let id = i64::from_le_bytes(take(&mut input)?);
    let change = match kind {
        TEXT => {
            let ttl = int(&mut input)?;
            let value = bytes(&mut input)?;
            if !(0..=MAX_TTL).contains(&ttl) {
                return Err("Invalid secret message timer".into());
            }
            History::Append(SecretMessage::new(
                id,
                false,
                String::from_utf8(value).map_err(|_| "Invalid secret text")?,
                ttl,
                0,
            ))
        }
        SERVICE => match u32::from_le_bytes(take(&mut input)?) {
            RESEND => {
                let start = int(&mut input)?;
                let end = int(&mut input)?;
                if !input.is_empty() {
                    return Err("Unexpected secret resend data".into());
                }
                History::Resend(Resend::checked(start, end, sent)?)
            }
            SET_TTL => {
                let ttl = int(&mut input)?;
                if !input.is_empty() || !(0..=MAX_TTL).contains(&ttl) {
                    return Err("Invalid secret message timer".into());
                }
                History::Timer(ttl)
            }
            tag @ (REQUEST | ACCEPT | COMMIT | ABORT | NOOP) => {
                return Ok((ack, History::Unchanged, Some(key_action(tag, input)?)))
            }
            FLUSH_HISTORY if input.is_empty() => History::Clear,
            FLUSH_HISTORY => return Err("Unexpected clear-history data".into()),
            DELETE_MESSAGES => {
                let tag = u32::from_le_bytes(take(&mut input)?);
                let count =
                    usize::try_from(int(&mut input)?).map_err(|_| "Invalid delete count")?;
                // The authenticated envelope bounds allocation. Never trust the vector count alone.
                if tag != VECTOR || count.checked_mul(8) != Some(input.len()) {
                    return Err("Invalid delete vector".into());
                }
                let mut ids = std::collections::HashSet::with_capacity(count);
                for _ in 0..count {
                    ids.insert(i64::from_le_bytes(take(&mut input)?));
                }
                History::Delete(ids)
            }
            _ => History::Unchanged,
        },
        _ => return Err("Unsupported secret message".into()),
    };
    Ok((ack, change, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn truncated_resend_is_rejected() {
        let mut data = encode(42, 0, 1, None).unwrap();
        let n = data.len();
        data[n - 8..n - 4].copy_from_slice(&0x511110b0u32.to_le_bytes());
        assert!(decode(&data, 1, 4, 0).is_err());
    }

    #[test]
    fn resend_checks_both_sequence_parities_and_inclusive_bounds() {
        for parity in [0i32, 1] {
            let seq = 1 - parity;
            let sent = parity + 6;
            let packet = |start: i32, end: i32| {
                let mut data = encode(42, parity, seq, None).unwrap();
                data.truncate(data.len() - 8);
                data.extend(0x511110b0u32.to_le_bytes());
                data.extend(start.to_le_bytes());
                data.extend(end.to_le_bytes());
                data
            };
            for (start, end) in [
                (parity - 2, parity),
                (parity + 2, parity),
                (parity, sent),
                (parity + 1, parity + 2),
                (parity, parity + 1),
                (parity, i32::MAX),
            ] {
                assert!(decode(&packet(start, end), seq, sent, parity).is_err());
            }
            let mut extra = packet(parity, parity);
            extra.extend([0; 4]);
            assert!(decode(&extra, seq, sent, parity).is_err());
            for queued in [parity + 2, parity + 4] {
                let data = encode_resend(42, parity, seq, queued).unwrap();
                assert_eq!(
                    &data[data.len() - 12..],
                    &packet(parity, queued - 2)[data.len() - 12..]
                );
                assert!(matches!(decode(&data,seq,sent,parity).unwrap(),
                    (ack,History::Resend(Resend{start,end}),None) if ack==parity && start==parity && end==queued-2));
            }
            for queued in [i32::MIN, parity, parity + 1, parity + 3] {
                assert!(encode_resend(42, parity, seq, queued).is_err());
            }
        }
    }
    #[test]
    fn timed_text_is_delivered_to_the_memory_history() {
        let mut data = encode(42, 0, 1, Some("temporary")).unwrap();
        data[48..52].copy_from_slice(&10i32.to_le_bytes());
        assert!(matches!(decode(&data,1,0,0).unwrap().1,History::Append(m) if m.ttl==10));
        let text = encode_with_ttl(45, 0, 1, Some("message"), 60).unwrap();
        assert!(matches!(decode(&text,1,0,0).unwrap().1,History::Append(m) if m.ttl==60));
        let mut timer = encode_timer(43, 0, 1, 30).unwrap();
        assert!(matches!(
            decode(&timer, 1, 0, 0).unwrap().1,
            History::Timer(30)
        ));
        timer.extend([0; 4]);
        assert!(decode(&timer, 1, 0, 0).is_err());
        data[48..52].copy_from_slice(&(-1i32).to_le_bytes());
        assert!(decode(&data, 1, 0, 0).is_err());
    }
    #[test]
    fn malformed_key_actions_are_rejected() {
        for tag in [
            0xf3c9611b_u32,
            0x6fe1735b,
            0xec2e0b9b,
            0xdd05ec6b,
            0xa82fdd63,
        ] {
            let mut data = encode(42, 0, 1, None).unwrap();
            let n = data.len();
            data[n - 8..n - 4].copy_from_slice(&tag.to_le_bytes());
            assert!(decode(&data, 1, 0, 0).is_err());
        }
    }
    #[test]
    fn malformed_history_actions_are_rejected() {
        for words in [
            vec![0x6719e45c_u32, 1],
            vec![0x65614304, 0, 0],
            vec![0x65614304, 0x1cb5c415, u32::MAX],
            vec![0x65614304, 0x1cb5c415, 1, 5],
            vec![0x65614304, 0x1cb5c415, 0, 5, 0],
        ] {
            let mut data = encode(42, 0, 1, None).unwrap();
            data.truncate(data.len() - 8);
            data.extend(words.into_iter().flat_map(u32::to_le_bytes));
            assert!(decode(&data, 1, 0, 0).is_err());
        }
    }
    #[test]
    fn text_and_layer_sequences() {
        for text in [None, Some("hello"), Some(&"λ".repeat(127)[..])] {
            let data = encode(42, 0, 1, text).unwrap();
            let (ack, change, action) = decode(&data, 1, 0, 0).unwrap();
            assert!(action.is_none());
            assert_eq!(ack, 0);
            match (change, text) {
                (History::Append(m), Some(value)) => {
                    assert_eq!(m.random_id, 42);
                    assert_eq!(m.text, value);
                    assert!(!m.outgoing);
                }
                (History::Unchanged, None) => (),
                _ => panic!("unexpected history action"),
            }
            assert!(decode(&data, 3, 0, 0).is_err());
            assert!(decode(&data[..30], 1, 0, 0).is_err());
        }
    }
}
