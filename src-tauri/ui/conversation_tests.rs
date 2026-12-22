use crate::app::*;
use rustgram::telegram::cache::{ConversationMessage, MessagePage, PageSource};

fn message(id: i32, revision: i64) -> ConversationMessage {
    ConversationMessage {
        account_id: "account".into(),
        chat_id: "1".into(),
        id,
        text: format!("message {id}, revision {revision}"),
        entities: vec![],
        outgoing: false,
        document_name: None,
        has_document: false,
        date: i64::from(id),
        edit_date: None,
        revision,
        reply_to_id: None,
        quote_text: None,
        reactions: vec![],
        poll: None,
        inline_keyboard: vec![],
        webpage: None,
        location: None,
        contact: None,
        checklist: None,
        paid_media: None,
        deleted_local: false,
        edit_history: vec![],
    }
}

fn page(ids: &[i32], revision: i64, has_more: bool) -> MessagePage {
    MessagePage {
        account_id: "account".into(),
        chat_id: "1".into(),
        messages: ids.iter().map(|id| message(*id, revision)).collect(),
        next_before_id: ids.first().copied(),
        has_more,
        revision,
        source: PageSource::Server,
        deleted_ids: vec![],
    }
}

#[test]
fn stale_chat_result_is_rejected_even_after_switching_back() {
    let mut active = ActiveChat {
        account: Some("account".into()),
        chat: Some("1".into()),
        ..Default::default()
    };
    let original = active.token().unwrap();
    assert!(active.matches(&original));
    active.invalidate();
    active.chat = Some("2".into());
    assert!(!active.matches(&original));
    active.invalidate();
    active.chat = Some("1".into());
    assert!(!active.matches(&original));
    let current = active.token().unwrap();
    active.account = Some("other account".into());
    assert!(!active.matches(&current));
}

#[test]
fn live_refresh_keeps_older_pages_and_reconciles_edits_and_deletes() {
    let mut history = HistoryWindow::default();
    history.apply(page(&[3, 4], 1, true), false);
    history.apply(page(&[1, 2], 2, true), true);
    let mut live = page(&[3, 5], 3, true);
    live.deleted_ids = vec![2, 4];
    history.apply(live, false);
    assert_eq!(
        history.messages.keys().copied().collect::<Vec<_>>(),
        vec![1, 3, 5]
    );
    assert_eq!(history.messages[&3].revision, 3);
    assert_eq!(history.next_before, Some(1));
    assert!(history.has_more);
}

#[test]
fn fresh_server_history_does_not_skip_a_gap_after_offline_cache() {
    let mut history = HistoryWindow::default();
    let mut cached = page(&[1, 2], 1, false);
    cached.source = PageSource::Cache;
    history.apply(cached, false);
    history.apply(page(&[100, 101], 2, true), false);
    assert_eq!(history.next_before, Some(100));
    assert_eq!(
        history.messages.keys().copied().collect::<Vec<_>>(),
        vec![100, 101]
    );
    let mut live = page(&[100, 101, 102], 3, false);
    live.source = PageSource::Cache;
    history.apply(live, false);
    assert_eq!(history.next_before, Some(100));
    assert!(history.has_more);
}

#[test]
fn stale_history_cannot_overwrite_newer_messages() {
    let mut history = HistoryWindow::default();
    history.apply(page(&[2, 3], 4, true), false);
    assert!(!history.apply(page(&[1, 2], 3, false), true));
    assert_eq!(history.messages[&2].revision, 4);
    assert_eq!(history.next_before, Some(2));
    assert!(history.has_more);
}

#[test]
fn older_pages_are_ordered_deduplicated_and_exhaustible() {
    let mut history = HistoryWindow::default();
    history.apply(page(&[3, 4], 1, true), false);
    history.apply(page(&[1, 2, 3], 2, true), true);
    assert_eq!(
        history.messages.keys().copied().collect::<Vec<_>>(),
        vec![1, 2, 3, 4]
    );
    assert_eq!(history.messages[&3].revision, 2);
    history.apply(page(&[], 3, false), true);
    assert!(!history.has_more);
    assert_eq!(history.next_before, Some(1));
    assert_eq!(history.messages.len(), 4);
}

#[test]
fn cache_is_not_proof_that_server_history_is_exhausted() {
    let mut history = HistoryWindow::default();
    let mut cached = page(&[4, 5], 1, false);
    cached.source = PageSource::Cache;
    history.apply(cached.clone(), false);
    assert!(history.has_more);
    history.apply(page(&[4, 5], 2, true), false);
    cached.revision = 2;
    history.apply(cached.clone(), false);
    assert!(history.has_more);
    history.apply(page(&[1, 2, 3], 3, false), true);
    cached.revision = 3;
    history.apply(cached, false);
    assert!(!history.has_more);
}

