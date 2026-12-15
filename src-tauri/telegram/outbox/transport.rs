use std::future::Future;
use std::time::Duration;

use vaegram::raw::{base, functions};
use vaegram::{Client, Error};

use super::store::StoredOutbox;

const SEND_TIMEOUT: Duration = Duration::from_secs(30);

/// A confirmed Telegram message identifier and its server-provided date, when available.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Acknowledgement {
    pub message_id: i32,
    pub date: Option<i64>,
}

/// A sanitized failure of a queued send.
#[derive(Clone, Debug)]
pub struct SendFailure {
    pub code: &'static str,
    pub message: &'static str,
    pub retry_after_seconds: Option<u64>,
    pub uncertain: bool,
    pub transient: bool,
    pub authentication: bool,
}

/// Owns the exact client and raw request prepared for one immutable outbox attempt.
pub struct PreparedSend {
    client: Client,
    request: PreparedRequest,
}

enum PreparedRequest {
    Text(functions::messages::SendMessage),
    Media(crate::telegram::uploads::PreparedUpload),
}

pub async fn prepare_with_media(
    state: &crate::telegram::TelegramState,
    client: &Client,
    item: &StoredOutbox,
    app: &native_host::AppHandle,
) -> Result<PreparedSend, SendFailure> {
    if item.item.media.is_empty() {
        return prepare(client, item).await;
    }
    Ok(PreparedSend {
        client: client.clone(),
        request: PreparedRequest::Media(
            crate::telegram::uploads::prepare(state, client, item, app).await?,
        ),
    })
}

#[derive(Clone, Copy)]
pub(crate) enum FailureStage {
    Preflight,
    Invoke,
}

