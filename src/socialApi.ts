import { invoke, isTauri } from '@tauri-apps/api/core';
import type { ApiError } from './api';
import { toApiError } from './api';
import type { MediaAsset } from './mediaApi';

export type MemberStatus = 'owner' | 'administrator' | 'member' | 'restricted' | 'left' | 'banned';
export interface ManagedUser {
  id: string;
  displayName: string;
  username: string | null;
  phone: string | null;
  isContact: boolean;
  isMutualContact: boolean;
  isBot: boolean;
  isPremium: boolean;
  isVerified: boolean;
  isDeleted: boolean;
  isBlocked: boolean;
  hasPhoto: boolean;
}
export interface MemberRights {
  sendMessages: boolean; sendAudios: boolean; sendDocuments: boolean; sendPhotos: boolean;
  sendVideos: boolean; sendVideoNotes: boolean; sendVoiceNotes: boolean; sendPolls: boolean;
  sendOther: boolean; addWebPagePreviews: boolean; reactToMessages: boolean;
  changeInfo: boolean; inviteUsers: boolean; pinMessages: boolean; manageTopics: boolean;
}
export interface AdminRights {
  anonymous: boolean; manageChat: boolean; deleteMessages: boolean; manageVideoChats: boolean;
  restrictMembers: boolean; promoteMembers: boolean; changeInfo: boolean; inviteUsers: boolean;
  postStories: boolean; editStories: boolean; deleteStories: boolean; postMessages: boolean;
  editMessages: boolean; pinMessages: boolean; manageTopics: boolean;
  manageDirectMessages: boolean; manageTags: boolean; sendWelcomeMessages: boolean;
}
export interface ManagedMember {
  user: ManagedUser;
  status: MemberStatus;
  isMember: boolean;
  customTitle: string | null;
  joinedDate: number | null;
  untilDate: number | null;
  canBeEdited: boolean;
  privileges: AdminRights | null;
  permissions: MemberRights | null;
}
export interface ManagedChat {
  accountId: string;
  id: string;
  title: string;
  username: string | null;
  description: string | null;
  inviteLink: string | null;
  membersCount: number | null;
  isForum: boolean;
  isAdmin: boolean;
  isCreator: boolean;
  joinByRequest: boolean;
  slowModeSeconds: number;
  defaultPermissions: MemberRights | null;
  myPrivileges: AdminRights | null;
}
export interface MemberPage { items: ManagedMember[]; nextOffset: number; hasMore: boolean }
export interface ManagedInviteLink {
  link: string; name: string | null; creator: ManagedUser; createdAt: number;
  expireAt: number | null; memberLimit: number | null; memberCount: number | null;
  pendingCount: number | null; requestApproval: boolean; isPrimary: boolean; isRevoked: boolean;
}
export interface ManagedJoinRequest { user: ManagedUser; createdAt: number; bio: string | null }
export interface ManagedTopic {
  id: number; title: string; iconColor: number; iconEmojiId: string | null;
  createdAt: number; topMessageId: number; unreadCount: number;
  isClosed: boolean; isPinned: boolean; isHidden: boolean; isMine: boolean;
}
export interface ManagedProfile {
  user: ManagedUser;
  bio: string | null;
  commonChatsCount: number | null;
  photo: MediaAsset | null;
}
export interface InviteQr { link: string; svg: string }
export interface FailedMember { id: string; message: string }
export interface ImportContact { phone: string; firstName: string; lastName: string }
export interface BlockedPage { items: ManagedUser[]; nextOffset: number; hasMore: boolean }

async function socialInvoke<T>(command: string, args: Record<string, unknown> = {}): Promise<T> {
  if (!isTauri()) throw { code: 'desktop_required', message: 'Open RustGram desktop to use Telegram account management.' } satisfies ApiError;
  try { return await invoke<T>(command, args); }
  catch (cause: unknown) {
    throw typeof cause === 'string' ? { code: 'social_error', message: cause } : toApiError(cause);
  }
}

