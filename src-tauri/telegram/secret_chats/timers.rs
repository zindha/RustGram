//! Timed bodies, deadlines and read-receipt retries are session-only.
use super::{rpc, SecretChatManager, SecretMessage, Session};
use std::time::{Duration, Instant};

#[cfg(test)]
mod tests;

impl SecretMessage {
    pub(in crate::telegram) fn new(
        random_id: i64,
        outgoing: bool,
        text: String,
        ttl: i32,
        date: i32,
    ) -> Self {
        Self {
            file: None,
            unavailable: false,
            random_id,
            outgoing,
            text,
            ttl,
            date,
            deadline: None,
        }
    }

    /// Seconds rounded up for the countdown. None until the message is read.
    pub fn remaining(&self) -> Option<u64> {
        let left = self.deadline?.saturating_duration_since(Instant::now());
        Some(left.as_secs() + u64::from(left.subsec_nanos() != 0))
    }
}

impl Session {
    pub(super) fn expire(&mut self, now: Instant) -> Vec<i64> {
        let mut expired = Vec::new();
        self.messages.retain(|m| {
            let keep = m.deadline.is_none_or(|end| end > now);
            if !keep {
                expired.push(m.random_id);
                if m.outgoing {
                    self.retained
                        .retain(|e| e.service || e.random_id != m.random_id);
                }
            }
            keep
        });
        expired
    }

    fn view(&mut self, focused: bool, now: Instant) -> Vec<SecretMessage> {
        self.expire(now);
        let mut visible = Vec::new();
        for m in &mut self.messages {
            if !m.outgoing && m.ttl > 0 && m.deadline.is_none() {
                if !focused {
                    continue;
                }
                m.deadline = Some(now + Duration::from_secs(m.ttl as u64));
                self.pending_read = self.pending_read.max(m.date);
            }
            visible.push(m.clone());
        }
        visible
    }

    pub(super) fn peer_read(&mut self, max_date: i32, read_date: i32, wall: i64, now: Instant) {
        if read_date <= 0 || max_date <= 0 {
            return;
        }
        let delay = wall.saturating_sub(i64::from(read_date)).max(0);
        for m in &mut self.messages {
            if m.outgoing && m.ttl > 0 && m.date > 0 && m.date <= max_date {
                let remaining = (i64::from(m.ttl) - delay).max(0) as u64;
                let end = now + Duration::from_secs(remaining);
                m.deadline = Some(m.deadline.map_or(end, |old| old.min(end)));
            }
        }
        self.expire(now);
    }
}

impl SecretChatManager {
    /// Only the visible, unlocked foreground chat may start incoming timers.
    pub fn visible_messages(&self, id: i64, focused: bool) -> Vec<SecretMessage> {
        let now = Instant::now();
        let (visible, expired) = {
            let mut sessions = self.sessions();
            let Some(session) = sessions.get_mut(&id) else {
                return Vec::new();
            };
            let expired = session.expire(now);
            let visible = session.view(focused, now);
            (visible, expired)
        };
        let account = self.store.account();
        for target in expired {
            self.previews.remove(account, id, target);
        }
        visible
    }

    pub(in crate::telegram) fn expire_messages(&self) {
        let now = Instant::now();
        let mut expired = Vec::new();
        {
            let mut sessions = self.sessions();
            for (&chat, session) in sessions.iter_mut() {
                for target in session.expire(now) {
                    expired.push((chat, target));
                }
            }
        }
        let account = self.store.account();
        for (chat, target) in expired {
            self.previews.remove(account, chat, target);
        }
    }

    pub(in crate::telegram) async fn send_receipts(&self) {
        let pending: Vec<_> = self
            .sessions()
            .iter()
            .filter(|(_, s)| s.pending_read > 0)
            .map(|(&id, s)| (id, s.peer(), s.pending_read))
            .collect();
        for (id, peer, max_date) in pending {
            if matches!(
                self.client
                    .invoke(&rpc::ReadEncryptedHistory { peer, max_date })
                    .await,
                Ok(true)
            ) {
                if let Some(s) = self.sessions().get_mut(&id) {
                    if s.pending_read <= max_date {
                        s.pending_read = 0;
                    }
                }
            } else {
                // Keep the watermark even after local expiry; retry without retaining text.
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    }
}
