//! Session-only ciphertext queues. Never include these in store::Record.
use super::{rpc, store, wire, wire::Resend, History, Outgoing, SecretChatManager, Session};
use std::collections::BTreeMap;

#[cfg(test)]
mod tests;

const LIMIT: usize = 128;

#[derive(Default)]
pub(super) struct Waiting {
    packets: BTreeMap<i32, Pending>,
    requested_until: i32,
}

#[derive(Clone)]
struct Pending {
    file: Option<super::types::EncryptedFile>,
    data: Vec<u8>,
    date: i32,
    handled: bool,
}

impl Waiting {
    fn insert(&mut self, seq: i32, data: &[u8], date: i32) -> Result<(), String> {
        if self.packets.contains_key(&seq) {
            return Ok(());
        }
        if self.packets.len() >= LIMIT
            || data.len() + self.packets.values().map(|p| p.data.len()).sum::<usize>()
                > 8 * 1024 * 1024
        {
            return Err("Secret message waiting queue full".into());
        }
        self.packets.insert(
            seq,
            Pending {
                file: None,
                data: data.to_vec(),
                date,
                handled: false,
            },
        );
        Ok(())
    }
    fn ready(&self, next: i32) -> Option<&Pending> {
        self.packets.get(&next)
    }
    fn gap(&self, next: i32) -> Option<i32> {
        let first = *self.packets.keys().next()?;
        (next >= self.requested_until && next < first).then_some(first)
    }
    pub(super) fn advance(&mut self, next: i32) {
        self.packets.retain(|seq, _| *seq >= next);
    }
}

#[derive(Clone)]
pub(super) struct Envelope {
    pub file: Option<super::types::EncryptedFile>,
    pub seq: i32,
    pub random_id: i64,
    pub service: bool,
    // Prepared with the original key and counters, even if keys rotate before deletion.
    pub replacement: Option<Vec<u8>>,
    pub data: Vec<u8>,
}

impl Session {
    pub(super) fn deletion_replacement(&self, id: i64, seq: i32) -> Result<Vec<u8>, String> {
        self.encrypt(&wire::encode_deletion(id, self.received, seq, Some(id))?)
    }
    pub(super) fn remember(&mut self, packet: Envelope) {
        if self.retained.len() == LIMIT {
            self.retained.pop_front();
        }
        self.retained.push_back(packet);
    }

    pub(super) fn forget_text(&mut self, id: i64) {
        self.retained.retain(|e| e.service || e.random_id != id);
    }

    pub(super) fn prune_retained(&mut self, change: &History) {
        self.retained.retain_mut(|e| {
            if e.seq < self.ack {
                return false;
            }
            let deleted = match change {
                History::Delete(ids) => ids.contains(&e.random_id),
                History::Clear => true,
                _ => false,
            };
            if deleted && !e.service {
                let Some(replacement) = e.replacement.take() else {
                    return false;
                };
                e.data = replacement;
                e.file = None;
                e.service = true;
            }
            true
        });
    }

    // Sequence numbers are unique and ordered. Count the bounded cache first so
    // even a very large request cannot trigger unbounded work or partial replay.
    fn can_resend(&self, range: Resend) -> bool {
        let start = range.start.max(self.ack);
        start > range.end
            || self
                .retained
                .iter()
                .filter(|e| (start..=range.end).contains(&e.seq))
                .count()
                == ((range.end - start) / 2) as usize + 1
    }
}

