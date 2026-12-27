//! Device-local secret chats. No secret text or key material enters the cloud chat cache.
use super::{secret_crypto::*, secret_wire as wire};
use num_bigint::BigUint;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};
use subtle::ConstantTimeEq;
use vaegram::{
    raw::{base, functions::messages as rpc, types},
    Client,
};
use zeroize::Zeroizing;

pub(super) mod files;
mod files_read;
mod previews;
mod recovery;
mod rotation;
mod store;
mod timers;
pub use files::MAX_SIZE;
#[cfg(test)]
pub(crate) use previews::decode_preview_bytes;
use rotation::Rotation;
pub(crate) use store::{history_migration, migration, rotation_migration, timer_migration};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EncryptedChatState {
    Pending,
    Ready,
    Discarded,
}

/// Safe to expose to the presentation layer; excludes private and shared keys.
#[derive(Clone, Debug)]
pub struct SecretChat {
    pub chat_id: i64,
    pub user_id: i64,
    pub state: EncryptedChatState,
    pub originator: bool,
    pub read_only: bool,
    pub ttl: i32,
    /// Last 8 bytes of SHA-1 over the shared key; 0 while the chat is pending.
    pub key_fingerprint: i64,
}

#[derive(Clone)]
pub struct SecretMessage {
    pub(super) file: Option<Arc<files::Document>>,
    pub unavailable: bool,
    pub random_id: i64,
    pub outgoing: bool,
    pub text: String,
    pub ttl: i32,
    date: i32,
    deadline: Option<std::time::Instant>,
}

/// True when the message references a decryptable attachment.
impl SecretMessage {
    pub fn has_file(&self) -> bool {
        self.file.is_some() && !self.unavailable
    }
}

pub(super) enum History {
    Resend(wire::Resend),
    Timer(i32),
    Unchanged,
    Append(SecretMessage),
    Delete(std::collections::HashSet<i64>),
    Clear,
    Screenshot,
}

enum Outgoing<'a> {
    File(&'a files::Document, &'a base::InputEncryptedFile),
    Delete(i64),
    Clear,
    Gap(i32),
    Screenshot,
    Service,
    Timer(i32),
    Text(&'a str),
}

enum Exchange {
    Requested(Vec<u8>),
    Waiting(DhParams, BigUint),
    Ready(Zeroizing<Vec<u8>>),
}

struct Session {
    info: SecretChat,
    access_hash: i64,
    exchange: Exchange,
    rotation: Option<Rotation>,
    sent: i32,
    received: i32,
    ack: i32,
    // An interrupted RPC may already have reached Telegram. Never reuse its sequence.
    uncertain: bool,
    messages: VecDeque<SecretMessage>,
    pending_read: i32,
    retained: VecDeque<recovery::Envelope>,
    waiting: recovery::Waiting,
    // Transient service notices, e.g. the peer took a screenshot. Never persisted.
    notices: VecDeque<String>,
}

fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut buf = [0; N];
    getrandom::fill(&mut buf).map_err(|_| "Missing system entropy")?;
    Ok(buf)
}

fn valid_group(g: i32, p: &[u8]) -> bool {
    // Telegram's documented safe prime, also pinned by vaegram.
    const PRIME_HASH: [u8; 32] = [
        2, 248, 94, 118, 135, 252, 111, 51, 186, 103, 130, 38, 169, 99, 179, 200, 161, 145, 180,
        124, 137, 12, 243, 13, 235, 225, 124, 29, 98, 59, 90, 241,
    ];
    matches!(g, 3 | 4 | 5 | 7) && Sha256::digest(p)[..] == PRIME_HASH
}

fn shared(
    params: &DhParams,
    private: &BigUint,
    public: &[u8],
) -> Result<Zeroizing<Vec<u8>>, String> {
    validate_public(params, public)?;
    compute_shared_secret(params, private, public).map(Zeroizing::new)
}

