//! Telegram secret-chat PFS. Queued phases are durable before any service RPC.
use super::{
    compute_public_key, key_fingerprint, random, shared, valid_group, wire::KeyAction, BigUint,
    DhParams, Digest, Exchange, Sha256,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

#[cfg(test)]
mod tests;

pub(super) fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

#[derive(Serialize, Deserialize)]
struct Material(Vec<u8>);
impl Drop for Material {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[derive(Serialize, Deserialize)]
enum Phase {
    Idle,
    RequestQueued(i64, Material, Vec<u8>),
    Requested(i64, Material),
    AcceptQueued(i64, Material, Vec<u8>),
    Accepted(i64, Material),
    CommitQueued(i64, Material),
    // Initiator keeps the previous key only for already in-flight messages.
    Previous(Material),
    AbortQueued(i64),
    NoopQueued,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Rotation {
    g: i32,
    p: Vec<u8>,
    initial_sha1: [u8; 20],
    initial_sha256: [u8; 32],
    started: i64,
    sent: u32,
    received: u32,
    phase: Phase,
}

impl Rotation {
    pub(super) fn new(params: &DhParams, key: &[u8]) -> Self {
        Self {
            g: params.g,
            p: params.p.clone(),
            initial_sha1: sha1::Sha1::digest(key).into(),
            initial_sha256: Sha256::digest(key).into(),
            started: now(),
            sent: 0,
            received: 0,
            phase: Phase::Idle,
        }
    }

    pub(super) fn valid(&self) -> bool {
        use Phase::*;
        if !valid_group(self.g, &self.p) || self.started <= 0 {
            return false;
        }
        let private_ok =
            |m: &Material| m.0.len() == 256 && BigUint::from_bytes_be(&m.0).bits() >= 2;
        let key_ok = |m: &Material| m.0.len() == 256 && m.0.iter().any(|b| *b != 0);
        match &self.phase {
            RequestQueued(_, m, g) => private_ok(m) && (1..=256).contains(&g.len()),
            Requested(_, m) => private_ok(m),
            AcceptQueued(_, m, g) => key_ok(m) && (1..=256).contains(&g.len()),
            Accepted(_, m) | CommitQueued(_, m) | Previous(m) => key_ok(m),
            Idle | AbortQueued(_) | NoopQueued => true,
        }
    }

    fn params(&self) -> DhParams {
        DhParams {
            g: self.g,
            p: self.p.clone(),
            random: vec![],
        }
    }

    fn fresh(&self) -> Result<(Material, Vec<u8>), String> {
        // Rekeying reuses the original group, with fresh local OS entropy.
        let mut secret = Material(vec![0; 256]);
        getrandom::fill(&mut secret.0).map_err(|_| "Missing system entropy")?;
        let private = BigUint::from_bytes_be(&secret.0);
        if private.bits() < 2 {
            return Err("Invalid private value".into());
        }
        let public = compute_public_key(&self.params(), &private)?;
        super::validate_public(&self.params(), &public)?;
        Ok((secret, public))
    }

    fn derive(&self, private: &Material, public: &[u8]) -> Result<Material, String> {
        let mut key = shared(&self.params(), &BigUint::from_bytes_be(&private.0), public)?;
        Ok(Material(std::mem::take(&mut *key)))
    }

    pub(super) fn due(&self, time: i64) -> bool {
        matches!(self.phase, Phase::Idle)
            && self.sent > 0
            && (self.sent.saturating_add(self.received) > 100
                || time.saturating_sub(self.started) > 7 * 86400)
    }

    pub(super) fn start(&mut self, time: i64) -> Result<(), String> {
        if self.due(time) {
            let (private, public) = self.fresh()?;
            self.phase = Phase::RequestQueued(i64::from_le_bytes(random()?), private, public);
        }
        Ok(())
    }

    pub(super) fn queued(&self) -> Option<KeyAction> {
        use Phase::*;
        match &self.phase {
            RequestQueued(x, _, g) => Some(KeyAction::Request(*x, g.clone())),
            AcceptQueued(x, k, g) => Some(KeyAction::Accept(*x, g.clone(), key_fingerprint(&k.0))),
            CommitQueued(x, k) => Some(KeyAction::Commit(*x, key_fingerprint(&k.0))),
            AbortQueued(x) => Some(KeyAction::Abort(*x)),
            NoopQueued => Some(KeyAction::Noop),
            _ => None,
        }
    }

    fn install(
        &mut self,
        current: &mut Exchange,
        mut next: Material,
        initiator: bool,
    ) -> Result<(), String> {
        let Exchange::Ready(key) = current else {
            return Err("Missing current key".into());
        };
        std::mem::swap(&mut **key, &mut next.0);
        self.phase = if initiator {
            Phase::Previous(next)
        } else {
            Phase::NoopQueued
        };
        self.started = now();
        self.sent = 0;
        self.received = 0;
        Ok(())
    }

    // Called only on the staged session after Telegram confirms a send.
    pub(super) fn confirmed(&mut self, current: &mut Exchange) -> Result<(), String> {
        use Phase::*;
        self.sent = self.sent.saturating_add(1);
        self.phase = match std::mem::replace(&mut self.phase, Idle) {
            RequestQueued(x, m, _) => Requested(x, m),
            AcceptQueued(x, m, _) => Accepted(x, m),
            CommitQueued(_, m) => return self.install(current, m, true),
            AbortQueued(_) | NoopQueued => Idle,
            other => other,
        };
        Ok(())
    }

    pub(super) fn alternate(&self) -> Option<&[u8]> {
        match &self.phase {
            Phase::Accepted(_, k) | Phase::Previous(k) => Some(&k.0),
            _ => None,
        }
    }

    // Only an authenticated, in-order message can select or retire a key.
    pub(super) fn incoming(
        &mut self,
        current: &mut Exchange,
        alternate: bool,
        action: Option<KeyAction>,
    ) -> Result<(), String> {
        use Phase::*;
        if alternate {
            if matches!(self.phase, Previous(_)) {
                return Ok(());
            }
            let Accepted(_, next) = std::mem::replace(&mut self.phase, Idle) else {
                return Err("Unexpected secret key".into());
            };
            self.install(current, next, false)?;
        } else if matches!(self.phase, Previous(_)) {
            self.phase = Idle;
        }
        self.received = self.received.saturating_add(1);
        match action {
            Some(KeyAction::Request(x, g)) => {
                match &self.phase {
                    Requested(ours, _) if *ours == x => {
                        self.phase = Idle;
                        return Ok(());
                    }
                    Requested(ours, _) if *ours < x => (),
                    Idle => (),
                    _ => return Ok(()),
                }
                if super::validate_public(&self.params(), &g).is_err() {
                    self.phase = AbortQueued(x);
                    return Ok(());
                }
                let (private, public) = self.fresh()?;
                self.phase = AcceptQueued(x, self.derive(&private, &g)?, public);
            }
            Some(KeyAction::Accept(x, g, fp)) => {
                if let Requested(ours, private) = &self.phase {
                    if *ours == x {
                        self.phase = match self.derive(private, &g) {
                            Ok(k) if key_fingerprint(&k.0) == fp => CommitQueued(x, k),
                            _ => AbortQueued(x),
                        };
                    }
                }
            }
            Some(KeyAction::Commit(x, fp)) => {
                if let Accepted(ours, k) = &self.phase {
                    if *ours == x {
                        if key_fingerprint(&k.0) != fp {
                            return Err("Secret key confirmation mismatch".into());
                        }
                        if let Accepted(_, next) = std::mem::replace(&mut self.phase, Idle) {
                            self.install(current, next, false)?;
                        }
                    }
                }
            }
            Some(KeyAction::Abort(x)) => {
                if matches!(&self.phase,Requested(ours,_) | Accepted(ours,_) | AcceptQueued(ours,..) if x==*ours)
                {
                    self.phase = Idle;
                }
            }
            Some(KeyAction::Noop) | None => (),
        }
        Ok(())
    }
}
