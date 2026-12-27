use super::*;
use crate::telegram::secret_chats::{files, Exchange};

#[test]
fn only_focused_views_start_incoming_timers_once() {
    let mut s = Session::new(7, 1, 0, Exchange::Requested(vec![]));
    let now = Instant::now();
    s.messages
        .push_back(SecretMessage::new(1, false, "hidden".into(), 5, 40));
    s.messages
        .push_back(SecretMessage::new(2, false, "keep".into(), 0, 41));
    assert_eq!(s.view(false, now).len(), 1);
    assert_eq!(s.pending_read, 0);
    assert_eq!(s.view(true, now).len(), 2);
    assert_eq!(s.pending_read, 40);
    s.info.ttl = 0;
    s.view(true, now + Duration::from_secs(4));
    s.expire(now + Duration::from_secs(5));
    assert_eq!(s.messages.len(), 1);
    assert_eq!(s.messages[0].text, "keep");
}

#[test]
fn delayed_and_duplicate_peer_receipts_never_extend_deadlines() {
    let mut s = Session::new(7, 1, 0, Exchange::Requested(vec![]));
    let now = Instant::now();
    for (id, outgoing, date) in [(1, true, 42), (2, true, 43), (3, false, 42)] {
        s.messages
            .push_back(SecretMessage::new(id, outgoing, "timer".into(), 10, date));
    }
    s.peer_read(42, 45, 52, now);
    s.peer_read(42, 52, 52, now);
    s.expire(now + Duration::from_secs(3));
    assert_eq!(s.messages.len(), 2);
    assert_eq!(s.messages[0].random_id, 2);
    assert!(s.messages.iter().all(|m| m.deadline.is_none()));
    s.peer_read(43, 50, 70, now + Duration::from_secs(4));
    assert_eq!(s.messages.len(), 1);
    assert!(!s.messages[0].outgoing);
}
#[test]
fn timed_attachments_follow_the_same_focus_and_expiry_rules() {
    let mut s = Session::new(7, 1, 0, Exchange::Requested(vec![]));
    let now = Instant::now();
    let mut incoming = SecretMessage::new(11, false, String::new(), 5, 40);
    incoming.file = Some(std::sync::Arc::new(
        files::Document::new("photo.jpg", 16).unwrap(),
    ));
    s.messages.push_back(incoming);
    assert_eq!(s.view(false, now).len(), 0);
    assert_eq!(s.messages.len(), 1);
    assert!(s.messages[0].deadline.is_none());
    assert_eq!(s.view(true, now).len(), 1);
    assert!(s.messages[0].deadline.is_some());
    assert_eq!(s.pending_read, 40);
    assert_eq!(s.expire(now + Duration::from_secs(5)), [11]);
    assert!(s.messages.is_empty());
}
#[test]
fn expired_timed_attachments_cannot_be_resent() {
    let mut s = Session::new(7, 1, 0, Exchange::Requested(vec![]));
    let now = Instant::now();
    let mut outgoing = SecretMessage::new(12, true, String::new(), 5, 40);
    outgoing.file = Some(std::sync::Arc::new(
        files::Document::new("video.mp4", 16).unwrap(),
    ));
    outgoing.deadline = Some(now);
    s.messages.push_back(outgoing);
    s.remember(super::super::recovery::Envelope {
        file: None,
        seq: 0,
        random_id: 12,
        service: false,
        replacement: None,
        data: vec![1, 2, 3],
    });
    let expired = s.expire(now);
    assert_eq!(expired, [12]);
    assert!(s.messages.is_empty());
    assert!(s.retained.is_empty());
}
