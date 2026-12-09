use serde::Serialize;
use vaegram::raw::{base, functions, types};
use vaegram::utils::{get_channel_id, get_peer_id};

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderInfo {
    pub id: i32,
    pub title: String,
    pub emoticon: Option<String>,
    pub contacts: bool,
    pub non_contacts: bool,
    pub groups: bool,
    pub broadcasts: bool,
    pub bots: bool,
    pub exclude_muted: bool,
    pub exclude_read: bool,
    pub exclude_archived: bool,
    pub pinned_peers: Vec<i64>,
    pub include_peers: Vec<i64>,
    pub exclude_peers: Vec<i64>,
}

pub async fn fetch_dialog_filters(client: &vaegram::Client) -> Result<Vec<FolderInfo>, String> {
    let base::messages::DialogFilters::DialogFilters(response) = client
        .invoke(&functions::messages::GetDialogFilters {})
        .await
        .map_err(folder_error)?;

    // Self peers need the real account id; ordinary folder responses need no extra RPC.
    let me = if response.filters.iter().any(filter_has_self) {
        client.get_me().await.map_err(folder_error)?.id
    } else {
        0
    };
    Ok(response
        .filters
        .into_iter()
        .map(|filter| map_filter(filter, me))
        .collect())
}

fn folder_error(error: vaegram::Error) -> String {
    eprintln!("Failed to load Telegram dialog filters: {error}");
    "Unable to load Telegram folders. Please try again.".into()
}

fn filter_has_self(filter: &base::DialogFilter) -> bool {
    let (pinned, include, exclude) = match filter {
        base::DialogFilter::DialogFilter(filter) => (
            filter.pinned_peers.as_slice(),
            filter.include_peers.as_slice(),
            filter.exclude_peers.as_slice(),
        ),
        base::DialogFilter::DialogFilterChatlist(filter) => (
            filter.pinned_peers.as_slice(),
            filter.include_peers.as_slice(),
            &[][..],
        ),
        base::DialogFilter::DialogFilterDefault => return false,
    };
    pinned
        .iter()
        .chain(include)
        .chain(exclude)
        .any(|peer| matches!(peer, base::InputPeer::InputPeerSelf))
}

fn map_filter(filter: base::DialogFilter, me: i64) -> FolderInfo {
    match filter {
        base::DialogFilter::DialogFilterDefault => FolderInfo {
            title: "All Chats".into(),
            ..FolderInfo::default()
        },
        base::DialogFilter::DialogFilter(filter) => {
            let base::TextWithEntities::TextWithEntities(title) = filter.title;
            FolderInfo {
                id: filter.id,
                title: title.text,
                emoticon: filter.emoticon,
                contacts: filter.contacts,
                non_contacts: filter.non_contacts,
                groups: filter.groups,
                broadcasts: filter.broadcasts,
                bots: filter.bots,
                exclude_muted: filter.exclude_muted,
                exclude_read: filter.exclude_read,
                exclude_archived: filter.exclude_archived,
                pinned_peers: peer_ids(filter.pinned_peers, me),
                include_peers: peer_ids(filter.include_peers, me),
                exclude_peers: peer_ids(filter.exclude_peers, me),
            }
        }
        base::DialogFilter::DialogFilterChatlist(filter) => {
            let base::TextWithEntities::TextWithEntities(title) = filter.title;
            FolderInfo {
                id: filter.id,
                title: title.text,
                emoticon: filter.emoticon,
                pinned_peers: peer_ids(filter.pinned_peers, me),
                include_peers: peer_ids(filter.include_peers, me),
                ..FolderInfo::default()
            }
        }
    }
}

