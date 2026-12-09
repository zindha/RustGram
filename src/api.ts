import { invoke, isTauri } from '@tauri-apps/api/core';

export type LoginStatus = 'phone' | 'code' | 'password' | 'authenticated';

export type LoginRequest =
  | { action: 'status' }
  | { action: 'phone'; phone: string }
  | { action: 'code'; code: string }
  | { action: 'password'; password: string };

export interface LoginResponse {
  status: LoginStatus;
}

export interface CachedAccount {
  id: string;
  displayName: string | null;
}

export interface AccountInfo {
  id: string;
  displayName: string | null;
  active: boolean;
}

export interface TwoFactorStatus {
  enabled: boolean;
  hint: string | null;
  hasRecovery: boolean;
  emailUnconfirmedPattern: string | null;
  pendingResetDate: number | null;
}

export interface ActiveSessionInfo {
  id: string;
  deviceModel: string;
  platform: string;
  systemVersion: string;
  applicationName: string;
  applicationVersion: string;
  location: string;
  ipAddress: string;
  logInDate: number;
  lastActiveDate: number;
  current: boolean;
  passwordPending: boolean;
  unconfirmed: boolean;
}

export interface ActiveSessionsInfo {
  inactiveSessionTtlDays: number;
  sessions: ActiveSessionInfo[];
}

export interface QrLoginInfo {
  flowId: string;
  url: string;
  svg: string;
  expires: number;
}

export interface QrLoginEvent {
  flowId: string;
  status: 'url' | 'password' | 'authenticated' | 'error';
  url?: string;
  svg?: string;
  expires?: number;
  accountId?: string;
  message?: string;
}

export interface ConversationChat {
  accountId: string;
  id: string;
  title: string;
  unreadCount: number;
  readInboxMaxId: number;
  readOutboxMaxId: number;
  lastMessageId: number;
  lastMessageDate: number;
  revision: number;
  chatType: 'private' | 'bot' | 'group' | 'supergroup' | 'channel';
  isPinned: boolean;
  isArchived: boolean;
  isMuted: boolean;
  isFavorite: boolean;
  isAdmin: boolean;
  isCreator: boolean;
  muteUntil: number | null;
}

export interface TelegramFolder {
  id: number;
  title: string;
  emoticon: string | null;
  contacts: boolean;
  nonContacts: boolean;
  groups: boolean;
  broadcasts: boolean;
  bots: boolean;
  excludeMuted: boolean;
  excludeRead: boolean;
  excludeArchived: boolean;
  pinnedPeers: number[];
  includePeers: number[];
  excludePeers: number[];
}

export interface ChatCategory {
  id: number;
  name: string;
  position: number;
  chatIds: string[];
}

export type ChatAction = 'pin' | 'unpin' | 'mute' | 'unmute' | 'archive' | 'unarchive' | 'favorite' | 'unfavorite' | 'unread' | 'read' | 'notifications';

export function getTelegramFolders(accountId: string): Promise<TelegramFolder[]> {
  return telegramInvoke('get_telegram_folders', { accountId });
}

export function listChatCategories(accountId: string): Promise<ChatCategory[]> {
  return telegramInvoke('list_chat_categories', { accountId });
}

export function createChatCategory(accountId: string, name: string): Promise<ChatCategory> {
  return telegramInvoke('create_chat_category', { accountId, name });
}

export function deleteChatCategory(accountId: string, categoryId: number): Promise<void> {
  return telegramInvoke('delete_chat_category', { accountId, categoryId });
}

export function assignChatCategory(accountId: string, categoryId: number, chatId: string, assigned: boolean): Promise<ChatCategory> {
  return telegramInvoke('assign_chat_category', { accountId, categoryId, chatId, assigned });
}

export async function applyChatAction(accountId: string, chat: ConversationChat, action: ChatAction): Promise<ConversationChat | null> {
  const args = { accountId, chatId: chat.id };
  switch (action) {
    case 'pin': case 'unpin': return telegramInvoke('set_chat_pinned', { ...args, pinned: action === 'pin' });
    case 'mute': case 'unmute': return telegramInvoke('set_chat_muted', { ...args, muted: action === 'mute', until: null });
    case 'archive': case 'unarchive': return telegramInvoke('set_chat_archived', { ...args, archived: action === 'archive' });
    case 'favorite': case 'unfavorite': return telegramInvoke('set_chat_favorite', { ...args, favorite: action === 'favorite' });
    case 'unread': return telegramInvoke('mark_chat_unread', args);
    case 'notifications': return telegramInvoke('refresh_chat_notifications', args);
    case 'read':
      if (chat.lastMessageId > 0) await markChatRead(accountId, chat.id, chat.lastMessageId);
      return null;
  }
}
export type OutboxStatus = 'queued' | 'sending' | 'uncertain' | 'sent' | 'failed' | 'cancelled';

