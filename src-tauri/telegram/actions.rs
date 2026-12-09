use std::path::Path;

use vaegram::raw::{base, functions, types};
use vaegram::types::{Media, Message};
use vaegram::{Client, Error};

use super::{map_error, validate_chat_id, TelegramState};

impl TelegramState {
    async fn account_client(&self, account_id: &str) -> Result<Client, String> {
        self.sync_client(account_id)
            .await
            .map_err(|error| error.message.to_owned())
    }

    pub async fn forward_without_author(
        &self,
        account_id: &str,
        from_chat_id: &str,
        message_id: i32,
        to_chat_id: &str,
    ) -> Result<i32, String> {
        let from = validate_chat_id(from_chat_id).map_err(|error| error.message.to_owned())?;
        let to = validate_chat_id(to_chat_id).map_err(|error| error.message.to_owned())?;
        validate_message_id(message_id)?;
        let client = self.account_client(account_id).await?;
        let message = load_message(&client, from, message_id).await?;
        reject_protected(&message)?;
        let from_peer = client
            .resolve_peer(from)
            .await
            .map_err(|error| rpc_error("Resolving the source chat", &error))?;
        let to_peer = client
            .resolve_peer(to)
            .await
            .map_err(|error| rpc_error("Resolving the destination chat", &error))?;
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).map_err(|error| {
            eprintln!("[telegram] forwarding random id: {error:?}");
            "Could not prepare a secure forwarding request.".to_owned()
        })?;
        let random_id = i64::from_le_bytes(bytes);
        let request = forward_request(from_peer, to_peer, message_id, random_id);
        let updates = client
            .invoke(&request)
            .await
            .map_err(|error| rpc_error("Forward", &error))?;
        forwarded_message_id(&updates, random_id).ok_or_else(||
            "Telegram did not return the forwarded message ID. Check the destination chat before retrying.".to_owned())
    }

    pub async fn save_document_original(
        &self,
        account_id: &str,
        chat_id: &str,
        message_id: i32,
        save_dir: &str,
    ) -> Result<String, String> {
        let chat_id = validate_chat_id(chat_id).map_err(|error| error.message.to_owned())?;
        validate_message_id(message_id)?;
        let client = self.account_client(account_id).await?;
        let (message, _, destination, _) =
            prepare_download(&client, chat_id, message_id, Path::new(save_dir)).await?;
        let directory = destination
            .parent()
            .expect("validated destination")
            .to_path_buf();
        let absolute_path = destination
            .to_str()
            .expect("validated text path")
            .to_owned();
        let temporary = tokio::task::spawn_blocking(move || {
            tempfile::Builder::new()
                .prefix(".rustgram-download-")
                .tempfile_in(directory)
                .map(|file| file.into_temp_path())
        })
        .await
        .map_err(|error| {
            eprintln!("[telegram] download worker: {error:?}");
            "Could not prepare the download.".to_owned()
        })?
        .map_err(|error| io_error("Could not create a file in the selected folder.", &error))?;
        // Streams through the native downloader, with expired-reference renewal and cancellation cleanup.
        message
            .download()
            .save(&temporary)
            .await
            .map_err(|error| rpc_error("Download", &error))?;
        tokio::task::spawn_blocking(move || commit_download(temporary, &destination))
            .await
            .map_err(|error| {
                eprintln!("[telegram] saving download: {error:?}");
                "Could not finish saving the document.".to_owned()
            })??;
        Ok(absolute_path)
    }

    pub async fn get_telegram_folders(
        &self,
        account_id: &str,
    ) -> Result<Vec<super::folders::FolderInfo>, String> {
        let client = self.account_client(account_id).await?;
        super::folders::fetch_dialog_filters(&client).await
    }
}

pub(super) fn ensure_account(account_id: &str, current_id: i64) -> Result<(), String> {
    if account_id == current_id.to_string() {
        Ok(())
    } else {
        Err("That account is not the currently signed-in Telegram account.".to_owned())
    }
}

pub(super) fn validate_message_id(id: i32) -> Result<(), String> {
    if id > 0 {
        Ok(())
    } else {
        Err("Select a valid Telegram message.".to_owned())
    }
}

fn reject_protected(message: &Message) -> Result<(), String> {
    export_permission(message.has_protected_content, message.ttl_seconds())
}

fn export_permission(protected: bool, ttl: Option<i32>) -> Result<(), String> {
    if protected || ttl.is_some() {
        Err("Telegram does not allow forwarding or saving this protected or self-destructing message.".to_owned())
    } else {
        Ok(())
    }
}

