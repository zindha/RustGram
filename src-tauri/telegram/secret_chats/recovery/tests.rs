use super::*;
use crate::telegram::secret_chats::{Exchange, SecretMessage};

fn session() -> Session {
    Session::new(7, 2, 0, Exchange::Requested(vec![]))
}

#[test]
fn local_delete_replaces_unacknowledged_text_and_clear_keeps_sequence_slots() {
    let mut sender = session();
    let mut peer = session();
    peer.info.originator = true;
    peer.sent = 1;
    peer.ack = 1;
    peer.received = 0;
    for s in [&mut sender, &mut peer] {
        s.exchange = Exchange::Ready(zeroize::Zeroizing::new((0..=255u8).collect()));
    }
    for seq in [0, 2] {
        let id = i64::from(seq) + 100;
        sender.record(SecretMessage::new(id, true, "remove".into(), 0, 1));
        let replacement = sender.deletion_replacement(id, seq).unwrap();
        sender.remember(Envelope {
            file: Some(super::super::types::EncryptedFile {
                id: 1,
                access_hash: 2,
                dc_id: 3,
                size: 16,
                key_fingerprint: 4,
            }),
            replacement: Some(replacement),
            ..packet(seq)
        });
    }
    sender.apply_history(History::Delete([100].into()));
    assert_eq!(sender.retained.len(), 2);
    assert!(!sender.retained[1].service);
    assert!(sender.retained[1].file.is_some());
    sender.apply_history(History::Clear);
    assert!(sender.messages.is_empty());
    assert_eq!(sender.retained.len(), 2);
    for e in &sender.retained {
        assert!(e.file.is_none());
        assert!(e.service);
        assert!(
            matches!(peer.receive(&e.data).unwrap(),History::Delete(ids) if ids==[e.random_id].into())
        );
    }
}

#[test]
fn gaps_are_requested_once_and_drained_in_order() {
    let mut q = Waiting::default();
    q.insert(5, &[5], 50).unwrap();
    q.insert(9, &[9], 90).unwrap();
    assert_eq!(q.gap(1), Some(5));
    q.requested_until = 5;
    q.insert(3, &[3], 30).unwrap();
    q.insert(3, &[7], 70).unwrap();
    assert_eq!(q.gap(1), None);
    q.advance(3);
    assert_eq!(q.ready(3).unwrap().date, 30);
    q.advance(5);
    assert_eq!(q.ready(5).unwrap().data, [5]);
    q.advance(7);
    assert_eq!(q.gap(7), Some(9));
    q.advance(11);
    assert_eq!(q.gap(11), None);
}

#[test]
fn waiting_queue_bounds_and_restart_isolation() {
    let mut s = Session::new(7, 2, 0, Exchange::Requested(vec![1]));
    for i in 1..=128 {
        s.waiting.insert(2 * i + 1, &[1], 1).unwrap();
    }
    assert!(s.waiting.insert(259, &[2], 1).is_err());
    s.remember(packet(0));
    let restored = super::super::store::Record::from(&s).restore().unwrap();
    assert!(restored.retained.is_empty());
    assert!(restored.waiting.packets.is_empty());
}

fn packet(seq: i32) -> Envelope {
    Envelope {
        file: None,
        seq,
        random_id: i64::from(seq) + 100,
        service: false,
        replacement: None,
        data: seq.to_le_bytes().to_vec(),
    }
}

#[test]
fn retained_window_is_bounded_ordered_and_acknowledged_exclusively() {
    let mut s = session();
    for seq in (0..=256).step_by(2) {
        s.remember(packet(seq));
    }
    assert_eq!(s.retained.len(), 128);
    assert_eq!(s.retained.front().unwrap().seq, 2);
    assert!(!s.can_resend(Resend { start: 0, end: 4 }));
    s.ack = 4;
    s.apply_history(History::Unchanged);
    assert_eq!(s.retained.front().unwrap().seq, 4);
    assert!(s.can_resend(Resend { start: 0, end: 4 }));
    assert!(s.can_resend(Resend { start: 0, end: 2 }));
    assert!(!s.can_resend(Resend {
        start: 4,
        end: i32::MAX - 1
    }));
}

#[test]
fn deleted_and_expired_text_cannot_be_replayed() {
    let mut s = session();
    for seq in [0, 2, 4, 6] {
        s.remember(packet(seq));
    }
    s.remember(Envelope {
        service: true,
        ..packet(8)
    });
    s.apply_history(History::Delete([102].into_iter().collect()));
    assert!(!s.can_resend(Resend { start: 0, end: 4 }));
    let mut m = SecretMessage::new(104, true, "temporary".into(), 5, 1);
    m.deadline = Some(std::time::Instant::now());
    s.record(m);
    s.expire(std::time::Instant::now());
    assert!(!s.can_resend(Resend { start: 4, end: 4 }));
    s.apply_history(History::Clear);
    assert_eq!(s.retained.len(), 1);
    assert_eq!(s.retained[0].seq, 8);
}
