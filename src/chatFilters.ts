import type { ConversationChat, TelegramFolder } from './api';

export const builtInTabs = ['All', 'Unread', 'Users', 'Groups', 'Channels', 'Bots', 'Favorites', 'Admin', 'Archive'] as const;
export type ChatSort = 'activity' | 'unread' | 'title';

export function matchesFolder(chat: ConversationChat, folder: TelegramFolder): boolean {
  const hasPeer = (peers: number[]) => peers.some((peer) => String(peer) === chat.id);
  if (hasPeer(folder.excludePeers)) return false;
  if (hasPeer(folder.pinnedPeers) || hasPeer(folder.includePeers)) return true;
  if (folder.excludeMuted && chat.isMuted || folder.excludeRead && chat.unreadCount === 0 || folder.excludeArchived && chat.isArchived) return false;
  switch (chat.chatType) {
    case 'bot': return folder.bots;
    case 'private': return folder.contacts || folder.nonContacts;
    case 'group': case 'supergroup': return folder.groups;
    case 'channel': return folder.broadcasts;
  }
}

export function matchesBuiltIn(chat: ConversationChat, tab: string): boolean {
  switch (tab) {
    case 'Unread': return chat.unreadCount > 0;
    case 'Users': return chat.chatType === 'private';
    case 'Groups': return chat.chatType === 'group' || chat.chatType === 'supergroup';
    case 'Channels': return chat.chatType === 'channel';
    case 'Bots': return chat.chatType === 'bot';
    case 'Favorites': return chat.isFavorite;
    case 'Admin': return chat.isAdmin || chat.isCreator;
    case 'Archive': return chat.isArchived;
    default: return true;
  }
}

export function sortChats(chats: ConversationChat[], sort: ChatSort, folder?: TelegramFolder): ConversationChat[] {
  const pins = new Map(folder?.pinnedPeers.map((id, index) => [String(id), index]) ?? []);
  return chats.sort((a, b) => {
    const aPin = pins.has(a.id) || a.isPinned;
    const bPin = pins.has(b.id) || b.isPinned;
    if (aPin !== bPin) return aPin ? -1 : 1;
    if (pins.has(a.id) && pins.has(b.id)) return pins.get(a.id)! - pins.get(b.id)!;
    if (sort === 'title') return a.title.localeCompare(b.title) || a.id.localeCompare(b.id);
    if (sort === 'unread' && a.unreadCount !== b.unreadCount) return b.unreadCount - a.unreadCount;
    return b.lastMessageDate - a.lastMessageDate || a.id.localeCompare(b.id);
  });
}
