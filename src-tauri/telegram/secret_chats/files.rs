//! Session-only Telegram documents. Never route these through the cloud upload cache.
use super::{
    aes_ige_decrypt, aes_ige_encrypt, base, random, types, Arc, IgeStream, Outgoing,
    SecretChatManager, SecretMessage, Zeroizing,
};
use md5::{Digest, Md5};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use vaegram::raw::functions::upload;

pub const MAX_SIZE: usize = 2 * 1024 * 1024 * 1024;
pub(super) const PART: usize = 512 * 1024;
// Telegram switches to the big-file RPC and reference above this size.
pub(super) const SMALL_FILE: usize = 10 * 1024 * 1024;
const STALE: &str = "Secret file transfer cancelled";
pub(super) const INVALID: &str = "Invalid secret file size or reference";

#[derive(Clone)]
pub(in crate::telegram) struct Document {
    pub name: String,
    pub size: usize,
    pub key: Zeroizing<[u8; 32]>,
    pub iv: Zeroizing<[u8; 32]>,
    pub remote: Option<types::EncryptedFile>,
}

pub(in crate::telegram) fn safe_name(name: &str) -> String {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase();
    if name.is_empty()
        || name.len() > 180
        || name.ends_with([' ', '.'])
        || name.chars().any(|c| {
            c.is_control()
                || "<>:\"/\\|?*".contains(c)
                || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
        || matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        || ["COM", "LPT"].iter().any(|p| {
            stem.strip_prefix(p)
                .is_some_and(|s| s.chars().count() == 1 && "0123456789¹²³".contains(s))
        })
    {
        "attachment.bin".into()
    } else {
        name.to_owned()
    }
}

pub(super) fn reference(file: &base::EncryptedFile) -> Option<types::EncryptedFile> {
    match file {
        base::EncryptedFile::EncryptedFile(f) => Some((**f).clone()),
        _ => None,
    }
}

pub(super) fn check_timer(ttl: i32) -> Result<(), String> {
    if (0..=super::super::secret_wire::MAX_TTL).contains(&ttl) {
        Ok(())
    } else {
        Err("Invalid secret message timer".into())
    }
}

impl Document {
    pub(super) fn new(name: &str, size: usize) -> Result<Self, String> {
        if !(1..=MAX_SIZE).contains(&size) {
            return Err(INVALID.into());
        }
        Ok(Self {
            name: safe_name(name),
            size,
            key: Zeroizing::new(random()?),
            iv: Zeroizing::new(random()?),
            remote: None,
        })
    }
    // Telegram's legacy fingerprint identifies the key/IV pair, not the file contents.
    fn fingerprint(&self) -> i32 {
        let hash = Md5::new()
            .chain_update(&self.key[..])
            .chain_update(&self.iv[..])
            .finalize();
        i32::from_le_bytes(std::array::from_fn(|i| hash[i] ^ hash[i + 4]))
    }
    pub(super) fn padded(&self) -> usize {
        self.size.next_multiple_of(16)
    }
    fn seal(&self, mut plain: Zeroizing<Vec<u8>>) -> Result<Vec<u8>, String> {
        if plain.len() != self.size {
            return Err(INVALID.into());
        }
        plain.resize(self.padded(), 0);
        getrandom::fill(&mut plain[self.size..]).map_err(|_| "Missing system entropy")?;
        aes_ige_encrypt(&plain, &self.key, &self.iv)
    }
    pub(super) fn open(&self, data: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
        if data.len() != self.padded() {
            return Err(INVALID.into());
        }
        let mut plain = Zeroizing::new(aes_ige_decrypt(data, &self.key, &self.iv)?);
        plain.truncate(self.size);
        Ok(plain)
    }
    pub(super) fn stream(&self) -> IgeStream {
        IgeStream::new(&self.key, &self.iv, true)
    }
    pub(super) fn unstream(&self) -> IgeStream {
        IgeStream::new(&self.key, &self.iv, false)
    }
    /// Exact ciphertext length for a plaintext of this document's size.
    pub(super) fn encrypted_len(&self) -> usize {
        self.padded()
    }
}

impl SecretMessage {
    pub(super) fn bind_file(&mut self, file: Option<types::EncryptedFile>) {
        let Some(doc) = self.file.as_mut() else {
            return;
        };
        if let Some(remote) = file.filter(|f| {
            f.id != 0
                && f.dc_id > 0
                && f.size == doc.padded() as i64
                && f.key_fingerprint == doc.fingerprint()
        }) {
            Arc::make_mut(doc).remote = Some(remote);
        } else {
            self.file = None;
            self.unavailable = true;
        }
    }
    /// Display metadata only. Key material stays inside the transfer module.
    pub fn attachment(&self) -> Option<(&str, usize)> {
        self.file.as_ref().map(|d| (d.name.as_str(), d.size))
    }
}

impl SecretChatManager {
    /// Reject transfers belonging to a previous login of the same account.
    pub fn same_session(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.sessions, &other.sessions)
    }
    /// Send a single confirmed document. Fails if the view changes, or upload fails.
    /// One encrypted part is held in memory at a time; the plaintext never touches disk.
    pub async fn send_file(
        &self,
        id: i64,
        path: &Path,
        size: usize,
        active: impl Fn() -> bool,
        progress: impl Fn(usize),
    ) -> Result<(), String> {
        let _transfer = self
            .transfer
            .try_lock()
            .map_err(|_| "Another file transfer is active")?;
        if !active() {
            return Err(STALE.into());
        }
        {
            let sessions = self.sessions();
            let s = sessions.get(&id).ok_or(STALE)?;
            s.outbound()?;
            check_timer(s.info.ttl)?;
        }
        let doc = Document::new(
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default(),
            size,
        )?;
        let file = tokio::fs::File::open(path)
            .await
            .map_err(|_| "Cannot open selected file")?;
        let meta = file.metadata().await.map_err(|_| INVALID)?;
        if !meta.is_file() || meta.len() != size as u64 {
            return Err(INVALID.into());
        }
        // Stream the file through IGE so large attachments stay bounded in memory.
        let mut cipher = doc.stream();
        let mut plain = Zeroizing::new(vec![0u8; PART]);
        let mut tail = Zeroizing::new(Vec::new());
        let mut reader = file.take(size as u64);
        let mut md5 = Md5::new();
        let file_id = i64::from_le_bytes(random()?);
        let mut sent = 0usize;
        let total = doc.encrypted_len();
        let mut part = 0usize;
        loop {
            if !active() {
                return Err(STALE.into());
            }
            let buffer = if total - sent > PART {
                let read = reader
                    .read(&mut plain[..])
                    .await
                    .map_err(|_| "Cannot read selected file")?;
                if read != PART {
                    return Err(INVALID.into());
                }
                cipher.apply(&mut plain[..]);
                md5.update(&plain[..]);
                sent += PART;
                &plain[..]
            } else {
                let read = reader
                    .read_to_end(&mut tail)
                    .await
                    .map_err(|_| "Cannot read selected file")?;
                if read != size - sent {
                    return Err(INVALID.into());
                }
                tail.resize(total - sent, 0);
                getrandom::fill(&mut tail[size - sent..]).map_err(|_| "Missing system entropy")?;
                cipher.apply(&mut tail[..]);
                md5.update(&tail[..]);
                sent = total;
                &tail[..]
            };
            let last = sent == total;
            let response = if total > SMALL_FILE {
                self.client
                    .invoke(&upload::SaveBigFilePart {
                        file_id,
                        file_part: part as i32,
                        file_total_parts: total.div_ceil(PART) as i32,
                        bytes: buffer.to_vec(),
                    })
                    .await
            } else {
                self.client
                    .invoke(&upload::SaveFilePart {
                        file_id,
                        file_part: part as i32,
                        bytes: buffer.to_vec(),
                    })
                    .await
            }
            .map_err(|_| "Encrypted upload failed")?;
            if !response {
                return Err("Encrypted upload rejected".into());
            }
            progress(sent * 100 / total);
            part += 1;
            if last {
                break;
            }
        }
        let input = if total > SMALL_FILE {
            base::InputEncryptedFile::InputEncryptedFileBigUploaded(Box::new(
                types::InputEncryptedFileBigUploaded {
                    id: file_id,
                    parts: total.div_ceil(PART) as i32,
                    key_fingerprint: doc.fingerprint(),
                },
            ))
        } else {
            let digest = md5.finalize();
            base::InputEncryptedFile::InputEncryptedFileUploaded(Box::new(
                types::InputEncryptedFileUploaded {
                    id: file_id,
                    parts: total.div_ceil(PART) as i32,
                    md5_checksum: digest.iter().map(|b| format!("{b:02x}")).collect(),
                    key_fingerprint: doc.fingerprint(),
                },
            ))
        };
        let _guard = self.operations.lock().await;
        if !active() {
            return Err(STALE.into());
        }
        self.maintain(id).await?;
        if !active() {
            return Err(STALE.into());
        }
        self.send(id, Outgoing::File(&doc, &input))
            .await
            .map(|_| ())
    }

    fn current_file(&self, id: i64, target: i64) -> Result<Arc<Document>, String> {
        self.sessions()
            .get(&id)
            .and_then(|s| s.messages.iter().find(|m| m.random_id == target))
            .and_then(|m| m.file.clone())
            .ok_or_else(|| STALE.into())
    }

    /// Download and decrypt one attachment into a temporary playback file.
    /// The caller deletes the plaintext when playback stops.
    pub async fn read_to_playback(
        &self,
        id: i64,
        target: i64,
        dir: &Path,
        progress: impl Fn(usize),
    ) -> Result<PathBuf, String> {
        let _transfer = self
            .transfer
            .try_lock()
            .map_err(|_| "Another file transfer is active")?;
        let doc = self.current_file(id, target)?;
        let remote = doc.remote.as_ref().ok_or(INVALID)?;
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|error| format!("Could not create the playback cache: {error}"))?;
        let extension = doc
            .name
            .rsplit('.')
            .next()
            .filter(|value| !value.is_empty() && value.len() <= 8)
            .map(|value| format!(".{}", value.to_ascii_lowercase()))
            .unwrap_or_else(|| ".bin".to_owned());
        let unique = i64::from_le_bytes(random()?);
        let name = format!("secret-{unique}{extension}");
        let path = dir.join(name);
        let mut output = tokio::fs::File::create(&path)
            .await
            .map_err(|error| format!("Could not create the playback file: {error}"))?;
        // Stream decrypt straight into the temporary playback file.
        let mut cipher = doc.unstream();
        let mut buffer = Zeroizing::new(vec![0u8; PART]);
        let mut done = 0usize;
        while done < doc.padded() {
            let response = self
                .client
                .invoke_in_dc(
                    remote.dc_id,
                    &upload::GetFile {
                        precise: false,
                        cdn_supported: false,
                        location: base::InputFileLocation::InputEncryptedFileLocation(Box::new(
                            types::InputEncryptedFileLocation {
                                id: remote.id,
                                access_hash: remote.access_hash,
                            },
                        )),
                        offset: done as i64,
                        limit: PART as i32,
                    },
                )
                .await
                .map_err(|_| "Encrypted download failed")?;
            let base::upload::File::File(part) = response else {
                return Err("Unsupported download redirect".into());
            };
            if part.bytes.len() != PART.min(doc.padded() - done) {
                return Err(INVALID.into());
            }
            let take = part.bytes.len();
            buffer[..take].copy_from_slice(&part.bytes);
            cipher.apply(&mut buffer[..take]);
            let keep = take.min(doc.size.saturating_sub(done));
            output
                .write_all(&buffer[..keep])
                .await
                .map_err(|error| format!("Could not write the playback file: {error}"))?;
            done += take;
            progress(done * 100 / doc.padded());
        }
        output
            .flush()
            .await
            .map_err(|_| "Could not finish preparing playback".to_string())?;
        Ok(path)
    }

    /// Save an explicitly selected file. Refuses stale messages, truncated data and existing destinations.
    pub async fn save_file(
        &self,
        id: i64,
        target: i64,
        path: &Path,
        active: impl Fn() -> bool,
        progress: impl Fn(usize),
    ) -> Result<(), String> {
        let _transfer = self
            .transfer
            .try_lock()
            .map_err(|_| "Another file transfer is active")?;
        let doc = self.current_file(id, target)?;
        let f = doc.remote.as_ref().ok_or(INVALID)?;
        let valid = || {
            active()
                && self
                    .current_file(id, target)
                    .is_ok_and(|live| Arc::ptr_eq(&live, &doc))
        };
        let mut output = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .await
            .map_err(|_| "Choose a new writable filename")?;
        // Decrypt and write one part at a time; large files never sit in RAM.
        let mut cipher = doc.unstream();
        let mut buffer = Zeroizing::new(vec![0u8; PART]);
        let mut done = 0usize;
        while done < doc.padded() {
            if !valid() {
                return Err(STALE.into());
            }
            let response = self
                .client
                .invoke_in_dc(
                    f.dc_id,
                    &upload::GetFile {
                        precise: false,
                        cdn_supported: false,
                        location: base::InputFileLocation::InputEncryptedFileLocation(Box::new(
                            types::InputEncryptedFileLocation {
                                id: f.id,
                                access_hash: f.access_hash,
                            },
                        )),
                        offset: done as i64,
                        limit: PART as i32,
                    },
                )
                .await
                .map_err(|_| "Encrypted download failed")?;
            let base::upload::File::File(part) = response else {
                return Err("Unsupported download redirect".into());
            };
            if part.bytes.len() != PART.min(doc.padded() - done) {
                return Err(INVALID.into());
            }
            let take = part.bytes.len();
            buffer[..take].copy_from_slice(&part.bytes);
            cipher.apply(&mut buffer[..take]);
            if !valid() {
                return Err(STALE.into());
            }
            let keep = take.min(doc.size.saturating_sub(done));
            output
                .write_all(&buffer[..keep])
                .await
                .map_err(|_| "Save failed; the destination may be incomplete")?;
            done += take;
            progress(done * 100 / doc.padded());
        }
        output
            .flush()
            .await
            .map_err(|_| "Could not finish saving file".to_string())
    }
}

#[cfg(test)]
mod tests;