pub(super) fn rpc_error(action: &str, error: &Error) -> String {
    eprintln!("[telegram] {action} failed");
    format!("{action} failed: {}", map_error(error).message)
}

fn io_error(message: &str, error: &std::io::Error) -> String {
    eprintln!("[telegram] {message} {error:?}");
    message.to_owned()
}

pub(super) async fn load_message(
    client: &Client,
    chat_id: i64,
    message_id: i32,
) -> Result<Message, String> {
    client
        .get_messages(chat_id, &[message_id])
        .await
        .map_err(|error| rpc_error("Reading the message", &error))?
        .into_iter()
        .next()
        .flatten()
        .ok_or_else(|| "The message was deleted or is not available in this chat.".to_owned())
}

pub(super) fn document_metadata(media: Option<&Media>) -> (bool, Option<&str>) {
    match media {
        Some(Media::Document(value)) => (true, value.file_name.as_deref()),
        Some(Media::Video(value)) => (true, value.file_name.as_deref()),
        Some(Media::Audio(value)) => (true, value.file_name.as_deref()),
        Some(Media::Animation(value)) => (true, value.file_name.as_deref()),
        Some(Media::Voice(_) | Media::VideoNote(_) | Media::Sticker(_)) => (true, None),
        _ => (false, None),
    }
}

fn document_id(media: Option<&Media>) -> Option<i64> {
    match media? {
        Media::Photo(value) => Some(value.id),
        Media::Document(value) => Some(value.id),
        Media::Video(value) => Some(value.id),
        Media::Audio(value) => Some(value.id),
        Media::Animation(value) => Some(value.id),
        Media::Voice(value) => Some(value.id),
        Media::VideoNote(value) => Some(value.id),
        Media::Sticker(value) => Some(value.id),
        _ => None,
    }
}

async fn raw_document(
    client: &Client,
    chat_id: i64,
    message_id: i32,
) -> Result<Box<types::Document>, String> {
    let peer = client
        .resolve_peer(chat_id)
        .await
        .map_err(|error| rpc_error("Resolving the chat", &error))?;
    let id = vec![base::InputMessage::InputMessageID(types::InputMessageID {
        id: message_id,
    })];
    let channel = match peer {
        base::InputPeer::InputPeerChannel(peer) => Some(base::InputChannel::InputChannel(
            Box::new(types::InputChannel {
                channel_id: peer.channel_id,
                access_hash: peer.access_hash,
            }),
        )),
        base::InputPeer::InputPeerChannelFromMessage(peer) => Some(
            base::InputChannel::InputChannelFromMessage(Box::new(types::InputChannelFromMessage {
                peer: peer.peer,
                msg_id: peer.msg_id,
                channel_id: peer.channel_id,
            })),
        ),
        _ => None,
    };
    let result = if let Some(channel) = channel {
        client
            .invoke(&functions::channels::GetMessages { channel, id })
            .await
    } else {
        client
            .invoke(&functions::messages::GetMessages { id })
            .await
    }
    .map_err(|error| rpc_error("Reading document attributes", &error))?;
    let messages = match result {
        base::messages::Messages::Messages(value) => value.messages,
        base::messages::Messages::MessagesSlice(value) => value.messages,
        base::messages::Messages::ChannelMessages(value) => value.messages,
        base::messages::Messages::MessagesNotModified(_) => Vec::new(),
    };
    messages
        .into_iter()
        .find_map(|message| match message {
            base::Message::Message(message)
                if message.id == message_id
                    && vaegram::utils::get_peer_id(&message.peer_id) == chat_id =>
            {
                if message.noforwards {
                    return None;
                }
                match message.media {
                    Some(base::MessageMedia::MessageMediaDocument(media)) => match media.document {
                        Some(base::Document::Document(document)) => Some(document),
                        _ => None,
                    },
                    _ => None,
                }
            }
            _ => None,
        })
        .ok_or_else(|| "The document is no longer available in this message.".to_owned())
}

fn forward_request(
    from_peer: base::InputPeer,
    to_peer: base::InputPeer,
    message_id: i32,
    random_id: i64,
) -> functions::messages::ForwardMessages {
    functions::messages::ForwardMessages {
        silent: false,
        background: false,
        with_my_score: false,
        drop_author: true,
        drop_media_captions: false,
        noforwards: false,
        allow_paid_floodskip: false,
        from_ephemeral: false,
        from_peer,
        id: vec![message_id],
        random_id: vec![random_id],
        to_peer,
        top_msg_id: None,
        reply_to: None,
        schedule_date: None,
        schedule_repeat_period: None,
        send_as: None,
        quick_reply_shortcut: None,
        effect: None,
        video_timestamp: None,
        allow_paid_stars: None,
        suggested_post: None,
    }
}