#[test]
fn mixed_retry_keeps_only_remaining_files_and_drops_the_accepted_caption() {
    let mut draft = ComposerState {
        mode: 1,
        target: 7,
        text: "caption".into(),
        attachments: vec![
            ("a".into(), "photo.jpg".into(), "photo".into()),
            ("b".into(), "song.mp3".into(), "audio".into()),
            ("c".into(), "paper.pdf".into(), "document".into()),
        ],
        ..Default::default()
    };
    let submitted = draft.clone();
    consume_queued(&mut draft, &submitted, 1);
    assert_eq!(draft.attachments, submitted.attachments[1..]);
    assert!(draft.text.is_empty());
    assert_eq!(draft.mode, 0);
    assert_eq!(draft.target, -1);
}

#[test]
fn staged_voice_survives_an_earlier_text_send() {
    let submitted = ComposerState {
        text: "hello".into(),
        ..Default::default()
    };
    let mut draft = submitted.clone();
    draft
        .attachments
        .push(("v".into(), "voice.ogg".into(), "audio".into()));
    consume_queued(&mut draft, &submitted, 0);
    assert!(draft.text.is_empty());
    assert_eq!(draft.attachments[0].0, "v");
}

#[test]
fn returning_to_the_same_story_rejects_the_first_download() {
    let mut active = ActiveChat {
        account: Some("a".into()),
        story_chat: Some("7".into()),
        story_ids: vec![1, 2],
        ..Default::default()
    };
    let first = active.next_story_request();
    active.story_pos = 1;
    active.next_story_request();
    active.story_pos = 0;
    let latest = active.next_story_request();
    assert!(!active.story_matches(first, "a", "7", 1));
    assert!(active.story_matches(latest, "a", "7", 1));
    assert!(!active.story_matches(latest, "a", "8", 1));
    active.invalidate();
    assert!(!active.story_matches(latest, "a", "7", 1));
}

#[test]
fn translation_results_expire_on_toggle_and_chat_change() {
    let mut active = ActiveChat {
        account: Some("a".into()),
        chat: Some("7".into()),
        auto_translate: true,
        ..Default::default()
    };
    let token = active.token().unwrap();
    assert!(active.translating(&token, 0));
    active.translation_generation += 1;
    assert!(!active.translating(&token, 0));
    active.invalidate();
    active.chat = Some("8".into());
    active.auto_translate = true;
    assert!(!active.translating(&token, 1));
}

#[test]
fn draft_flush_preserves_unloaded_text_and_excludes_edits_and_inflight_sends() {
    let mut active = ActiveChat::default();
    active.account = Some("a".into());
    active.chat = Some("7".into());
    assert!(draft_write(&active, String::new(), 0, -1).is_none());
    assert_eq!(
        draft_write(&active, "hi".into(), 1, 5),
        Some(("a".into(), "7".into(), "hi".into(), Some(5)))
    );
    active.draft_loaded = true;
    assert!(draft_write(&active, String::new(), 0, -1).is_some());
    assert!(draft_write(&active, "edit".into(), 2, 3).is_none());
    active.sending.insert(("a".into(), "7".into()));
    assert!(draft_write(&active, "sent".into(), 0, -1).is_none());
}

#[test]
fn send_failure_retains_exact_draft_reply_and_attachment() {
    let key = ("account".into(), "1".into());
    let submitted = ComposerState {
        text: "keep this text".into(),
        mode: 1,
        target: 42,
        preview: "reply preview".into(),
        attachments: vec![("asset".into(), "photo.jpg".into(), "photo".into())],
        ..Default::default()
    };
    let mut active = ActiveChat::default();
    active.drafts.insert(key.clone(), submitted.clone());
    active.sending.insert(key.clone());
    active.finish_send(&key, &submitted, false);
    assert_eq!(active.drafts.get(&key), Some(&submitted));
    assert!(!active.sending.contains(&key));
    active.finish_send(&key, &submitted, true);
    assert!(!active.drafts.contains_key(&key));
}

#[test]
fn completed_send_cannot_clear_a_newer_or_another_chat_draft() {
    let key = ("account".into(), "1".into());
    let other = ("account".into(), "2".into());
    let submitted = ComposerState {
        text: "submitted".into(),
        ..Default::default()
    };
    let newer = ComposerState {
        text: "new text".into(),
        ..Default::default()
    };
    let mut active = ActiveChat::default();
    active.drafts.insert(key.clone(), newer.clone());
    active.drafts.insert(other.clone(), submitted.clone());
    active.finish_send(&key, &submitted, true);
    assert_eq!(active.drafts.get(&key), Some(&newer));
    assert_eq!(active.drafts.get(&other), Some(&submitted));
}