fn validate_public(params: &DhParams, public: &[u8]) -> Result<(), String> {
    if public.len() > 256 {
        return Err("Invalid DH public key size".into());
    }
    let value = BigUint::from_bytes_be(public);
    let margin = BigUint::from(1u8) << 1984usize;
    if value <= margin || value >= BigUint::from_bytes_be(&params.p) - margin {
        return Err("Invalid DH public key".into());
    }
    Ok(())
}

impl Session {
    fn new(id: i32, user_id: i64, access_hash: i64, exchange: Exchange) -> Self {
        let originator = matches!(exchange, Exchange::Waiting(..));
        let info = SecretChat {
            chat_id: id.into(),
            user_id,
            state: EncryptedChatState::Pending,
            originator,
            read_only: false,
            ttl: 0,
            key_fingerprint: 0,
        };
        Self {
            info,
            access_hash,
            exchange,
            rotation: None,
            sent: i32::from(originator),
            received: i32::from(!originator),
            ack: i32::from(originator),
            uncertain: false,
            messages: VecDeque::new(),
            pending_read: 0,
            retained: VecDeque::new(),
            waiting: recovery::Waiting::default(),
            notices: VecDeque::new(),
        }
    }
    fn peer(&self) -> base::InputEncryptedChat {
        base::InputEncryptedChat::InputEncryptedChat(Box::new(types::InputEncryptedChat {
            chat_id: self.info.chat_id as i32,
            access_hash: self.access_hash,
        }))
    }
    fn activate(
        &mut self,
        key: Zeroizing<Vec<u8>>,
        chat: &types::EncryptedChat,
        params: &DhParams,
    ) -> Result<(), String> {
        let peer = if self.info.originator {
            chat.participant_id
        } else {
            chat.admin_id
        };
        if i64::from(chat.id) != self.info.chat_id
            || peer != self.info.user_id
            || key_fingerprint(&key) != chat.key_fingerprint
        {
            return Err("Secret chat identity or fingerprint mismatch".into());
        }
        self.rotation = Some(Rotation::new(params, &key));
        self.access_hash = chat.access_hash;
        self.exchange = Exchange::Ready(key);
        self.info.state = EncryptedChatState::Ready;
        self.info.key_fingerprint = chat.key_fingerprint;
        Ok(())
    }
    fn key(&self) -> Result<&[u8], String> {
        match &self.exchange {
            Exchange::Ready(key) => Ok(key),
            _ => Err("Secret chat is pending".into()),
        }
    }
    fn outbound(&self) -> Result<&Rotation, String> {
        if self.uncertain {
            return Err(
                "Delivery is uncertain. End this chat and start a new one before sending again."
                    .into(),
            );
        }
        self.rotation.as_ref().ok_or_else(|| {
            "This chat is read-only. Start a new secret chat to send messages.".into()
        })
    }
    fn direction(&self, outgoing: bool) -> Direction {
        if self.info.originator == outgoing {
            Direction::Originator
        } else {
            Direction::Peer
        }
    }
    fn encrypt(&self, payload: &[u8]) -> Result<Vec<u8>, String> {
        let key = self.key()?;
        let mut raw = (payload.len() as u32).to_le_bytes().to_vec();
        raw.extend(payload);
        let start = raw.len();
        raw.resize((start + 12).next_multiple_of(16), 0);
        getrandom::fill(&mut raw[start..]).map_err(|_| "Missing system entropy")?;
        let keys = derive_message_keys(key, &raw, self.direction(true));
        let mut data = key_fingerprint(key).to_le_bytes().to_vec();
        data.extend(keys.msg_key);
        data.extend(aes_ige_encrypt(&raw, &keys.aes_key, &keys.aes_iv)?);
        Ok(data)
    }
    fn authenticate(&self, data: &[u8]) -> Result<(Zeroizing<Vec<u8>>, bool), String> {
        if !(40..=1048576).contains(&data.len()) {
            return Err("Invalid encrypted envelope".into());
        }
        let current = self.key()?;
        let alternate = data[..8] != key_fingerprint(current).to_le_bytes();
        let key = if alternate {
            self.rotation
                .as_ref()
                .and_then(Rotation::alternate)
                .filter(|key| data[..8] == key_fingerprint(key).to_le_bytes())
                .ok_or("Unknown secret key")?
        } else {
            current
        };
        let mut msg = [0; 16];
        msg.copy_from_slice(&data[8..24]);
        let direction = self.direction(false);
        let (aes, iv) = derive_aes_from_msg_key(key, &msg, direction);
        let mut raw = Zeroizing::new(aes_ige_decrypt(&data[24..], &aes, &iv)?);
        if !bool::from(compute_msg_key(key, &raw, direction).ct_eq(&msg)) {
            return Err("Secret message authentication failed".into());
        }
        let mut length = [0; 4];
        length.copy_from_slice(&raw[..4]);
        let len = u32::from_le_bytes(length) as usize;
        if len % 4 != 0 || !(12..=1024).contains(&(raw.len() - 4).saturating_sub(len)) {
            return Err("Invalid secret message padding".into());
        }
        raw.truncate(4 + len);
        Ok((raw, alternate))
    }