fn peer_ids(peers: Vec<base::InputPeer>, me: i64) -> Vec<i64> {
    // Vaegram's input_peer_id helper is crate-private. Use its public native marking helpers.
    peers
        .into_iter()
        .filter_map(|peer| {
            Some(match peer {
                base::InputPeer::InputPeerEmpty => return None,
                base::InputPeer::InputPeerSelf => me,
                base::InputPeer::InputPeerUser(peer) => peer.user_id,
                base::InputPeer::InputPeerChat(peer) => {
                    get_peer_id(&base::Peer::PeerChat(types::PeerChat {
                        chat_id: peer.chat_id,
                    }))
                }
                base::InputPeer::InputPeerChannel(peer) => get_channel_id(peer.channel_id),
                base::InputPeer::InputPeerUserFromMessage(peer) => peer.user_id,
                base::InputPeer::InputPeerChannelFromMessage(peer) => {
                    get_channel_id(peer.channel_id)
                }
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use vaegram::raw::types;

    fn title(text: &str) -> base::TextWithEntities {
        base::TextWithEntities::TextWithEntities(Box::new(types::TextWithEntities {
            text: text.into(),
            entities: vec![],
        }))
    }

    fn user(id: i64) -> base::InputPeer {
        base::InputPeer::InputPeerUser(Box::new(types::InputPeerUser {
            user_id: id,
            access_hash: 123,
        }))
    }

    fn flags(folder: &FolderInfo) -> [bool; 8] {
        [
            folder.contacts,
            folder.non_contacts,
            folder.groups,
            folder.broadcasts,
            folder.bots,
            folder.exclude_muted,
            folder.exclude_read,
            folder.exclude_archived,
        ]
    }

    #[test]
    fn default_filter_is_all_chats_without_selection_rules() {
        let folder = map_filter(base::DialogFilter::DialogFilterDefault, 7);
        assert_eq!(folder.id, 0);
        assert_eq!(folder.title, "All Chats");
        assert_eq!(folder.emoticon, None);
        assert_eq!(flags(&folder), [false; 8]);
        assert!(folder.pinned_peers.is_empty());
        assert!(folder.include_peers.is_empty());
        assert!(folder.exclude_peers.is_empty());
    }

    #[test]
    fn regular_filter_preserves_each_independent_selection_flag_and_peer_list() {
        for bit in 0..8 {
            let mut expected = [false; 8];
            expected[bit] = true;
            let raw = base::DialogFilter::DialogFilter(Box::new(types::DialogFilter {
                contacts: expected[0],
                non_contacts: expected[1],
                groups: expected[2],
                broadcasts: expected[3],
                bots: expected[4],
                exclude_muted: expected[5],
                exclude_read: expected[6],
                exclude_archived: expected[7],
                title_noanimate: true,
                id: 3,
                title: title("Work"),
                emoticon: Some("W".into()),
                color: Some(2),
                pinned_peers: vec![user(10)],
                include_peers: vec![base::InputPeer::InputPeerChat(types::InputPeerChat {
                    chat_id: 10,
                })],
                exclude_peers: vec![base::InputPeer::InputPeerChannel(Box::new(
                    types::InputPeerChannel {
                        channel_id: 10,
                        access_hash: 456,
                    },
                ))],
            }));
            assert!(!filter_has_self(&raw));
            let folder = map_filter(raw, 7);
            assert_eq!(folder.id, 3);
            assert_eq!(folder.title, "Work");
            assert_eq!(folder.emoticon.as_deref(), Some("W"));
            assert_eq!(flags(&folder), expected);
            assert_eq!(folder.pinned_peers, [10]);
            assert_eq!(folder.include_peers, [-10]);
            assert_eq!(folder.exclude_peers, [-1_000_000_000_010]);
        }
    }

    #[test]
    fn shared_filter_uses_explicit_peers_without_category_or_exclusion_flags() {
        let raw = base::DialogFilter::DialogFilterChatlist(Box::new(types::DialogFilterChatlist {
            has_my_invites: true,
            title_noanimate: false,
            id: 5,
            title: title("Shared"),
            emoticon: None,
            color: None,
            pinned_peers: vec![base::InputPeer::InputPeerSelf],
            include_peers: vec![user(9)],
        }));
        assert!(filter_has_self(&raw));
        let folder = map_filter(raw, 7);
        assert_eq!(folder.id, 5);
        assert_eq!(folder.title, "Shared");
        assert_eq!(folder.emoticon, None);
        assert_eq!(flags(&folder), [false; 8]);
        assert_eq!(folder.pinned_peers, [7]);
        assert_eq!(folder.include_peers, [9]);
        assert!(folder.exclude_peers.is_empty());
    }

    #[test]
    fn peer_marking_handles_self_empty_and_message_scoped_peers() {
        let peers = vec![
            base::InputPeer::InputPeerEmpty,
            base::InputPeer::InputPeerSelf,
            user(42),
            base::InputPeer::InputPeerChat(types::InputPeerChat { chat_id: 42 }),
            base::InputPeer::InputPeerChannel(Box::new(types::InputPeerChannel {
                channel_id: 42,
                access_hash: 0,
            })),
            base::InputPeer::InputPeerUserFromMessage(Box::new(types::InputPeerUserFromMessage {
                peer: user(100),
                msg_id: 2,
                user_id: 43,
            })),
            base::InputPeer::InputPeerChannelFromMessage(Box::new(
                types::InputPeerChannelFromMessage {
                    peer: user(100),
                    msg_id: 2,
                    channel_id: 43,
                },
            )),
        ];
        assert_eq!(
            peer_ids(peers, 7),
            [7, 42, -42, -1_000_000_000_042, 43, -1_000_000_000_043]
        );
    }

    #[test]
    fn folder_json_uses_frontend_camel_case_fields() {
        let folder = FolderInfo {
            id: 3,
            title: "Work".into(),
            pinned_peers: vec![1],
            include_peers: vec![2],
            exclude_peers: vec![3],
            exclude_muted: true,
            exclude_read: true,
            exclude_archived: true,
            ..FolderInfo::default()
        };
        let json = serde_json::to_value(&folder).unwrap();
        assert_eq!(json["pinnedPeers"], serde_json::json!([1]));
        assert_eq!(json["includePeers"], serde_json::json!([2]));
        assert_eq!(json["excludePeers"], serde_json::json!([3]));
        assert_eq!(json["excludeMuted"], true);
        assert_eq!(json["excludeRead"], true);
        assert_eq!(json["excludeArchived"], true);
        assert!(json.get("pinned_peers").is_none());
    }
}
