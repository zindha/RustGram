//! Parsing for `tg://`, `telegram://` and `t.me` links, used at startup and
//! when a second instance forwards its link to the running window.

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DeepLink {
    OpenUser(String),
    JoinInvite(String),
}

fn valid_link_name(text: &str) -> bool {
    text.len() >= 3
        && text
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn valid_invite_hash(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

pub(crate) fn parse_deep_link(arg: &str) -> Option<DeepLink> {
    let trimmed = arg.trim();
    let question = trimmed.find('?').unwrap_or(trimmed.len());
    let (base, query) = trimmed.split_at(question);
    let params: Vec<(&str, &str)> = query
        .trim_start_matches('?')
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .collect();
    let host_and_path = base
        .strip_prefix("tg://")
        .or_else(|| base.strip_prefix("telegram://"))
        .or_else(|| base.strip_prefix("https://t.me/"))
        .or_else(|| base.strip_prefix("http://t.me/"))
        .or_else(|| base.strip_prefix("https://telegram.me/"))
        .or_else(|| base.strip_prefix("http://telegram.me/"))?;
    let segments: Vec<&str> = host_and_path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    if let Some((_, value)) = params.iter().find(|(key, _)| *key == "domain") {
        let name = value.trim().trim_start_matches('@');
        if valid_link_name(name) {
            return Some(DeepLink::OpenUser(name.to_owned()));
        }
        return None;
    }
    if let Some((_, value)) = params.iter().find(|(key, _)| *key == "invite") {
        let hash = value.trim();
        if valid_invite_hash(hash) {
            return Some(DeepLink::JoinInvite(hash.to_owned()));
        }
        return None;
    }
    match segments.as_slice() {
        ["resolve", name] if valid_link_name(name) => Some(DeepLink::OpenUser((*name).to_owned())),
        ["join", hash] if valid_invite_hash(hash) => Some(DeepLink::JoinInvite((*hash).to_owned())),
        ["joinchat", hash] if valid_invite_hash(hash) => {
            Some(DeepLink::JoinInvite((*hash).to_owned()))
        }
        [first] if first.starts_with('+') && valid_invite_hash(&first[1..]) => {
            Some(DeepLink::JoinInvite(first[1..].to_owned()))
        }
        [name] if valid_link_name(name) => Some(DeepLink::OpenUser((*name).to_owned())),
        _ => None,
    }
}