export interface TextEntity {
  kind: string;
  offset: number;
  length: number;
  url: string | null;
  language: string | null;
}

export type MessageFormat = 'plain' | 'markdown';

export interface OutboxItem {
  accountId: string;
  media?: OutboxMediaItem[];
  clientId: string;
  chatId: string;
  text: string;
  entities: TextEntity[];
  replyToId: number | null;
  sequence: number;
  state: OutboxStatus;
  createdAt: number;
  updatedAt: number;
  attempts: number;
  nextAttemptAt: number | null;
  messageId: number | null;
  messageDate: number | null;
  errorCode: string | null;
  errorMessage: string | null;
  canRetry: boolean;
  canCancel: boolean;
  cacheSynced: boolean;
  revision: number;
  silent: boolean;
  /** Unix timestamp in seconds, or null for immediate delivery. */
  scheduleDate: number | null;
  sendWhenOnline: boolean;
}

export interface OutboxMediaItem {
  assetId: string;
  kind: string;
  randomId: string;
  messageId: number | null;
}

export interface DownloadItem {
  id: string;
  accountId: string;
  chatId: string;
  messageId: number;
  fileName: string;
  destination: string;
  state: 'queued' | 'downloading' | 'paused' | 'completed' | 'failed' | 'cancelled';
  transferred: number;
  total: number;
  error: string | null;
  canCancel: boolean;
  canRetry: boolean;
  createdAt: number;
  updatedAt: number;
  revision?: number;
}



export interface MessageReaction {
  emoji: string;
  count: number;
  chosen: boolean;
}

export interface MessagePollOption {
  text: string;
  votes: number;
  correct: boolean;
}

export interface MessagePoll {
  id: number;
  question: string;
  options: MessagePollOption[];
  totalVoters: number;
  closed: boolean;
  anonymous: boolean;
  multiple: boolean;
  quiz: boolean;
  correctOptionIds: number[];
  explanation: string | null;
}

export type PollView = MessagePoll;

export interface InlineKeyboardButton {
  text: string;
  action: 'callback' | 'url' | 'copy' | 'disabled' | 'unsupported';
  value: string | null;
}

export interface ConversationMessage {
  accountId: string;
  id: number;
  chatId: string;
  text: string;
  entities: TextEntity[];
  replyToId: number | null;
  quoteText: string | null;
  outgoing: boolean;
  documentName: string | null;
  hasDocument: boolean;
  date: number;
  editDate: number | null;
  revision: number;
  reactions: MessageReaction[];
  poll: MessagePoll | null;
  inlineKeyboard?: InlineKeyboardButton[][];
}

export interface SearchHit {
  chatId: string;
  chatTitle: string;
  message: ConversationMessage;
}

export interface MessageLinkTarget {
  chatId: string;
  messageId: number;
}

export interface SendOptions {
  silent?: boolean;
  /** Unix timestamp in seconds. */
  scheduleDate?: number | null;
  sendWhenOnline?: boolean;
  format?: MessageFormat;
}

export interface ChatDraft {
  accountId: string;
  chatId: string;
  text: string;
  replyToId: number | null;
  updatedAt: number;
}

export interface MessagePage {
  accountId: string;
  chatId: string;
  messages: ConversationMessage[];
  nextBeforeId: number | null;
  hasMore: boolean;
  revision: number;
  source: 'cache' | 'server';
  deletedIds: number[];
}

export type RetentionPolicy = 'keep_all' | 'days_30' | 'days_90' | 'days_365';
export interface LocalDataSettings {
  retention: RetentionPolicy;
  protection: 'windows_dpapi_sqlcipher';
}
export interface LocalDataClearResult {
  messagesRemoved: number;
  outboxItemsRemoved: number;
}

export type ConnectionState = 'connecting' | 'online' | 'offline' | 'authentication_required' | 'error';
export interface ConversationEvent {
  accountId: string;
  revision: number;
  change:
    | { kind: 'chats'; chats: ConversationChat[] }
    | { kind: 'outbox'; items: OutboxItem[] }
    | { kind: 'messages'; chatId: string; messages: ConversationMessage[]; chat: ConversationChat }
    | { kind: 'deleted'; chatId: string; messageIds: number[]; chat: ConversationChat | null }
    | { kind: 'read'; chat: ConversationChat }
    | { kind: 'connection'; state: ConnectionState; detail: string | null }
    | { kind: 'resync'; chatId: string | null }
    | { kind: 'local_data_cleared'; removedClientIds: string[]; cutoff: number | null };
}

