use super::super::{
    store::{Record, Store},
    wire, EncryptedChatState, History, Session, Zeroizing,
};
use super::*;

fn peer(originator: bool) -> Session {
    // Telegram's published 2048-bit group, independently checked by valid_group.
    let p = BigUint::parse_bytes(
        concat!(
            "C71CAEB9C6B1C9048E6C522F70F13F73980D40238E3E21C14934D037563D930F",
            "48198A0AA7C14058229493D22530F4DBFA336F6E0AC925139543AED44CCE7C37",
            "20FD51F69458705AC68CD4FE6B6B13ABDC9746512969328454F18FAF8C595F64",
            "2477FE96BB2A941D5BCD1D4AC8CC49880708FA9B378E3C4F3A9060BEE67CF9A4",
            "A4A695811051907E162753B56B0F6B410DBA74D8A84B2A14B3144E0EF1284754",
            "FD17ED950D5965B4B9DD46582DB1178D169C6BC465B0D6FF9CA3928FEF5B9AE4",
            "E418FC15E83EBEA0F87FA9FF5EED70050DED2849F47BF959D956850CE929851F",
            "0D8115F635B105EE2E4E15D04B2454BF6F4FADF034B10403119CD8E3B92FCC5B"
        )
        .as_bytes(),
        16,
    )
    .unwrap()
    .to_bytes_be();
    assert!(valid_group(3, &p));
    let mut s = Session::new(7, 2, 0, Exchange::Ready(Zeroizing::new(vec![41; 256])));
    s.info.originator = originator;
    s.info.state = EncryptedChatState::Ready;
    s.sent = i32::from(originator);
    s.received = 1 - s.sent;
    s.ack = s.sent;
    s.rotation = Some(Rotation::new(
        &DhParams {
            g: 3,
            p,
            random: vec![],
        },
        s.key().unwrap(),
    ));
    s
}

fn restart(s: &mut Session) {
    *s = Record::from(&*s).restore().unwrap();
}

fn send(s: &mut Session) -> Vec<u8> {
    restart(s);
    let action = s.outbound().unwrap().queued().unwrap();
    let payload = wire::encode_key(51, s.received, s.sent, &action).unwrap();
    let data = s.encrypt(&payload).unwrap();
    s.sent += 2;
    s.rotation
        .as_mut()
        .unwrap()
        .confirmed(&mut s.exchange)
        .unwrap();
    restart(s);
    data
}

fn receive(s: &mut Session, data: &[u8]) {
    assert!(matches!(s.receive(data).unwrap(), History::Unchanged));
    restart(s);
}

fn begin(s: &mut Session) {
    let r = s.rotation.as_mut().unwrap();
    r.sent = 101;
    r.start(now()).unwrap();
}

#[test]
fn thresholds_require_outbound_use_and_one_exchange_at_a_time() {
    let mut s = peer(true);
    let r = s.rotation.as_mut().unwrap();
    r.started = 1;
    r.received = 101;
    assert!(!r.due(800000));
    r.sent = 1;
    r.received = 99;
    assert!(!r.due(604801));
    assert!(r.due(604802));
    r.received += 1;
    assert!(r.due(2));
    r.start(2).unwrap();
    let first = r.queued();
    r.start(800000).unwrap();
    assert!(r.queued() == first);
}

#[test]
fn two_peers_resume_each_phase_and_retire_old_key_only_after_confirmation() {
    let (mut a, mut b) = (peer(true), peer(false));
    begin(&mut a);
    receive(&mut b, &send(&mut a));
    receive(&mut a, &send(&mut b));
    let delayed = b
        .encrypt(&wire::encode(9, b.received, b.sent, Some("in flight")).unwrap())
        .unwrap();
    b.sent += 2;
    let commit = send(&mut a);
    assert!(a.key().unwrap() != b.key().unwrap());
    assert!(matches!(a.receive(&delayed).unwrap(), History::Append(_)));
    assert!(a.outbound().unwrap().alternate().is_some());
    receive(&mut b, &commit);
    assert!(a.key().unwrap() == b.key().unwrap());
    assert!(b.outbound().unwrap().alternate().is_none());
    let mut noop = send(&mut b);
    noop[24] ^= 1;
    assert!(a.receive(&noop).is_err());
    assert!(a.outbound().unwrap().alternate().is_some());
    noop[24] ^= 1;
    receive(&mut a, &noop);
    assert!(a.outbound().unwrap().alternate().is_none());
    assert_eq!((a.sent, a.received, b.sent, b.received), (5, 6, 6, 5));
    assert_eq!(
        (a.outbound().unwrap().sent, a.outbound().unwrap().received),
        (0, 1)
    );
    assert!(a.outbound().unwrap().initial_sha1 == b.outbound().unwrap().initial_sha1);
    assert!(a.receive(&delayed).is_err());
}