pub(crate) async fn bounded<T>(
    future: impl Future<Output = Result<T, Error>>,
    timeout: Duration,
    stage: FailureStage,
) -> Result<T, SendFailure> {
    tokio::time::timeout(timeout, future)
        .await
        .map_err(|_| classify_failure(&Error::Timeout, stage))?
        .map_err(|error| classify_failure(&error, stage))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PeerIdentity {
    User(i64),
    Chat(i64),
    Channel(i64),
}

/// Resolves the persisted numeric peer and prepares the immutable formatted request before claiming the row.
pub async fn prepare(client: &Client, item: &StoredOutbox) -> Result<PreparedSend, SendFailure> {
    let chat_id = item
        .item
        .chat_id
        .parse::<i64>()
        .ok()
        .filter(|id| *id != 0)
        .ok_or(SendFailure {
            code: "INVALID_CHAT_ID",
            message: "This queued message has an invalid destination chat.",
            retry_after_seconds: None,
            uncertain: false,
            transient: false,
            authentication: false,
        })?;

    let peer = bounded(
        client.resolve_peer(chat_id),
        Duration::from_secs(15),
        FailureStage::Preflight,
    )
    .await?;
    let request = queued_request(peer, item);
    Ok(PreparedSend {
        client: client.clone(),
        request: PreparedRequest::Text(request),
    })
}

pub(super) fn queued_request(
    peer: base::InputPeer,
    item: &StoredOutbox,
) -> functions::messages::SendMessage {
    let mut request = build_request(
        peer,
        &item.item.text,
        item.random_id,
        item.item.reply_to_id,
        item.item.silent,
        &item.item.entities,
    );
    if item.item.send_when_online {
        // Telegram's schedule_date sentinel for delivery when the peer comes online.
        request.schedule_date = Some(0x7fff_fffe);
    }

    request
}

/// Invokes the prepared raw request with a bounded timeout and accepts only correlated server proof.
pub async fn send(prepared: PreparedSend) -> Result<Acknowledgement, SendFailure> {
    match prepared.request {
        PreparedRequest::Text(request) => {
            // Bound the whole operation, including SDK rate-limiter waits.
            let updates = bounded(
                prepared.client.invoke_with_timeout(&request, SEND_TIMEOUT),
                SEND_TIMEOUT,
                FailureStage::Invoke,
            )
            .await?;
            parse_acknowledgement(&updates, request.random_id, &request.peer)
        }
        PreparedRequest::Media(upload) => {
            crate::telegram::uploads::send(&prepared.client, upload).await
        }
    }
}

/// Extracts a positive message ID mapping from an unsolicited raw update.
pub fn acknowledge_update(update: &base::Update) -> Option<(i64, i32)> {
    match update {
        base::Update::UpdateMessageID(mapping) if mapping.id > 0 => {
            Some((mapping.random_id, mapping.id))
        }
        _ => None,
    }
}

fn raw_entities(
    entities: &[crate::telegram::cache::MessageEntityView],
) -> Vec<base::MessageEntity> {
    use base::MessageEntity as Entity;
    use vaegram::raw::types;
    entities
        .iter()
        .filter_map(|entity| {
            let offset = entity.offset;
            let length = entity.length;
            Some(match entity.kind.as_str() {
                "bold" => Entity::MessageEntityBold(types::MessageEntityBold { offset, length }),
                "italic" => {
                    Entity::MessageEntityItalic(types::MessageEntityItalic { offset, length })
                }
                "underline" => {
                    Entity::MessageEntityUnderline(types::MessageEntityUnderline { offset, length })
                }
                "strikethrough" => {
                    Entity::MessageEntityStrike(types::MessageEntityStrike { offset, length })
                }
                "spoiler" => {
                    Entity::MessageEntitySpoiler(types::MessageEntitySpoiler { offset, length })
                }
                "code" => Entity::MessageEntityCode(types::MessageEntityCode { offset, length }),
                "pre" => Entity::MessageEntityPre(Box::new(types::MessageEntityPre {
                    offset,
                    length,
                    language: entity.language.clone().unwrap_or_default(),
                })),
                "blockquote" | "expandable_blockquote" => {
                    Entity::MessageEntityBlockquote(Box::new(types::MessageEntityBlockquote {
                        offset,
                        length,
                        collapsed: entity.kind == "expandable_blockquote",
                    }))
                }
                "text_link" => {
                    Entity::MessageEntityTextUrl(Box::new(types::MessageEntityTextUrl {
                        offset,
                        length,
                        url: entity.url.clone()?,
                    }))
                }
                _ => return None,
            })
        })
        .collect()
}

pub(crate) fn build_request(
    peer: base::InputPeer,
    message: &str,
    random_id: i64,
    reply_to_id: Option<i32>,
    silent: bool,
    entities: &[crate::telegram::cache::MessageEntityView],
) -> functions::messages::SendMessage {
    functions::messages::SendMessage {
        no_webpage: false,
        silent,
        background: false,
        clear_draft: false,
        noforwards: false,
        update_stickersets_order: false,
        invert_media: false,
        allow_paid_floodskip: false,
        peer,
        reply_to: reply_to_id.map(|reply_to_msg_id| {
            base::InputReplyTo::InputReplyToMessage(Box::new(
                vaegram::raw::types::InputReplyToMessage {
                    reply_to_msg_id,
                    top_msg_id: None,
                    reply_to_peer_id: None,
                    quote_text: None,
                    quote_entities: None,
                    quote_offset: None,
                    monoforum_peer_id: None,
                    todo_item_id: None,
                    poll_option: None,
                    quote_rich: None,
                },
            ))
        }),
        message: message.to_owned(),
        random_id,
        reply_markup: None,
        entities: if entities.is_empty() {
            None
        } else {
            Some(raw_entities(entities))
        },
        schedule_date: None,
        schedule_repeat_period: None,
        send_as: None,
        quick_reply_shortcut: None,
        effect: None,
        allow_paid_stars: None,
        suggested_post: None,
        rich_message: None,
    }
}

pub(crate) fn parse_acknowledgement(
    updates: &base::Updates,
    random_id: i64,
    peer: &base::InputPeer,
) -> Result<Acknowledgement, SendFailure> {
    if let base::Updates::UpdateShortSentMessage(sent) = updates {
        if sent.out && sent.id > 0 {
            return Ok(Acknowledgement {
                message_id: sent.id,
                date: Some(i64::from(sent.date)),
            });
        }
        return Err(unknown_acknowledgement());
    }

    let response_updates = match updates {
        base::Updates::Updates(response) => response.updates.as_slice(),
        base::Updates::UpdatesCombined(response) => response.updates.as_slice(),
        _ => return Err(unknown_acknowledgement()),
    };

    let mut message_id = None;
    for update in response_updates {
        if let base::Update::UpdateMessageID(mapping) = update {
            if mapping.random_id == random_id {
                if mapping.id <= 0 || message_id.is_some_and(|seen| seen != mapping.id) {
                    return Err(unknown_acknowledgement());
                }
                message_id = Some(mapping.id);
            }
        }
    }
    let message_id = message_id.ok_or_else(unknown_acknowledgement)?;
    let date = response_updates.iter().find_map(|update| {
        let message = match update {
            base::Update::UpdateNewMessage(update) => &update.message,
            base::Update::UpdateNewChannelMessage(update) => &update.message,
            _ => return None,
        };
        let base::Message::Message(message) = message else {
            return None;
        };
        (message.id == message_id && peers_match(peer, &message.peer_id))
            .then_some(i64::from(message.date))
    });

    Ok(Acknowledgement { message_id, date })
}

fn peers_match(input: &base::InputPeer, peer: &base::Peer) -> bool {
    input_peer_identity(input)
        .zip(peer_identity(peer))
        .is_some_and(|(input, peer)| input == peer)
}

fn input_peer_identity(peer: &base::InputPeer) -> Option<PeerIdentity> {
    match peer {
        base::InputPeer::InputPeerChat(peer) => Some(PeerIdentity::Chat(peer.chat_id)),
        base::InputPeer::InputPeerUser(peer) => Some(PeerIdentity::User(peer.user_id)),
        base::InputPeer::InputPeerChannel(peer) => Some(PeerIdentity::Channel(peer.channel_id)),
        base::InputPeer::InputPeerUserFromMessage(peer) => Some(PeerIdentity::User(peer.user_id)),
        base::InputPeer::InputPeerChannelFromMessage(peer) => {
            Some(PeerIdentity::Channel(peer.channel_id))
        }
        base::InputPeer::InputPeerEmpty | base::InputPeer::InputPeerSelf => None,
    }
}

fn peer_identity(peer: &base::Peer) -> Option<PeerIdentity> {
    match peer {
        base::Peer::PeerUser(peer) => Some(PeerIdentity::User(peer.user_id)),
        base::Peer::PeerChat(peer) => Some(PeerIdentity::Chat(peer.chat_id)),
        base::Peer::PeerChannel(peer) => Some(PeerIdentity::Channel(peer.channel_id)),
    }
}

pub(crate) fn unknown_acknowledgement() -> SendFailure {
    SendFailure {
        code: "ACKNOWLEDGEMENT_UNKNOWN",
        message: "Telegram's reply did not confirm this message. Its delivery status is uncertain.",
        retry_after_seconds: None,
        uncertain: true,
        transient: true,
        authentication: false,
    }
}

fn classify_failure(error: &Error, stage: FailureStage) -> SendFailure {
    if let Some(rpc) = error.rpc() {
        if rpc.is("RANDOM_ID_DUPLICATE") && matches!(stage, FailureStage::Invoke) {
            return SendFailure {
                code: "RANDOM_ID_DUPLICATE",
                message:
                    "Telegram is still processing this message. Its delivery status is uncertain.",
                retry_after_seconds: None,
                uncertain: true,
                transient: true,
                authentication: false,
            };
        }
        if let Some(wait) = error.flood_wait() {
            let code = match rpc.name.as_str() {
                "SLOWMODE_WAIT" => "SLOWMODE_WAIT",
                "FLOOD_PREMIUM_WAIT" => "FLOOD_PREMIUM_WAIT",
                "FLOOD_TEST_PHONE_WAIT" => "FLOOD_TEST_PHONE_WAIT",
                _ => "FLOOD_WAIT",
            };
            return SendFailure {
                code,
                message: "Telegram asked to wait before sending to this chat.",
                retry_after_seconds: Some(wait.as_secs().max(1)),
                uncertain: false,
                transient: true,
                authentication: false,
            };
        }
        if rpc.code == 401 {
            return SendFailure {
                code: "AUTH_REQUIRED",
                message: "Reconnect the Telegram account before sending queued messages.",
                retry_after_seconds: None,
                uncertain: false,
                transient: false,
                authentication: true,
            };
        }
        if rpc.code >= 500 {
            return SendFailure {
                code: "TELEGRAM_SERVER_ERROR",
                message: if matches!(stage, FailureStage::Invoke) {
                    "Telegram could not confirm this message. Its delivery status is uncertain."
                } else {
                    "Telegram is temporarily unavailable while preparing this message."
                },
                retry_after_seconds: None,
                uncertain: matches!(stage, FailureStage::Invoke),
                transient: true,
                authentication: false,
            };
        }
        if matches!(rpc.code, 400 | 402 | 403 | 404 | 406 | 420) {
            let mapped = super::super::map_error(error);
            return SendFailure {
                code: if mapped.code == "telegram_error" {
                    "TELEGRAM_REJECTED"
                } else {
                    mapped.code
                },
                message: if mapped.code == "telegram_error" {
                    "Telegram rejected this message request."
                } else {
                    mapped.message
                },
                retry_after_seconds: None,
                uncertain: false,
                transient: false,
                authentication: false,
            };
        }
        return SendFailure {
            code: "RPC_OUTCOME_UNKNOWN",
            message: "Telegram did not provide a recognized delivery outcome.",
            retry_after_seconds: None,
            uncertain: matches!(stage, FailureStage::Invoke),
            transient: true,
            authentication: false,
        };
    }

    if matches!(
        error,
        Error::Transport(404) | Error::InvalidSession(_) | Error::SignUpRequired
    ) {
        return SendFailure {
            code: "AUTH_REQUIRED",
            message: "Reconnect the Telegram account before sending queued messages.",
            retry_after_seconds: None,
            uncertain: matches!(stage, FailureStage::Invoke),
            transient: false,
            authentication: true,
        };
    }

    if matches!(
        error,
        Error::PeerNotFound(_) | Error::ChatNotJoined | Error::InvalidArgument(_)
    ) && matches!(stage, FailureStage::Preflight)
    {
        return SendFailure {
            code: "DESTINATION_UNAVAILABLE",
            message: "The destination chat is unavailable for this account.",
            retry_after_seconds: None,
            uncertain: false,
            transient: false,
            authentication: false,
        };
    }

    let transport = matches!(
        super::super::map_error(error).code,
        "connection_error" | "timeout"
    ) || matches!(error, Error::Transport(_));
    let uncertain = matches!(stage, FailureStage::Invoke);
    SendFailure {
        code: if transport {
            "TRANSPORT_UNAVAILABLE"
        } else {
            "SEND_ATTEMPT_FAILED"
        },
        message: if uncertain {
            "Telegram did not confirm this message. Its delivery status is uncertain."
        } else if transport {
            "A temporary connection problem prevented preparation of this message."
        } else {
            "The message could not be prepared for sending."
        },
        retry_after_seconds: None,
        uncertain,
        transient: transport,
        authentication: false,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        acknowledge_update, build_request, classify_failure, parse_acknowledgement, FailureStage,
    };
    use vaegram::raw::{base, types, Serializable};
    use vaegram::{Error, RpcError};

    fn user_peer() -> base::InputPeer {
        base::InputPeer::InputPeerUser(Box::new(types::InputPeerUser {
            user_id: 77,
            access_hash: 1234,
        }))
    }

    fn chat_peer(chat_id: i64) -> base::InputPeer {
        base::InputPeer::InputPeerChat(types::InputPeerChat { chat_id })
    }

    fn updates(updates: Vec<base::Update>) -> base::Updates {
        base::Updates::Updates(Box::new(types::Updates {
            updates,
            users: Vec::new(),
            chats: Vec::new(),
            date: 0,
            seq: 0,
        }))
    }

    #[test]
    fn request_carries_bold_and_link_entities() {
        let text = crate::telegram::messaging::parse_text(
            "**bold** [link](https://example.com)",
            Some("markdown"),
        )
        .unwrap();
        let entities = crate::telegram::messaging::project_entities(&text.entities());
        let request = build_request(user_peer(), text.as_str(), 42, None, false, &entities);
        assert_eq!(request.message, "bold link");
        let raw = request.entities.as_ref().unwrap();
        assert!(
            matches!(&raw[0], base::MessageEntity::MessageEntityBold(entity) if entity.offset == 0 && entity.length == 4)
        );
        assert!(
            matches!(&raw[1], base::MessageEntity::MessageEntityTextUrl(entity) if entity.offset == 5 && entity.length == 4 && entity.url == "https://example.com")
        );
        assert_ne!(
            serialized(&request),
            serialized(&build_request(
                user_peer(),
                text.as_str(),
                42,
                None,
                false,
                &[]
            ))
        );
    }

    #[test]
    fn request_carries_persisted_reply_target() {
        let request = build_request(user_peer(), "reply", 42, Some(9), false, &[]);
        assert!(
            matches!(request.reply_to, Some(base::InputReplyTo::InputReplyToMessage(reply)) if reply.reply_to_msg_id == 9 && reply.quote_text.is_none())
        );
    }

    #[test]
    fn request_carries_silent_flag() {
        assert!(!build_request(user_peer(), "body", 42, None, false, &[]).silent);
        assert!(build_request(user_peer(), "body", 42, None, true, &[]).silent);
    }
    fn combined_updates(updates: Vec<base::Update>) -> base::Updates {
        base::Updates::UpdatesCombined(Box::new(types::UpdatesCombined {
            updates,
            users: Vec::new(),
            chats: Vec::new(),
            date: 0,
            seq_start: 0,
            seq: 0,
        }))
    }

    fn raw_message(id: i32, peer_id: base::Peer, date: i32) -> base::Message {
        base::Message::Message(Box::new(types::Message {
            out: true,
            mentioned: false,
            media_unread: false,
            silent: false,
            post: false,
            from_scheduled: false,
            legacy: false,
            edit_hide: false,
            pinned: false,
            noforwards: false,
            invert_media: false,
            offline: false,
            video_processing_pending: false,
            paid_suggested_post_stars: false,
            paid_suggested_post_ton: false,
            id,
            from_id: None,
            from_boosts_applied: None,
            from_rank: None,
            peer_id,
            saved_peer_id: None,
            fwd_from: None,
            via_bot_id: None,
            via_business_bot_id: None,
            guestchat_via_from: None,
            reply_to: None,
            date,
            message: "server text".into(),
            media: None,
            reply_markup: None,
            entities: None,
            views: None,
            forwards: None,
            replies: None,
            edit_date: None,
            post_author: None,
            grouped_id: None,
            reactions: None,
            restriction_reason: None,
            ttl_period: None,
            quick_reply_shortcut_id: None,
            effect: None,
            factcheck: None,
            report_delivery_until_date: None,
            paid_message_stars: None,
            suggested_post: None,
            schedule_repeat_period: None,
            summary_from_language: None,
            rich_message: None,
        }))
    }

    fn message_update(id: i32, peer_id: base::Peer, date: i32) -> base::Update {
        base::Update::UpdateNewMessage(Box::new(types::UpdateNewMessage {
            message: raw_message(id, peer_id, date),
            pts: 1,
            pts_count: 1,
        }))
    }

    fn channel_message_update(id: i32, peer_id: base::Peer, date: i32) -> base::Update {
        base::Update::UpdateNewChannelMessage(Box::new(types::UpdateNewChannelMessage {
            message: raw_message(id, peer_id, date),
            pts: 1,
            pts_count: 1,
        }))
    }

    fn peer_user(id: i64) -> base::Peer {
        base::Peer::PeerUser(types::PeerUser { user_id: id })
    }

    fn message_id_update(random_id: i64, id: i32) -> base::Update {
        base::Update::UpdateMessageID(Box::new(types::UpdateMessageID { id, random_id }))
    }

    fn serialized<T: Serializable>(value: &T) -> Vec<u8> {
        let mut bytes = Vec::new();
        value.serialize(&mut bytes);
        bytes
    }

    #[test]
    fn raw_send_message_keeps_stable_id_and_only_plain_text_fields() {
        let first = build_request(
            user_peer(),
            "hello\nthere",
            -8_765_432_101,
            None,
            false,
            &[],
        );
        let recreated = build_request(
            user_peer(),
            "hello\nthere",
            -8_765_432_101,
            None,
            false,
            &[],
        );
        let first_bytes = serialized(&first);
        assert_eq!(first_bytes, serialized(&recreated));

        // Function requests are outbound-only in the pinned SDK. Check the
        // actual serialized identity and the request fields without inventing a decoder.
        assert_eq!(
            &first_bytes[first_bytes.len() - 8..],
            &(-8_765_432_101_i64).to_le_bytes()
        );
        assert_ne!(
            first_bytes,
            serialized(&build_request(
                user_peer(),
                "hello\nthere",
                -8_765_432_100,
                None,
                false,
                &[],
            ))
        );
        let decoded = first;
        assert_eq!(decoded.random_id, -8_765_432_101);
        assert_eq!(decoded.message, "hello\nthere");
        assert_eq!(decoded.peer, user_peer());
        assert!(!decoded.no_webpage);
        assert!(!decoded.silent);
        assert!(!decoded.background);
        assert!(!decoded.clear_draft);
        assert!(!decoded.noforwards);
        assert!(!decoded.update_stickersets_order);
        assert!(!decoded.invert_media);
        assert!(!decoded.allow_paid_floodskip);
        assert!(decoded.reply_to.is_none());
        assert!(decoded.reply_markup.is_none());
        assert!(decoded.entities.is_none());
        assert!(decoded.schedule_date.is_none());
        assert!(decoded.schedule_repeat_period.is_none());
        assert!(decoded.send_as.is_none());
        assert!(decoded.quick_reply_shortcut.is_none());
        assert!(decoded.effect.is_none());
        assert!(decoded.allow_paid_stars.is_none());
        assert!(decoded.suggested_post.is_none());
        assert!(decoded.rich_message.is_none());
    }

    #[test]
    fn short_sent_reply_is_request_bound_and_supplies_date() {
        let response =
            base::Updates::UpdateShortSentMessage(Box::new(types::UpdateShortSentMessage {
                out: true,
                id: 9,
                pts: 2,
                pts_count: 1,
                date: 1234,
                media: None,
                entities: None,
                ttl_period: None,
            }));

        let acknowledgement = parse_acknowledgement(&response, 44, &user_peer()).unwrap();
        assert_eq!(acknowledgement.message_id, 9);
        assert_eq!(acknowledgement.date, Some(1234));
        let malformed =
            base::Updates::UpdateShortSentMessage(Box::new(types::UpdateShortSentMessage {
                out: true,
                id: 0,
                pts: 3,
                pts_count: 1,
                date: 1235,
                media: None,
                entities: None,
                ttl_period: None,
            }));
        assert!(
            parse_acknowledgement(&malformed, 44, &user_peer())
                .unwrap_err()
                .uncertain
        );
    }

    #[test]
    fn combined_reply_accepts_exact_positive_mapping() {
        let response = combined_updates(vec![message_id_update(44, 51)]);
        let acknowledgement = parse_acknowledgement(&response, 44, &user_peer()).unwrap();
        assert_eq!(acknowledgement.message_id, 51);
        assert_eq!(acknowledgement.date, None);
    }

    #[test]
    fn full_reply_uses_only_exact_random_id_mapping_and_same_peer_message_date() {
        let response = updates(vec![
            message_id_update(55, 19),
            message_update(31, peer_user(78), 111),
            message_id_update(44, 31),
            message_update(31, peer_user(77), 222),
        ]);

        let acknowledgement = parse_acknowledgement(&response, 44, &user_peer()).unwrap();
        assert_eq!(acknowledgement.message_id, 31);
        assert_eq!(acknowledgement.date, Some(222));
    }

    #[test]
    fn full_reply_without_exact_mapping_or_with_conflicting_mapping_is_uncertain() {
        let missing = updates(vec![message_id_update(99, 31)]);
        let failure = parse_acknowledgement(&missing, 44, &user_peer()).unwrap_err();
        assert!(failure.uncertain);

        let conflicting = updates(vec![message_id_update(44, 31), message_id_update(44, 32)]);
        let failure = parse_acknowledgement(&conflicting, 44, &user_peer()).unwrap_err();
        assert!(failure.uncertain);
        let invalid = updates(vec![message_id_update(44, 0)]);
        let failure = parse_acknowledgement(&invalid, 44, &user_peer()).unwrap_err();
        assert!(failure.uncertain);

        let unsupported = base::Updates::UpdatesTooLong;
        let failure = parse_acknowledgement(&unsupported, 44, &user_peer()).unwrap_err();
        assert!(failure.uncertain);
    }

    #[test]
    fn raw_update_acknowledgement_accepts_only_positive_message_ids() {
        assert_eq!(
            acknowledge_update(&message_id_update(77, 12)),
            Some((77, 12))
        );
        assert_eq!(acknowledge_update(&message_id_update(77, 0)), None);
        assert_eq!(
            acknowledge_update(&message_update(12, peer_user(77), 90)),
            None
        );
    }

    #[test]
    fn failures_distinguish_preflight_flood_auth_and_post_wire_ambiguity() {
        let flood = Error::Rpc(RpcError::new(420, "SLOWMODE_WAIT", Some(0)));
        let failure = classify_failure(&flood, FailureStage::Invoke);
        assert_eq!(failure.retry_after_seconds, Some(1));
        assert!(!failure.uncertain);
        assert!(failure.transient);

        let auth = Error::Rpc(RpcError::new(401, "SESSION_REVOKED", None));
        let failure = classify_failure(&auth, FailureStage::Invoke);
        assert!(failure.authentication);
        assert!(!failure.uncertain);

        let duplicate = Error::Rpc(RpcError::new(400, "RANDOM_ID_DUPLICATE", None));
        let failure = classify_failure(&duplicate, FailureStage::Invoke);
        assert_eq!(failure.code, "RANDOM_ID_DUPLICATE");
        assert!(failure.uncertain);
        assert!(failure.transient);

        let server = Error::Rpc(RpcError::new(500, "INTERNAL", None));
        let failure = classify_failure(&server, FailureStage::Invoke);
        assert!(failure.uncertain);
        assert!(failure.transient);

        let rejected = Error::Rpc(RpcError::new(403, "CHAT_WRITE_FORBIDDEN", None));
        let failure = classify_failure(&rejected, FailureStage::Invoke);
        assert!(!failure.uncertain);
        assert!(!failure.transient);

        let preflight_duplicate = Error::Rpc(RpcError::new(400, "RANDOM_ID_DUPLICATE", None));
        let failure = classify_failure(&preflight_duplicate, FailureStage::Preflight);
        assert!(!failure.uncertain);
        let unavailable = Error::Io(std::io::Error::other("private transport details"));
        let failure = classify_failure(&unavailable, FailureStage::Preflight);
        assert!(!failure.uncertain);
        assert!(!failure.transient);
        let network = Error::Io(std::io::Error::from(std::io::ErrorKind::ConnectionRefused));
        assert!(classify_failure(&network, FailureStage::Preflight).transient);
        let lost_key = classify_failure(&Error::Transport(404), FailureStage::Invoke);
        assert!(lost_key.authentication && lost_key.uncertain && !lost_key.transient);
        assert!(!failure.message.contains("private transport details"));
        let wire_timeout = Error::Timeout;
        let failure = classify_failure(&wire_timeout, FailureStage::Invoke);
        assert!(failure.uncertain);
        assert!(failure.transient);
    }

    #[test]
    fn matching_message_date_requires_same_peer_and_message_id() {
        let response = updates(vec![
            message_id_update(44, 31),
            message_update(32, peer_user(77), 111),
            message_update(31, peer_user(78), 222),
        ]);
        let acknowledgement = parse_acknowledgement(&response, 44, &user_peer()).unwrap();
        assert_eq!(acknowledgement.message_id, 31);
        assert_eq!(acknowledgement.date, None);

        let group_response = updates(vec![
            message_id_update(44, 33),
            message_update(
                33,
                base::Peer::PeerChat(types::PeerChat { chat_id: 7 }),
                333,
            ),
        ]);
        let acknowledgement = parse_acknowledgement(&group_response, 44, &chat_peer(7)).unwrap();
        assert_eq!(acknowledgement.date, Some(333));

        let channel_peer = base::InputPeer::InputPeerChannel(Box::new(types::InputPeerChannel {
            channel_id: 9,
            access_hash: 10,
        }));
        let channel_response = updates(vec![
            message_id_update(44, 34),
            channel_message_update(
                34,
                base::Peer::PeerChannel(types::PeerChannel { channel_id: 9 }),
                444,
            ),
        ]);
        let acknowledgement = parse_acknowledgement(&channel_response, 44, &channel_peer).unwrap();
        assert_eq!(acknowledgement.message_id, 34);
        assert_eq!(acknowledgement.date, Some(444));
    }

    #[tokio::test]
    async fn total_deadline_covers_waits_outside_the_sdk_attempt_timeout() {
        let wire: Result<(), _> = super::bounded(
            std::future::pending(),
            std::time::Duration::from_millis(1),
            FailureStage::Invoke,
        )
        .await;
        let failure = wire.unwrap_err();
        assert!(failure.uncertain && failure.transient);
        let preflight: Result<(), _> = super::bounded(
            std::future::pending(),
            std::time::Duration::from_millis(1),
            FailureStage::Preflight,
        )
        .await;
        assert!(!preflight.unwrap_err().uncertain);
    }
}