    #[cfg(test)]
    fn receive(&mut self, data: &[u8]) -> Result<History, String> {
        let (raw, alternate) = self.authenticate(data)?;
        self.accept_payload(&raw[4..], alternate)
    }

    fn accept_payload(&mut self, payload: &[u8], alternate: bool) -> Result<History, String> {
        let (ack, change, action) = wire::decode(payload, self.received, self.sent, self.ack)?;
        if let Some(rotation) = &mut self.rotation {
            rotation.incoming(&mut self.exchange, alternate, action)?;
        }
        self.received = self.received.checked_add(2).ok_or("Sequence exhausted")?;
        self.ack = ack;
        if let History::Timer(ttl) = &change {
            self.info.ttl = *ttl;
        }
        Ok(change)
    }

    fn apply_history(&mut self, change: History) {
        self.prune_retained(&change);
        match change {
            History::Unchanged | History::Timer(_) | History::Resend(_) => (),
            History::Screenshot => {
                self.notices.push_back("Took a screenshot".into());
                if self.notices.len() > 8 {
                    self.notices.pop_front();
                }
            }
            History::Append(m) => self.record(m),
            History::Delete(ids) => self.messages.retain(|m| !ids.contains(&m.random_id)),
            History::Clear => self.messages.clear(),
        }
    }
    fn record(&mut self, message: SecretMessage) {
        if self.messages.len() == 256 {
            if let Some(old) = self.messages.pop_front() {
                if old.outgoing && old.ttl > 0 {
                    self.forget_text(old.random_id);
                }
            }
        }
        self.messages.push_back(message);
    }
}

#[derive(Clone)]
pub struct SecretChatManager {
    client: Client,
    store: store::Store,
    sessions: Arc<Mutex<HashMap<i64, Session>>>,
    // Serialize lifecycle updates with RPC replies, including early acceptance.
    operations: Arc<tokio::sync::Mutex<()>>,
    transfer: Arc<tokio::sync::Mutex<()>>,
    pub(super) previews: Arc<previews::Previews>,
}

impl SecretChatManager {
    pub(super) async fn restore(
        client: Client,
        pool: &sqlx::SqlitePool,
        account: &str,
    ) -> Result<Self, String> {
        let (store, sessions) = store::Store::open(pool, account).await?;
        Ok(Self {
            client,
            store,
            sessions: Arc::new(Mutex::new(sessions)),
            operations: Arc::default(),
            transfer: Arc::default(),
            previews: Arc::default(),
        })
    }

    // The operations mutex serializes publishers. Reuse the in-memory history,
    // which may contain more entries than the persistent checkpoint.
    async fn publish(
        &self,
        mut staged: Session,
        change: History,
        sent: Option<recovery::Envelope>,
    ) -> Result<(), String> {
        self.store
            .commit(store::Record::from(&staged), &change)
            .await?;
        let mut sessions = self.sessions();
        let live = sessions
            .get_mut(&staged.info.chat_id)
            .ok_or("Chat closed")?;
        staged.messages = std::mem::take(&mut live.messages);
        staged.pending_read = live.pending_read;
        staged.retained = std::mem::take(&mut live.retained);
        staged.waiting = std::mem::take(&mut live.waiting);
        staged.waiting.advance(staged.received);
        if let Some(envelope) = sent {
            staged.remember(envelope);
        }
        staged.apply_history(change);
        *live = staged;
        Ok(())
    }