impl SecretChatManager {
    // Caller holds operations. Only process a future resend immediately; all other
    // actions wait for their turn, including changes to keys and read timers.
    pub(super) async fn receive_ordered(
        &self,
        id: i64,
        data: &[u8],
        date: i32,
        file: Option<super::types::EncryptedFile>,
    ) -> Result<(), String> {
        let mut packet = Pending {
            file,
            data: data.to_vec(),
            date,
            handled: false,
        };
        loop {
            let Some(record) = self.sessions().get(&id).map(store::Record::from) else {
                return Ok(());
            };
            let mut incoming = record.restore()?;
            let (raw, alternate) = incoming.authenticate(&packet.data)?;
            let payload = &raw[4..];
            let seq = wire::sequence(payload)?;
            if seq < 0 || seq % 2 != incoming.received % 2 || seq.checked_add(2).is_none() {
                return Err("Invalid secret sequence".into());
            }
            if seq < incoming.received {
                return Ok(());
            }
            if seq > incoming.received {
                let (ack, change, _) = wire::decode(payload, seq, incoming.sent, incoming.ack)?;
                let handled = {
                    let mut sessions = self.sessions();
                    let q = &mut sessions.get_mut(&id).ok_or("Chat closed")?.waiting;
                    if q.ready(seq).is_none() {
                        q.insert(seq, &packet.data, packet.date)?;
                        q.packets.get_mut(&seq).ok_or("Missing queued packet")?.file =
                            packet.file.clone();
                    }
                    let saved = q.ready(seq).ok_or("Missing queued packet")?;
                    if saved.data != packet.data {
                        return Err("Conflicting secret sequence".into());
                    }
                    saved.handled
                };
                if let History::Resend(range) = change {
                    if !handled {
                        if !self.resend(id, range, ack).await? {
                            return self.discard_locked(id).await;
                        }
                        self.sessions()
                            .get_mut(&id)
                            .and_then(|s| s.waiting.packets.get_mut(&seq))
                            .ok_or("Missing queued packet")?
                            .handled = true;
                    }
                }
                break;
            }
            let mut change = incoming.accept_payload(payload, alternate)?;
            if let History::Append(m) = &mut change {
                m.date = packet.date;
                m.bind_file(packet.file.take());
            }
            if let History::Resend(range) = &change {
                if !packet.handled && !self.resend(id, *range, incoming.ack).await? {
                    return self.discard_locked(id).await;
                }
            }
            self.publish(incoming, change, None).await?;
            self.try_maintain(id).await;
            let next = self
                .sessions()
                .get(&id)
                .and_then(|s| s.waiting.ready(s.received))
                .cloned();
            let Some(next) = next else { break };
            packet = next;
        }
        let gap = self
            .sessions()
            .get(&id)
            .and_then(|s| s.waiting.gap(s.received));
        if let Some(first) = gap {
            self.maintain(id).await?;
            self.send(id, Outgoing::Gap(first)).await?;
            self.sessions()
                .get_mut(&id)
                .ok_or("Chat closed")?
                .waiting
                .requested_until = first;
        }
        Ok(())
    }

    // Called under operations. Expiry can still remove text while an RPC is pending.
    pub(super) async fn resend(
        &self,
        id: i64,
        mut range: Resend,
        ack: i32,
    ) -> Result<bool, String> {
        range.start = range.start.max(ack);
        if range.start > range.end {
            return Ok(true);
        }
        if !self
            .sessions()
            .get(&id)
            .ok_or("Chat closed")?
            .can_resend(range)
        {
            return Ok(false);
        }
        for seq in (range.start..=range.end).step_by(2) {
            let (peer, packet) = {
                let mut sessions = self.sessions();
                let s = sessions.get_mut(&id).ok_or("Chat closed")?;
                s.expire(std::time::Instant::now());
                let Some(e) = s.retained.iter().find(|e| e.seq == seq) else {
                    return Ok(false);
                };
                (s.peer(), e.clone())
            };
            let Envelope {
                random_id,
                data,
                service,
                ..
            } = packet;
            if let Some(file) = packet.file {
                self.client
                    .invoke(&rpc::SendEncryptedFile {
                        silent: false,
                        peer,
                        random_id,
                        data,
                        file: super::base::InputEncryptedFile::InputEncryptedFile(Box::new(
                            super::types::InputEncryptedFile {
                                id: file.id,
                                access_hash: file.access_hash,
                            },
                        )),
                    })
                    .await
                    .map_err(|_| "Encrypted file resend failed")?;
            } else if service {
                self.client
                    .invoke(&rpc::SendEncryptedService {
                        peer,
                        random_id,
                        data,
                    })
                    .await
                    .map_err(|e| e.to_string())?;
            } else {
                self.client
                    .invoke(&rpc::SendEncrypted {
                        silent: false,
                        peer,
                        random_id,
                        data,
                    })
                    .await
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(true)
    }
}