fn forwarded_message_id(updates: &base::Updates, random_id: i64) -> Option<i32> {
    let updates = match updates {
        base::Updates::Updates(value) => &value.updates,
        base::Updates::UpdatesCombined(value) => &value.updates,
        base::Updates::UpdateShort(value) => {
            return match &value.update {
                base::Update::UpdateMessageID(value) if value.random_id == random_id => {
                    Some(value.id)
                }
                _ => None,
            }
        }
        _ => return None,
    };
    updates.iter().find_map(|update| match update {
        base::Update::UpdateMessageID(value) if value.random_id == random_id => Some(value.id),
        _ => None,
    })
}

fn original_filename(
    attributes: &[base::DocumentAttribute],
    message_id: i32,
) -> Result<String, String> {
    let name = attributes
        .iter()
        .find_map(|attribute| match attribute {
            base::DocumentAttribute::DocumentAttributeFilename(value) => {
                Some(value.file_name.clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| format!("file_{message_id}.bin"));
    validate_filename(&name)?;
    Ok(name)
}

fn validate_filename(name: &str) -> Result<(), String> {
    let invalid = || "The original filename is unsafe or unsupported on Windows.".to_owned();
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.ends_with([' ', '.'])
        || name.chars().any(|ch| {
            ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
        || name.encode_utf16().count() > 255
    {
        return Err(invalid());
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let numbered_device = ["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    });
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) || numbered_device
    {
        return Err(invalid());
    }
    if Path::new(name).file_name().is_none_or(|leaf| leaf != name) {
        return Err(invalid());
    }
    Ok(())
}

const FILE_ALREADY_EXISTS: &str =
    "A file with the original name already exists. Choose another folder.";

pub(super) async fn ensure_destination_available(destination: &Path) -> Result<(), String> {
    match tokio::fs::symlink_metadata(destination).await {
        Ok(_) => Err(FILE_ALREADY_EXISTS.to_owned()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error("Could not inspect the destination file.", &error)),
    }
}

pub(super) fn commit_download(
    temporary: tempfile::TempPath,
    destination: &Path,
) -> Result<(), String> {
    temporary.persist_noclobber(destination).map_err(|error| {
        let exists = error.error.kind() == std::io::ErrorKind::AlreadyExists;
        eprintln!("[telegram] persisting document: {:?}", error.error);
        if exists {
            FILE_ALREADY_EXISTS.to_owned()
        } else {
            "Could not save the document in the selected folder.".to_owned()
        }
    })
}

pub(super) async fn prepare_download(
    client: &Client,
    chat_id: i64,
    message_id: i32,
    save_dir: &Path,
) -> Result<(Message, String, std::path::PathBuf, i64), String> {
    if !save_dir.is_absolute() {
        return Err("Choose an absolute folder path for the download.".to_owned());
    }
    let message = load_message(client, chat_id, message_id).await?;
    reject_protected(&message)?;
    let media_id = document_id(message.media.as_ref())
        .ok_or_else(|| "This message does not contain a downloadable file.".to_owned())?;
    let filename = if matches!(message.media.as_ref(), Some(Media::Photo(_))) {
        format!("photo_{message_id}.jpg")
    } else {
        let document = raw_document(client, chat_id, message_id).await?;
        if document.id != media_id {
            return Err("The document changed. Refresh the messages and try again.".to_owned());
        }
        original_filename(&document.attributes, message_id)?
    };
    let directory = tokio::fs::canonicalize(save_dir)
        .await
        .map_err(|error| io_error("Could not access the selected folder.", &error))?;
    if !tokio::fs::metadata(&directory)
        .await
        .map_err(|error| io_error("Could not inspect the selected folder.", &error))?
        .is_dir()
    {
        return Err("Choose an existing folder for the download.".to_owned());
    }
    let destination = directory.join(&filename);
    if destination.to_str().is_none() {
        return Err("The destination path cannot be represented as text.".to_owned());
    }
    ensure_destination_available(&destination).await?;
    Ok((message, filename, destination, media_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use vaegram::raw::Serializable;

    #[test]
    fn protected_and_ephemeral_media_cannot_be_exported() {
        assert!(export_permission(false, None).is_ok());
        assert!(export_permission(true, None).is_err());
        assert!(export_permission(false, Some(1)).is_err());
        assert!(export_permission(false, Some(0)).is_err());
    }

    #[test]
    fn forwarding_sets_the_drop_author_wire_flag_and_correlates_the_message() {
        let request = forward_request(
            base::InputPeer::InputPeerSelf,
            base::InputPeer::InputPeerSelf,
            42,
            999,
        );
        let bytes = request.to_bytes();
        let flags = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        assert_ne!(flags & (1 << 11), 0);
        assert_eq!(request.id, vec![42]);
        assert_eq!(request.random_id, vec![999]);
        assert!(!request.drop_media_captions);
    }

    #[test]
    fn returned_ids_match_the_request_not_an_unrelated_update() {
        let response = base::Updates::Updates(Box::new(types::Updates {
            updates: vec![
                base::Update::UpdateMessageID(Box::new(types::UpdateMessageID {
                    id: 8,
                    random_id: 222,
                })),
                base::Update::UpdateMessageID(Box::new(types::UpdateMessageID {
                    id: 9,
                    random_id: 999,
                })),
            ],
            users: vec![],
            chats: vec![],
            date: 0,
            seq: 0,
        }));
        assert_eq!(forwarded_message_id(&response, 999), Some(9));
        assert_eq!(forwarded_message_id(&response, 333), None);
    }

    #[test]
    fn document_names_preserve_the_attribute_and_fall_back_only_when_absent() {
        let attributes = vec![base::DocumentAttribute::DocumentAttributeFilename(
            Box::new(types::DocumentAttributeFilename {
                file_name: "résumé 2026.pdf".to_owned(),
            }),
        )];
        assert_eq!(
            original_filename(&attributes, 42).unwrap(),
            "résumé 2026.pdf"
        );
        assert_eq!(original_filename(&[], 42).unwrap(), "file_42.bin");
    }

    #[test]
    fn untrusted_filenames_cannot_escape_or_target_windows_devices() {
        for name in [
            "",
            ".",
            "..",
            "../secret",
            "..\\secret",
            "C:\\secret",
            "a/b",
            "a:b",
            "a\0b",
            "CON",
            "con.txt",
            "CON .txt",
            "nul.txt",
            "COM1.pdf",
            "LPT9",
            "COM¹.txt",
            "CONOUT$",
            "x.",
            "x ",
            "a*b",
        ] {
            assert!(validate_filename(name).is_err(), "accepted {name:?}");
        }
        for name in [
            "report.pdf",
            "photo (1).png",
            ".notes",
            "COM10.txt",
            "résumé 2026.pdf",
        ] {
            assert!(validate_filename(name).is_ok(), "rejected {name:?}");
        }
    }

    #[tokio::test]
    async fn original_name_commit_never_overwrites_an_existing_file() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("original.pdf");
        assert!(ensure_destination_available(&destination).await.is_ok());
        std::fs::write(&destination, b"existing document").unwrap();
        assert!(ensure_destination_available(&destination)
            .await
            .unwrap_err()
            .contains("already exists"));
        let mut temporary = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
        temporary.write_all(b"new document").unwrap();
        let temporary = temporary.into_temp_path();
        let temporary_name = temporary.to_path_buf();
        assert!(commit_download(temporary, &destination)
            .unwrap_err()
            .contains("already exists"));
        assert_eq!(std::fs::read(&destination).unwrap(), b"existing document");
        assert!(!temporary_name.exists());
    }

    #[test]
    fn completed_download_keeps_the_original_absolute_filename() {
        let directory = tempfile::tempdir().unwrap();
        let directory = directory.path().canonicalize().unwrap();
        let destination = directory.join("original.pdf");
        let mut temporary = tempfile::NamedTempFile::new_in(&directory).unwrap();
        temporary.write_all(b"complete document").unwrap();
        commit_download(temporary.into_temp_path(), &destination).unwrap();
        assert!(destination.is_absolute());
        assert_eq!(destination.file_name().unwrap(), "original.pdf");
        assert_eq!(std::fs::read(destination).unwrap(), b"complete document");
    }

    #[test]
    fn account_routing_rejects_a_different_or_ambiguous_account() {
        assert!(ensure_account("123", 123).is_ok());
        for account in ["", "124", "0123", "+123", "123 "] {
            assert!(ensure_account(account, 123).is_err());
        }
        assert!(validate_message_id(0).is_err());
        assert!(validate_message_id(-1).is_err());
        assert!(validate_message_id(42).is_ok());
    }
}