    async fn remove(&self, id: i64) -> Result<(), String> {
        self.store.remove(id).await?;
        self.sessions().remove(&id);
        Ok(())
    }
    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Session>> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn list_chats(&self) -> Vec<SecretChat> {
        self.sessions().values().map(|s| s.info.clone()).collect()
    }
    pub fn get_chat(&self, id: i64) -> Option<SecretChat> {
        self.sessions().get(&id).map(|s| s.info.clone())
    }
    pub fn messages(&self, id: i64) -> Vec<SecretMessage> {
        self.visible_messages(id, false)
    }

    /// Prewarm previews for a visible chat; the UI timer picks up results.
    pub fn warm_previews(&self, account: &str, chat: i64) {
        previews::refresh(self, account, chat);
    }

    /// Cached decoded preview for one attachment.
    pub fn preview(&self, account: &str, chat: i64, target: i64) -> Option<previews::Decoded> {
        self.previews.peek(account, chat, target)
    }

    /// Latest transient service notice for a chat, e.g. the peer took a screenshot.
    pub fn latest_notice(&self, chat: i64) -> Option<String> {
        self.sessions().get(&chat)?.notices.back().cloned()
    }
    async fn keys(&self) -> Result<(DhParams, BigUint, Vec<u8>), String> {
        let response = self
            .client
            .invoke(&rpc::GetDhConfig {
                version: 0,
                random_length: 256,
            })
            .await
            .map_err(|e| e.to_string())?;
        let base::messages::DhConfig::DhConfig(c) = response else {
            return Err("Missing Telegram DH config".into());
        };
        if c.random.len() != 256 || !valid_group(c.g, &c.p) {
            return Err("Unsupported Telegram DH configuration".into());
        }
        let params = DhParams {
            g: c.g,
            p: c.p,
            random: c.random,
        };
        let private = generate_private_key(&params.random)?;
        let public = compute_public_key(&params, &private)?;
        Ok((params, private, public))
    }

