//! Decryption for stored secret attachments, kept out of the UI thread.
use super::files::{Document, INVALID, PART};
use super::Zeroizing;
use vaegram::raw::{functions::upload, types};
use vaegram::{raw::base, Client};

impl Document {
    /// Download and decrypt every part of a stored attachment.
    /// One part is held in memory at a time; callers must not persist the plaintext.
    pub(super) async fn read_remote(
        client: &Client,
        document: &Document,
        remote: &types::EncryptedFile,
        progress: impl Fn(usize),
    ) -> Result<Zeroizing<Vec<u8>>, String> {
        let padded = document.padded();
        let mut cipher = document.unstream();
        let mut data = Zeroizing::new(Vec::with_capacity(padded.min(PART)));
        while data.len() < padded {
            let response = client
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
                        offset: data.len() as i64,
                        limit: PART as i32,
                    },
                )
                .await
                .map_err(|_| "Encrypted download failed")?;
            let base::upload::File::File(part) = response else {
                return Err("Unsupported download redirect".into());
            };
            if part.bytes.len() != PART.min(padded - data.len()) {
                return Err(INVALID.into());
            }
            let take = part.bytes.len();
            let start = data.len();
            data.extend_from_slice(&part.bytes);
            cipher.apply(&mut data[start..]);
            progress(data.len() * 100 / padded);
        }
        Ok(data)
    }
}