export interface ApiError {
  code: string;
  message: string;
  retryAfterSeconds?: number;
}

export const desktopAvailable = isTauri();

function desktopInvoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  if (!desktopAvailable) {
    return Promise.reject({
      code: 'desktop_required',
      message: 'Launch the RustGram desktop app to connect to Telegram.',
    } satisfies ApiError);
  }
  return invoke<T>(command, args);
}

export function login(request: LoginRequest): Promise<LoginResponse> {
  return desktopInvoke<LoginResponse>('login', { request });
}

export function beginAddAccount(): Promise<LoginResponse> {
  return telegramInvoke<LoginResponse>('begin_add_account');
}

export function cancelAddAccount(): Promise<void> {
  return telegramInvoke<void>('cancel_add_account');
}

export function listAccounts(): Promise<AccountInfo[]> {
  return telegramInvoke<AccountInfo[]>('list_accounts');
}

export function switchAccount(accountId: string): Promise<AccountInfo> {
  return telegramInvoke<AccountInfo>('switch_account', { accountId });
}

export function logoutAccount(accountId: string): Promise<void> {
  return telegramInvoke<void>('logout', { accountId });
}

export function getTwoFactorStatus(accountId: string): Promise<TwoFactorStatus> {
  return telegramInvoke<TwoFactorStatus>('get_two_factor_status', { accountId });
}

export function enableTwoFactor(accountId: string, request: { password: string; hint?: string; email?: string }): Promise<TwoFactorStatus> {
  return telegramInvoke<TwoFactorStatus>('enable_two_factor', { accountId, request });
}

export function changeTwoFactor(accountId: string, request: { currentPassword: string; newPassword: string; hint?: string }): Promise<TwoFactorStatus> {
  return telegramInvoke<TwoFactorStatus>('change_two_factor', { accountId, request });
}

export function disableTwoFactor(accountId: string, request: { password: string }): Promise<TwoFactorStatus> {
  return telegramInvoke<TwoFactorStatus>('disable_two_factor', { accountId, request });
}

export function confirmTwoFactorEmail(accountId: string, request: { code: string }): Promise<TwoFactorStatus> {
  return telegramInvoke<TwoFactorStatus>('confirm_two_factor_email', { accountId, request });
}

export function listActiveSessions(accountId: string): Promise<ActiveSessionsInfo> {
  return telegramInvoke<ActiveSessionsInfo>('list_active_sessions', { accountId });
}

export function terminateActiveSession(accountId: string, sessionId: string): Promise<void> {
  return telegramInvoke<void>('terminate_active_session', { accountId, sessionId });
}

export function terminateOtherSessions(accountId: string): Promise<void> {
  return telegramInvoke<void>('terminate_other_sessions', { accountId });
}

export function startQrLogin(): Promise<QrLoginInfo> {
  return telegramInvoke<QrLoginInfo>('start_qr_login');
}

export function cancelQrLogin(): Promise<void> {
  return telegramInvoke<void>('cancel_qr_login');
}

export function getConversationBootstrap(): Promise<CachedAccount | null> {
  return telegramInvoke<CachedAccount | null>('get_conversation_bootstrap');
}

export function getChats(accountId: string): Promise<ConversationChat[]> {
  return telegramInvoke<ConversationChat[]>('get_chats', { accountId });
}

export function refreshChats(accountId: string): Promise<ConversationChat[]> {
  return telegramInvoke<ConversationChat[]>('refresh_chats', { accountId });
}

export function initUpdates(accountId: string): Promise<void> {
  return telegramInvoke<void>('init_updates', { accountId });
}

export function sendMessage(accountId: string, chatId: string, text: string, clientId: string, replyToId: number | null = null, options: SendOptions = {}): Promise<OutboxItem> {
  return telegramInvoke<OutboxItem>('send_message', {
    accountId,
    chatId,
    text,
    clientId,
    replyToId,
    silent: options.silent ?? false,
    scheduleDate: options.scheduleDate ?? null,
    sendWhenOnline: options.sendWhenOnline ?? false,
    format: options.format ?? 'plain',
  });
}

export function searchMessages(accountId: string, query: string, chatId: string | null = null, limit = 50): Promise<SearchHit[]> {
  return telegramInvoke<SearchHit[]>('search_messages', { accountId, chatId, query, limit });
}