    pub async fn request_chat(&self, user_id: i64) -> Result<(SecretChat, i32), String> {
        let base::InputPeer::InputPeerUser(user) = self
            .client
            .resolve_peer(user_id)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Err("Select a Telegram user".into());
        };
        let (params, private, g_a) = self.keys().await?;
        let random_id = i32::from_le_bytes(random()?);
        let _guard = self.operations.lock().await;
        let response = self
            .client
            .invoke(&rpc::RequestEncryption {
                user_id: base::InputUser::InputUser(Box::new(types::InputUser {
                    user_id: user.user_id,
                    access_hash: user.access_hash,
                })),
                random_id,
                g_a,
            })
            .await
            .map_err(|e| e.to_string())?;
        let base::EncryptedChat::EncryptedChatWaiting(chat) = response else {
            return Err("Unexpected secret request response".into());
        };
        if chat.participant_id != user_id {
            return Err("Unexpected secret chat participant".into());
        }
        let session = Session::new(
            chat.id,
            user_id,
            chat.access_hash,
            Exchange::Waiting(params, private),
        );
        let info = session.info.clone();
        self.store.save(store::Record::from(&session)).await?;
        self.sessions().insert(info.chat_id, session);
        Ok((info, random_id))
    }

    pub async fn accept_chat(&self, id: i64) -> Result<SecretChat, String> {
        let _guard = self.operations.lock().await;
        let (peer, public) = {
            let sessions = self.sessions();
            let s = sessions.get(&id).ok_or("Unknown request")?;
            let Exchange::Requested(public) = &s.exchange else {
                return Err("No incoming request".into());
            };
            (s.peer(), public.clone())
        };
        let (params, private, g_b) = self.keys().await?;
        let key = shared(&params, &private, &public)?;
        let response = self
            .client
            .invoke(&rpc::AcceptEncryption {
                peer,
                g_b,
                key_fingerprint: key_fingerprint(&key),
            })
            .await
            .map_err(|e| e.to_string())?;
        let base::EncryptedChat::EncryptedChat(chat) = response else {
            return Err("Unexpected secret acceptance response".into());
        };
        self.sessions()
            .get_mut(&id)
            .ok_or("Unknown request")?
            .activate(key, &chat, &params)?;
        self.send(id, Outgoing::Service).await?;
        self.get_chat(id).ok_or_else(|| "Chat closed".into())
    }

    pub async fn send_message(&self, id: i64, text: &str) -> Result<i64, String> {
        let _guard = self.operations.lock().await;
        self.maintain(id).await?;
        let result = self.send(id, Outgoing::Text(text)).await?;
        self.try_maintain(id).await;
        Ok(result)
    }

    // Caller holds operations. A due request or a saved response precedes text.
    async fn maintain(&self, id: i64) -> Result<(), String> {
        let pending = {
            let mut sessions = self.sessions();
            let s = sessions.get_mut(&id).ok_or("Chat closed")?;
            if s.uncertain {
                return Ok(());
            }
            let Some(rotation) = &mut s.rotation else {
                return Ok(());
            };
            rotation.start(rotation::now())?;
            rotation.queued().is_some()
        };
        if pending {
            self.send(id, Outgoing::Service).await?;
        }
        Ok(())
    }

    async fn try_maintain(&self, id: i64) {
        if self.maintain(id).await.is_err() {
            eprintln!("[telegram] Secret chat key exchange could not advance");
        }
    }

    pub(super) async fn maintain_keys(&self) {
        let ids: Vec<_> = self
            .sessions()
            .iter()
            .filter_map(|(&id, s)| {
                s.rotation
                    .as_ref()
                    .filter(|r| !s.uncertain && (r.due(rotation::now()) || r.queued().is_some()))
                    .map(|_| id)
            })
            .collect();
        for id in ids {
            let _guard = self.operations.lock().await;
            self.try_maintain(id).await;
        }
    }
    pub async fn set_timer(&self, id: i64, seconds: i32) -> Result<(), String> {
        let _guard = self.operations.lock().await;
        self.maintain(id).await?;
        self.send(id, Outgoing::Timer(seconds)).await?;
        self.try_maintain(id).await;
        Ok(())
    }

    /// Delete a sent or received secret text and request deletion on the peer.
    /// Returns an error for stale targets, unavailable storage or unconfirmed delivery.
    pub async fn delete_message(&self, id: i64, target: i64) -> Result<(), String> {
        let _guard = self.operations.lock().await;
        self.maintain(id).await?;
        self.send(id, Outgoing::Delete(target)).await.map(|_| ())
    }

    /// Clear both directions without closing the chat. Peer delivery can fail after local removal.
    pub async fn clear_history(&self, id: i64) -> Result<(), String> {
        let _guard = self.operations.lock().await;
        self.maintain(id).await?;
        self.send(id, Outgoing::Clear).await.map(|_| ())
    }

    /// Tell the peer that a screenshot of this chat was taken.
    pub async fn notify_screenshot(&self, id: i64) -> Result<(), String> {
        let _guard = self.operations.lock().await;
        self.maintain(id).await?;
        self.send(id, Outgoing::Screenshot).await.map(|_| ())
    }

    /// Evict a deleted message's decrypted preview from memory.
    pub fn forget_preview(&self, chat: i64, target: i64) {
        self.previews.remove(&self.store.account(), chat, target);
    }

    /// Evict every decrypted preview in a cleared or removed chat.
    pub fn forget_chat_previews(&self, chat: i64) {
        self.previews.clear_chat(&self.store.account(), chat);
    }

    async fn send(&self, id: i64, outgoing: Outgoing<'_>) -> Result<i64, String> {
        let random_id = i64::from_le_bytes(random()?);
        let (peer, data, next, mut staged) = {
            let sessions = self.sessions();
            let s = sessions.get(&id).ok_or("Unknown secret chat")?;
            let rotation = s.outbound()?;
            let payload = if let Some(action) = rotation.queued() {
                if !matches!(outgoing, Outgoing::Service) {
                    return Err("Key exchange response pending".into());
                }
                wire::encode_key(random_id, s.received, s.sent, &action)?
            } else {
                match outgoing {
                    Outgoing::File(doc, _) => {
                        files::check_timer(s.info.ttl)?;
                        wire::encode_document(random_id, s.received, s.sent, doc, s.info.ttl)?
                    }
                    Outgoing::Delete(target) => {
                        if !s
                            .messages
                            .iter()
                            .any(|m| m.random_id == target && m.remaining() != Some(0))
                        {
                            return Err("Secret message no longer available".into());
                        }
                        wire::encode_deletion(random_id, s.received, s.sent, Some(target))?
                    }
                    Outgoing::Clear => wire::encode_deletion(random_id, s.received, s.sent, None)?,
                    Outgoing::Gap(queued) => {
                        wire::encode_resend(random_id, s.received, s.sent, queued)?
                    }
                    Outgoing::Screenshot => wire::encode_screenshot(random_id, s.received, s.sent)?,
                    Outgoing::Service => wire::encode(random_id, s.received, s.sent, None)?,
                    Outgoing::Timer(ttl) => wire::encode_timer(random_id, s.received, s.sent, ttl)?,
                    Outgoing::Text(text) => wire::encode_with_ttl(
                        random_id,
                        s.received,
                        s.sent,
                        Some(text),
                        s.info.ttl,
                    )?,
                }
            };
            (
                s.peer(),
                s.encrypt(&payload)?,
                s.sent.checked_add(2).ok_or("Sequence exhausted")?,
                store::Record::from(s).restore()?,
            )
        };
        let replacement = if matches!(outgoing, Outgoing::Text(_) | Outgoing::File(..)) {
            Some(staged.deletion_replacement(random_id, staged.sent)?)
        } else {
            None
        };
        // Commit local removal with the uncertain-send guard. A failed RPC must
        // never make a deleted body available to a later resend request.
        let removal = match outgoing {
            Outgoing::Delete(target) => History::Delete([target].into()),
            Outgoing::Clear => History::Clear,
            _ => History::Unchanged,
        };
        self.sessions().get_mut(&id).ok_or("Chat closed")?.uncertain = true;
        staged.uncertain = true;
        if let Err(error) = self
            .store
            .commit(store::Record::from(&staged), &removal)
            .await
        {
            if let Some(s) = self.sessions().get_mut(&id) {
                s.uncertain = false;
            }
            return Err(error);
        }
        let deleting = matches!(outgoing, Outgoing::Delete(_) | Outgoing::Clear);
        if deleting {
            self.sessions()
                .get_mut(&id)
                .ok_or("Chat closed")?
                .apply_history(removal);
        }
        let mut envelope = recovery::Envelope {
            file: None,
            replacement,
            seq: staged.sent,
            random_id,
            service: !matches!(outgoing, Outgoing::Text(_) | Outgoing::File(..)),
            data: data.clone(),
        };
        let response = if let Outgoing::File(_, file) = outgoing {
            self.client
                .invoke(&rpc::SendEncryptedFile {
                    silent: false,
                    peer,
                    random_id,
                    data,
                    file: file.clone(),
                })
                .await
                .map_err(|_| "Encrypted file delivery uncertain")?
        } else if matches!(outgoing, Outgoing::Text(_)) {
            self.client
                .invoke(&rpc::SendEncrypted {
                    silent: false,
                    peer,
                    random_id,
                    data,
                })
                .await
                .map_err(|e| e.to_string())?
        } else {
            self.client
                .invoke(&rpc::SendEncryptedService {
                    peer,
                    random_id,
                    data,
                })
                .await
                .map_err(|e| {
                    if deleting {
                        "Removed locally. Deletion on the other device is unconfirmed.".to_owned()
                    } else {
                        e.to_string()
                    }
                })?
        };
        staged.sent = next;
        staged.uncertain = false;
        staged
            .rotation
            .as_mut()
            .ok_or("Missing rotation state")?
            .confirmed(&mut staged.exchange)?;
        let change = match outgoing {
            Outgoing::File(doc, _) => {
                let base::messages::SentEncryptedMessage::SentEncryptedFile(result) = response
                else {
                    return Err("Missing encrypted file confirmation".into());
                };
                let mut message = SecretMessage::new(
                    random_id,
                    true,
                    String::new(),
                    staged.info.ttl,
                    result.date,
                );
                message.file = Some(Arc::new(doc.clone()));
                message.bind_file(files::reference(&result.file));
                envelope.file = message.file.as_ref().and_then(|d| d.remote.clone());
                if envelope.file.is_none() {
                    return Err("Invalid encrypted file confirmation".into());
                }
                History::Append(message)
            }
            Outgoing::Text(text) => {
                let date = match response {
                    base::messages::SentEncryptedMessage::SentEncryptedMessage(m) => m.date,
                    base::messages::SentEncryptedMessage::SentEncryptedFile(m) => m.date,
                };
                History::Append(SecretMessage::new(
                    random_id,
                    true,
                    text.to_owned(),
                    staged.info.ttl,
                    date,
                ))
            }
            Outgoing::Timer(ttl) => {
                staged.info.ttl = ttl;
                History::Timer(ttl)
            }
            Outgoing::Delete(_)
            | Outgoing::Clear
            | Outgoing::Gap(_)
            | Outgoing::Screenshot
            | Outgoing::Service => History::Unchanged,
        };
        self.publish(staged, change, Some(envelope)).await?;
        Ok(random_id)
    }
    pub async fn discard_chat(&self, id: i64) -> Result<(), String> {
        let _guard = self.operations.lock().await;
        self.discard_locked(id).await
    }

    async fn discard_locked(&self, id: i64) -> Result<(), String> {
        if !self.sessions().contains_key(&id) {
            return Err("Unknown secret chat".into());
        }
        if !self
            .client
            .invoke(&rpc::DiscardEncryption {
                delete_history: false,
                chat_id: i32::try_from(id).map_err(|_| "Invalid chat ID")?,
            })
            .await
            .map_err(|e| e.to_string())?
        {
            return Err("Discard was not confirmed".into());
        }
        self.remove(id).await
    }

    pub(super) async fn update(&self, update: &base::Update) -> Result<(), String> {
        let _guard = self.operations.lock().await;
        match update {
            base::Update::UpdateEncryption(u) => match &u.chat {
                base::EncryptedChat::EncryptedChatRequested(c) => {
                    if !self.sessions().contains_key(&i64::from(c.id)) {
                        let session = Session::new(
                            c.id,
                            c.admin_id,
                            c.access_hash,
                            Exchange::Requested(c.g_a.clone()),
                        );
                        self.store.save(store::Record::from(&session)).await?;
                        self.sessions().insert(c.id.into(), session);
                    }
                }
                base::EncryptedChat::EncryptedChat(c) => {
                    let id = i64::from(c.id);
                    {
                        let mut sessions = self.sessions();
                        let Some(s) = sessions.get_mut(&id) else {
                            return Ok(());
                        };
                        let Exchange::Waiting(params, private) = &s.exchange else {
                            return Ok(());
                        };
                        let key = shared(params, private, &c.g_a_or_b)?;
                        let group = DhParams {
                            g: params.g,
                            p: params.p.clone(),
                            random: vec![],
                        };
                        s.activate(key, c, &group)?;
                    }
                    self.send(id, Outgoing::Service).await?;
                }
                base::EncryptedChat::EncryptedChatDiscarded(c) => {
                    self.remove(c.id.into()).await?;
                }
                _ => {}
            },
            base::Update::UpdateEncryptedMessagesRead(u) => {
                if let Some(s) = self.sessions().get_mut(&i64::from(u.chat_id)) {
                    s.peer_read(
                        u.max_date,
                        u.date,
                        rotation::now(),
                        std::time::Instant::now(),
                    );
                }
            }
            base::Update::UpdateNewEncryptedMessage(u) => {
                let (id, data, date, file) = match &u.message {
                    base::EncryptedMessage::EncryptedMessage(m) => {
                        (m.chat_id, &m.bytes, m.date, files::reference(&m.file))
                    }
                    base::EncryptedMessage::EncryptedMessageService(m) => {
                        (m.chat_id, &m.bytes, m.date, None)
                    }
                };
                self.receive_ordered(i64::from(id), data, date, file)
                    .await?;
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn activation_requires_matching_peer_and_fingerprint() {
        let mut session = Session::new(7, 2, 0, Exchange::Requested(vec![]));
        let key = Zeroizing::new((0..=255u8).collect::<Vec<_>>());
        let mut chat = types::EncryptedChat {
            id: 7,
            access_hash: 4,
            date: 0,
            admin_id: 2,
            participant_id: 1,
            g_a_or_b: vec![],
            key_fingerprint: 0,
        };
        let params = DhParams {
            g: 3,
            p: vec![],
            random: vec![],
        };
        assert!(session.activate(key.clone(), &chat, &params).is_err());
        chat.key_fingerprint = key_fingerprint(&key);
        chat.admin_id = 3;
        assert!(session.activate(key.clone(), &chat, &params).is_err());
        assert!(session.key().is_err());
        chat.admin_id = 2;
        session.activate(key, &chat, &params).unwrap();
        assert_eq!(session.info.state, EncryptedChatState::Ready);
        assert_eq!(session.access_hash, 4);
    }

    #[test]
    fn authenticated_text_between_peers() {
        let mut sender = Session::new(
            7,
            1,
            0,
            Exchange::Waiting(
                DhParams {
                    p: vec![],
                    g: 3,
                    random: vec![],
                },
                BigUint::from(1u8),
            ),
        );
        let mut receiver = Session::new(7, 2, 0, Exchange::Requested(vec![]));
        assert!(sender.encrypt(b"pending").is_err());
        for s in [&mut sender, &mut receiver] {
            s.exchange = Exchange::Ready(Zeroizing::new((0..=255u8).collect()));
        }
        let payload = wire::encode(42, 0, 1, Some("hello")).unwrap();
        let mut data = sender.encrypt(&payload).unwrap();
        for i in [0, 8, 24] {
            data[i] ^= 1;
            assert!(receiver.receive(&data).is_err());
            data[i] ^= 1;
        }
        assert!(sender.receive(&data).is_err());
        let change = receiver.receive(&data).unwrap();
        receiver.apply_history(change);
        assert_eq!(receiver.messages[0].text, "hello");
        assert!(receiver.receive(&data).is_err());
        receiver.record(SecretMessage::new(43, true, "keep".into(), 0, 0));
        for (seq, words) in [
            (3, vec![0x65614304_u32, 0x1cb5c415, 2, 42, 0, 42, 0]),
            (5, vec![0x6719e45c]),
        ] {
            let mut payload = wire::encode(99, 0, seq, None).unwrap();
            payload.truncate(payload.len() - 8);
            payload.extend(words.into_iter().flat_map(u32::to_le_bytes));
            let mut encrypted = sender.encrypt(&payload).unwrap();
            encrypted[24] ^= 1;
            assert!(receiver.receive(&encrypted).is_err());
            assert_eq!(receiver.received, seq);
            encrypted[24] ^= 1;
            let change = receiver.receive(&encrypted).unwrap();
            receiver.apply_history(change);
            assert!(receiver.receive(&encrypted).is_err());
            if seq == 3 {
                assert_eq!(receiver.messages.len(), 1);
                assert_eq!(receiver.messages[0].random_id, 43);
            } else {
                assert!(receiver.messages.is_empty());
            }
        }
    }
}