export const createGroup = (accountId: string, title: string, userIds: string[]) =>
  socialInvoke<ManagedChat>('create_group', { accountId, title, userIds });
export const createChannel = (accountId: string, title: string, about: string, broadcast: boolean) =>
  socialInvoke<ManagedChat>('create_channel', { accountId, title, about, broadcast });
export const joinChat = (accountId: string, target: string) => socialInvoke<ManagedChat>('join_chat', { accountId, target });
export const leaveChat = (accountId: string, chatId: string) => socialInvoke<void>('leave_chat', { accountId, chatId });
export const getChatDetails = (accountId: string, chatId: string) => socialInvoke<ManagedChat>('get_chat_details', { accountId, chatId });
export const setChatTitle = (accountId: string, chatId: string, title: string) => socialInvoke<void>('set_chat_title', { accountId, chatId, title });
export const setChatDescription = (accountId: string, chatId: string, description: string) => socialInvoke<void>('set_chat_description', { accountId, chatId, description });
export const setChatUsername = (accountId: string, chatId: string, username: string | null) => socialInvoke<void>('set_chat_username', { accountId, chatId, username });
export const setChatSlowMode = (accountId: string, chatId: string, seconds: number) => socialInvoke<void>('set_chat_slow_mode', { accountId, chatId, seconds });
export const setChatPermissions = (accountId: string, chatId: string, rights: MemberRights) => socialInvoke<void>('set_chat_permissions', { accountId, chatId, rights });
export const listMembers = (accountId: string, chatId: string, query = '', filter = 'all', offset = 0, limit = 50) =>
  socialInvoke<MemberPage>('list_members', { accountId, chatId, query, filter, offset, limit });
export const listAdministrators = (accountId: string, chatId: string) => socialInvoke<ManagedMember[]>('list_administrators', { accountId, chatId });
export const addMembers = (accountId: string, chatId: string, userIds: string[], forwardLimit = 100) =>
  socialInvoke<FailedMember[]>('add_members', { accountId, chatId, userIds, forwardLimit });
export const removeMember = (accountId: string, chatId: string, userId: string) => socialInvoke<void>('remove_member', { accountId, chatId, userId });
export const promoteMember = (accountId: string, chatId: string, userId: string, rights: AdminRights, title: string | null = null) =>
  socialInvoke<void>('promote_member', { accountId, chatId, userId, rights, title });
export const demoteMember = (accountId: string, chatId: string, userId: string) => socialInvoke<void>('demote_member', { accountId, chatId, userId });
export const restrictMember = (accountId: string, chatId: string, userId: string, rights: MemberRights, untilDate: number | null = null) =>
  socialInvoke<void>('restrict_member', { accountId, chatId, userId, rights, untilDate });
export const banMember = (accountId: string, chatId: string, userId: string, untilDate: number | null = null, revokeMessages = false) =>
  socialInvoke<void>('ban_member', { accountId, chatId, userId, untilDate, revokeMessages });
export const unbanMember = (accountId: string, chatId: string, userId: string) => socialInvoke<void>('unban_member', { accountId, chatId, userId });
export const getPrimaryInviteLink = (accountId: string, chatId: string) => socialInvoke<string | null>('get_primary_invite_link', { accountId, chatId });
export const getInviteQr = (accountId: string, chatId: string, link: string | null = null) =>
  socialInvoke<InviteQr>('get_invite_qr', { accountId, chatId, link });
export const listInviteLinks = (accountId: string, chatId: string) => socialInvoke<ManagedInviteLink[]>('list_invite_links', { accountId, chatId });
export const createInviteLink = (accountId: string, chatId: string, name: string | null, expireDate: number | null, memberLimit: number | null, requestApproval: boolean) =>
  socialInvoke<ManagedInviteLink>('create_invite_link', { accountId, chatId, name, expireDate, memberLimit, requestApproval });