export function getMessageContext(accountId: string, chatId: string, messageId: number, limit = 40): Promise<ConversationMessage[]> {
  return telegramInvoke<ConversationMessage[]>('get_message_context', { accountId, chatId, messageId, limit });
}

export function setMessageReaction(accountId: string, chatId: string, messageId: number, emoji: string, active: boolean): Promise<ConversationMessage> {
  return telegramInvoke<ConversationMessage>('set_message_reaction', { accountId, chatId, messageId, emoji, active });
}

export function listPinnedMessages(accountId: string, chatId: string): Promise<ConversationMessage[]> {
  return telegramInvoke<ConversationMessage[]>('list_pinned_messages', { accountId, chatId });
}

export function sendPoll(accountId: string, chatId: string, question: string, options: string[], anonymous: boolean, multiple: boolean, correct: number[] | null = null, explanation: string | null = null): Promise<ConversationMessage> {
  return telegramInvoke<ConversationMessage>('send_poll', { accountId, chatId, question, options, anonymous, multiple, correct, explanation });
}

export function votePoll(accountId: string, chatId: string, messageId: number, options: number[]): Promise<PollView> {
  return telegramInvoke<PollView>('vote_poll', { accountId, chatId, messageId, options });
}

export function getPoll(accountId: string, chatId: string, messageId: number): Promise<PollView> {
  return telegramInvoke<PollView>('get_poll', { accountId, chatId, messageId });
}

export function addPollOption(accountId: string, chatId: string, messageId: number, option: string): Promise<PollView> {
  return telegramInvoke<PollView>('add_poll_option', { accountId, chatId, messageId, option });
}

export function stopPoll(accountId: string, chatId: string, messageId: number): Promise<PollView> {
  return telegramInvoke<PollView>('stop_poll', { accountId, chatId, messageId });
}

export function translateMessage(accountId: string, chatId: string, messageId: number, toLang: 'en' | 'ar'): Promise<string> {
  return telegramInvoke<string>('translate_message', { accountId, chatId, messageId, toLang });
}

export function transcribeAudio(accountId: string, chatId: string, messageId: number): Promise<string> {
  return telegramInvoke<string>('transcribe_audio', { accountId, chatId, messageId });
}

export interface BotCallbackResult {
  message: string | null;
  alert: boolean;
  url: string | null;
}

export function pressBotButton(accountId: string, chatId: string, messageId: number, data: string): Promise<BotCallbackResult> {
  return telegramInvoke<BotCallbackResult>('press_bot_button', { accountId, chatId, messageId, data });
}

export interface BotCommand {
  command: string;
  description: string;
}

export function getBotCommands(accountId: string, userId: number): Promise<BotCommand[]> {
  return telegramInvoke<BotCommand[]>('bot_commands', { accountId, userId });
}

export interface WelcomeMessage {
  id: number;
  text: string;
  date: number;
}

export function getWelcomeMessages(accountId: string, chatId: string): Promise<WelcomeMessage[]> {
  return telegramInvoke<WelcomeMessage[]>('welcome_messages', { accountId, chatId });
}

export function resolveMessageLink(accountId: string, link: string): Promise<MessageLinkTarget> {
  return telegramInvoke<MessageLinkTarget>('resolve_message_link', { accountId, link });
}

export function editMessage(accountId: string, chatId: string, messageId: number, text: string, format: MessageFormat = 'plain'): Promise<ConversationMessage> {
  return telegramInvoke('edit_message', { accountId, chatId, messageId, text, format });
}

export function deleteMessage(accountId: string, chatId: string, messageId: number, forEveryone: boolean): Promise<void> {
  return telegramInvoke('delete_message', { accountId, chatId, messageId, forEveryone });
}

export function getPinnedMessage(accountId: string, chatId: string): Promise<ConversationMessage | null> {
  return telegramInvoke('get_pinned_message', { accountId, chatId });
}

export function setMessagePinned(accountId: string, chatId: string, messageId: number, pinned: boolean): Promise<void> {
  return telegramInvoke('set_message_pinned', { accountId, chatId, messageId, pinned });
}

export function listDrafts(accountId: string): Promise<ChatDraft[]> {
  return telegramInvoke('list_drafts', { accountId });
}

export function saveDraft(accountId: string, chatId: string, text: string, replyToId: number | null = null): Promise<ChatDraft | null> {
  return telegramInvoke('save_draft', { accountId, chatId, text, replyToId });
}

export function deleteDraft(accountId: string, chatId: string): Promise<void> {
  return telegramInvoke('delete_draft', { accountId, chatId });
}