#[test]
fn candidate_key_requires_an_authenticated_contiguous_message() {
    let (mut a, mut b) = (peer(false), peer(true));
    begin(&mut a);
    receive(&mut b, &send(&mut a));
    receive(&mut a, &send(&mut b));
    let _commit = send(&mut a);
    let text = |seq| {
        a.encrypt(&wire::encode(9, a.received, seq, Some("new")).unwrap())
            .unwrap()
    };
    assert!(b.receive(&text(a.sent)).is_err());
    assert!(b.key().unwrap() != a.key().unwrap());
    let mut data = text(b.received);
    data[24] ^= 1;
    assert!(b.receive(&data).is_err());
    assert!(b.key().unwrap() != a.key().unwrap());
    data[24] ^= 1;
    assert!(matches!(b.receive(&data).unwrap(), History::Append(_)));
    restart(&mut b);
    assert!(b.key().unwrap() == a.key().unwrap());
    assert!(matches!(
        b.outbound().unwrap().queued(),
        Some(KeyAction::Noop)
    ));
}

#[test]
fn signed_collisions_abort_and_invalid_keys_do_not_replace_current_key() {
    let mut s = peer(true);
    let r = s.rotation.as_mut().unwrap();
    let (private, public) = r.fresh().unwrap();
    r.phase = Phase::Requested(-2, private);
    r.incoming(
        &mut s.exchange,
        false,
        Some(KeyAction::Request(-3, public.clone())),
    )
    .unwrap();
    assert!(matches!(r.phase, Phase::Requested(-2, _)));
    r.incoming(
        &mut s.exchange,
        false,
        Some(KeyAction::Request(-2, public.clone())),
    )
    .unwrap();
    assert!(matches!(r.phase, Phase::Idle));
    r.phase = Phase::Requested(-2, Material(vec![4; 256]));
    r.incoming(
        &mut s.exchange,
        false,
        Some(KeyAction::Request(1, public.clone())),
    )
    .unwrap();
    assert!(matches!(r.phase, Phase::AcceptQueued(1, ..)));
    r.confirmed(&mut s.exchange).unwrap();
    let bad = key_fingerprint(r.alternate().unwrap()) ^ 1;
    assert!(r
        .incoming(&mut s.exchange, false, Some(KeyAction::Commit(1, bad)))
        .is_err());
    r.incoming(&mut s.exchange, false, Some(KeyAction::Abort(1)))
        .unwrap();
    assert!(matches!(r.phase, Phase::Idle));
    r.incoming(&mut s.exchange, false, Some(KeyAction::Request(9, vec![1])))
        .unwrap();
    assert!(matches!(r.queued(), Some(KeyAction::Abort(9))));
    let private = Material(vec![5; 256]);
    let fp = key_fingerprint(&r.derive(&private, &public).unwrap().0) ^ 1;
    r.phase = Phase::Requested(8, private);
    r.incoming(
        &mut s.exchange,
        false,
        Some(KeyAction::Accept(8, public, fp)),
    )
    .unwrap();
    assert!(matches!(r.queued(), Some(KeyAction::Abort(8))));
    assert!(s.key().unwrap() == [41; 256]);
}

#[tokio::test]
async fn encrypted_restart_preserves_pending_reply_and_uncertain_guard() {
    use crate::local_data::{database::open_keyed_pool, key::ProtectedKey, migrations};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local.db");
    let key = ProtectedKey::test_key(75);
    let pool = open_keyed_pool(&path, &key, true).await.unwrap();
    migrations::apply(&pool).await.unwrap();
    sqlx::query("INSERT INTO telegram_session (account_key,singleton,dc_id,test_mode,api_id,auth_key,user_id,is_bot) VALUES ('1',1,2,0,1,zeroblob(256),1,0)").execute(&pool).await.unwrap();
    let (first, _) = Store::open(&pool, "1").await.unwrap();
    let (mut a, mut b) = (peer(true), peer(false));
    begin(&mut a);
    receive(&mut b, &send(&mut a));
    let reply = b.outbound().unwrap().queued();
    first.save(Record::from(&b)).await.unwrap();
    pool.close().await;
    let pool = open_keyed_pool(&path, &key, false).await.unwrap();
    let (second, chats) = Store::open(&pool, "1").await.unwrap();
    assert!(chats[&7].outbound().unwrap().queued() == reply);
    b.uncertain = true;
    second.save(Record::from(&b)).await.unwrap();
    let (_, chats) = Store::open(&pool, "1").await.unwrap();
    assert!(chats[&7].outbound().is_err());
    assert!(second.save(Record::from(&a)).await.is_err());
    sqlx::query("DELETE FROM telegram_session")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM secret_chat_sessions")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    pool.close().await;
}