export const revokeInviteLink = (accountId: string, chatId: string, link: string) => socialInvoke<void>('revoke_invite_link', { accountId, chatId, link });
export const listJoinRequests = (accountId: string, chatId: string, query = '', limit = 100) =>
  socialInvoke<ManagedJoinRequest[]>('list_join_requests', { accountId, chatId, query, limit });
export const approveJoinRequest = (accountId: string, chatId: string, userId: string) => socialInvoke<void>('approve_join_request', { accountId, chatId, userId });
export const approveAllJoinRequests = (accountId: string, chatId: string) => socialInvoke<void>('approve_all_join_requests', { accountId, chatId });
export const declineJoinRequest = (accountId: string, chatId: string, userId: string) => socialInvoke<void>('decline_join_request', { accountId, chatId, userId });
export const declineAllJoinRequests = (accountId: string, chatId: string) => socialInvoke<void>('decline_all_join_requests', { accountId, chatId });
export const listForumTopics = (accountId: string, chatId: string, query = '', limit = 100) =>
  socialInvoke<ManagedTopic[]>('list_forum_topics', { accountId, chatId, query, limit });
export const createForumTopic = (accountId: string, chatId: string, title: string) => socialInvoke<ManagedTopic>('create_forum_topic', { accountId, chatId, title });
export const editForumTopic = (accountId: string, chatId: string, topicId: number, title: string | null, closed: boolean | null) =>
  socialInvoke<void>('edit_forum_topic', { accountId, chatId, topicId, title, closed });
export const deleteForumTopic = (accountId: string, chatId: string, topicId: number) => socialInvoke<void>('delete_forum_topic', { accountId, chatId, topicId });

export const getUserProfile = (accountId: string, userId: string) => socialInvoke<ManagedProfile>('get_user_profile', { accountId, userId });
export const getChatProfile = (accountId: string, chatId: string) => socialInvoke<ManagedProfile>('get_chat_profile', { accountId, chatId });
export const getMyProfile = (accountId: string) => socialInvoke<ManagedProfile>('get_my_profile', { accountId });
export const updateMyProfile = (accountId: string, firstName: string | null, lastName: string | null, bio: string | null) =>
  socialInvoke<ManagedProfile>('update_my_profile', { accountId, firstName, lastName, bio });
export const setMyUsername = (accountId: string, username: string | null) => socialInvoke<ManagedProfile>('set_my_username', { accountId, username });
export const checkUsername = (accountId: string, username: string) => socialInvoke<boolean>('check_username', { accountId, username });
export const resolveUsername = (accountId: string, username: string) => socialInvoke<ManagedProfile>('resolve_username', { accountId, username });
export const listContacts = (accountId: string) => socialInvoke<ManagedProfile[]>('list_contacts', { accountId });
export const searchContacts = (accountId: string, query: string) => socialInvoke<ManagedProfile[]>('search_contacts', { accountId, query });
export const addContact = (accountId: string, userId: string, firstName: string, lastName: string, phone: string | null, sharePhone: boolean) =>
  socialInvoke<void>('add_contact', { accountId, userId, firstName, lastName, phone, sharePhone });
export const deleteContacts = (accountId: string, userIds: string[]) => socialInvoke<void>('delete_contacts', { accountId, userIds });
export const importPhoneContacts = (accountId: string, contacts: ImportContact[]) => socialInvoke<ManagedProfile[]>('import_phone_contacts', { accountId, contacts });
export const listBlocked = (accountId: string, offset = 0, limit = 50) => socialInvoke<BlockedPage>('list_blocked', { accountId, offset, limit });
export const blockUser = (accountId: string, userId: string) => socialInvoke<void>('block_user', { accountId, userId });
export const unblockUser = (accountId: string, userId: string) => socialInvoke<void>('unblock_user', { accountId, userId });
export const reportUser = (accountId: string, userId: string, reason: string) => socialInvoke<void>('report_user', { accountId, userId, reason });
export const reportChat = (accountId: string, chatId: string, reason: string) => socialInvoke<void>('report_chat', { accountId, chatId, reason });