export function listOutbox(accountId: string): Promise<OutboxItem[]> {
  return telegramInvoke<OutboxItem[]>('list_outbox', { accountId });
}

export function retryOutbox(accountId: string, clientId: string): Promise<OutboxItem> {
  return telegramInvoke<OutboxItem>('retry_outbox', { accountId, clientId });
}

export function cancelOutbox(accountId: string, clientId: string): Promise<OutboxItem> {
  return telegramInvoke<OutboxItem>('cancel_outbox', { accountId, clientId });
}

export function getLocalDataSettings(accountId: string): Promise<LocalDataSettings> {
  return telegramInvoke<LocalDataSettings>('get_local_data_settings', { accountId });
}

export function setLocalDataRetention(accountId: string, retention: RetentionPolicy): Promise<LocalDataSettings> {
  return telegramInvoke<LocalDataSettings>('set_local_data_retention', { accountId, retention });
}

export function clearCachedHistory(accountId: string): Promise<LocalDataClearResult> {
  return telegramInvoke<LocalDataClearResult>('clear_cached_history', { accountId });
}

// These commands return sanitized, user-readable native errors as strings.
function telegramInvoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  return desktopInvoke<T>(command, args).catch((cause: unknown) => {
    throw typeof cause === 'string'
      ? { code: 'telegram_error', message: cause } satisfies ApiError
      : toApiError(cause);
  });
}

export function getCurrentAccountId(): Promise<string> {
  return telegramInvoke<string>('get_current_account_id');
}

export function getMessages(accountId: string, chatId: string, beforeId: number | null = null): Promise<MessagePage> {
  return telegramInvoke<MessagePage>('get_messages', { accountId, chatId, beforeId });
}

export function refreshMessages(accountId: string, chatId: string, beforeId: number | null = null): Promise<MessagePage> {
  return telegramInvoke<MessagePage>('refresh_messages', { accountId, chatId, beforeId });
}

export function markChatRead(accountId: string, chatId: string, maxId: number): Promise<void> {
  return telegramInvoke<void>('mark_chat_read', { accountId, chatId, maxId });
}

export function forwardWithoutAuthor(accountId: string, fromChatId: string, messageId: number, toChatId: string): Promise<number> {
  return telegramInvoke<number>('forward_without_author', { accountId, fromChatId, messageId, toChatId });
}

export function saveDocumentOriginal(accountId: string, chatId: string, messageId: number, saveDir: string): Promise<string> {
  return telegramInvoke<string>('save_document_original', { accountId, chatId, messageId, saveDir });
}

export function startDocumentDownload(accountId: string, chatId: string, messageId: number, saveDir: string): Promise<DownloadItem> {
  return telegramInvoke<DownloadItem>('start_document_download', { accountId, chatId, messageId, saveDir });
}

export function listDownloads(accountId: string): Promise<DownloadItem[]> {
  return telegramInvoke<DownloadItem[]>('list_downloads', { accountId });
}

export function cancelDownload(accountId: string, downloadId: string): Promise<DownloadItem> {
  return telegramInvoke<DownloadItem>('cancel_download', { accountId, downloadId });
}

export function pauseDownload(accountId: string, downloadId: string): Promise<DownloadItem> {
  return telegramInvoke<DownloadItem>('pause_download', { accountId, downloadId });
}

export function retryDownload(accountId: string, downloadId: string): Promise<DownloadItem> {
  return telegramInvoke<DownloadItem>('retry_download', { accountId, downloadId });
}

// Only the backend's explicitly structured, user-safe errors may reach the UI.
// Transport errors and arbitrary strings can contain internal implementation details.
export function toApiError(value: unknown): ApiError {
  if (typeof value === 'string') {
    try {
      value = JSON.parse(value) as unknown;
    } catch {
      return unexpectedError();
    }
  }
  if (
    typeof value !== 'object' || value === null ||
    !('code' in value) || typeof value.code !== 'string' ||
    !('message' in value) || typeof value.message !== 'string'
  ) {
    return unexpectedError();
  }
  const error: ApiError = { code: value.code, message: value.message };
  if (
    'retryAfterSeconds' in value &&
    typeof value.retryAfterSeconds === 'number' &&
    Number.isFinite(value.retryAfterSeconds) && value.retryAfterSeconds > 0
  ) {
    error.retryAfterSeconds = Math.ceil(value.retryAfterSeconds);
  }
  return error;
}

function unexpectedError(): ApiError {
  return {
    code: 'unexpected_error',
    message: 'RustGram could not complete the request. Check your connection and try again.',
  };
}
