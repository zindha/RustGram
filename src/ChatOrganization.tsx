import { t, plural, formatNumber, formatDateTime, useLocale } from './i18n';
function readHiddenTabs(): string[] {
  try {
    const value: unknown = JSON.parse(document.documentElement.dataset.appearanceHiddenTabs ?? '[]');
    return Array.isArray(value) ? value.filter((tab): tab is string => typeof tab === 'string') : [];
  } catch { return []; }
}

import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { FormEvent, RefObject } from 'react';
import { applyChatAction, assignChatCategory, createChatCategory, deleteChatCategory, getChats, getTelegramFolders, listChatCategories, toApiError } from './api';
import type { ChatAction, ChatCategory, ConversationChat, TelegramFolder } from './api';
import { useConversations } from './ConversationProvider';
import { builtInTabs, matchesBuiltIn, matchesFolder, sortChats } from './chatFilters';
import type { ChatSort } from './chatFilters';
import { ErrorNotice } from './AuthPanel';

export interface ChatOrganizationState {
  folders: TelegramFolder[];
  categories: ChatCategory[];
  loading: boolean;
  busy: boolean;
  failures: string[];
  notice: string;
  load: () => Promise<void>;
  act: (chats: ConversationChat[], action: ChatAction) => Promise<void>;
  create: (name: string) => Promise<void>;
  remove: (id: number) => Promise<void>;
  assign: (category: ChatCategory, chat: ConversationChat) => Promise<void>;
}

export function useChatOrganization(): ChatOrganizationState {
  const { accountId, mergeChats, reportError } = useConversations();
  const [folders, setFolders] = useState<TelegramFolder[]>([]);
  const [categories, setCategories] = useState<ChatCategory[]>([]);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false);
  const [failures, setFailures] = useState<string[]>([]);
  const [noticeSource, setNotice] = useState<() => string>(() => () => '');
  const notice = noticeSource();
  const alive = useRef(false);
  const load = useCallback(async () => {
    setLoading(true);
    const results = await Promise.allSettled([getTelegramFolders(accountId), listChatCategories(accountId)]);
    if (!alive.current) return;
    const errors: string[] = [];
    if (results[0].status === 'fulfilled') setFolders(results[0].value.filter((folder) => folder.id !== 0));
    else errors.push(t("Telegram folders: {error}", { error: toApiError(results[0].reason).message }));
    if (results[1].status === 'fulfilled') setCategories(results[1].value);
    else errors.push(t("Local categories: {error}", { error: toApiError(results[1].reason).message }));
    for (const result of results) if (result.status === 'rejected') {
      const failure = toApiError(result.reason);
      if (failure.code === 'unauthorized' || failure.code === 'authentication_required') reportError(failure);
    }
    setFailures(errors);
    setLoading(false);
  }, [accountId, reportError]);
  useEffect(() => {
    alive.current = true;
    void load();
    return () => { alive.current = false; };
  }, [load]);

  async function run(label: string, operation: () => Promise<string[]>) {
    if (busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    setNotice(() => () => (''));
    try {
      const errors = await operation();
      if (alive.current) {
        setFailures(errors);
        setNotice(() => () => (errors.length ? plural("{label}: {count} change failed. Successful changes were saved.", "{label}: {count} changes failed. Successful changes were saved.", errors.length, { label }) : t("{label} completed.", { label })));
      }
    } catch (cause) {
      const failure = toApiError(cause);
      if (alive.current) {
        setFailures([`${label}: ${failure.message}`]);
        if (failure.code === 'unauthorized' || failure.code === 'authentication_required') reportError(failure);
      }
    } finally {
      busyRef.current = false;
      if (alive.current) setBusy(false);
    }
  }

  async function act(chats: ConversationChat[], action: ChatAction) {
    await run(plural("Update {count} chat", "Update {count} chats", chats.length), async () => {
      const errors: string[] = [];
      // Sequential requests avoid flooding Telegram; each successful response is merged immediately.
      for (const chat of chats) {
        if (!alive.current) break;
        try {
          const updated = await applyChatAction(accountId, chat, action);
          if (!alive.current) break;
          if (updated) mergeChats([updated]);
          else mergeChats(await getChats(accountId));
        } catch (cause) {
          const failure = toApiError(cause);
          errors.push(`${chat.title}: ${failure.message}`);
          if (failure.code === 'unauthorized' || failure.code === 'authentication_required') { reportError(failure); break; }
        }
      }
      return errors;
    });
  }

  async function create(name: string) {
    await run(t("Create category"), async () => {
      const category = await createChatCategory(accountId, name.trim());
      if (alive.current) setCategories((current) => [...current, category]);
      return [];
    });
  }

  async function remove(id: number) {
    await run(t("Delete category"), async () => {
      await deleteChatCategory(accountId, id);
      if (alive.current) setCategories((current) => current.filter((category) => category.id !== id));
      return [];
    });
  }

  async function assign(category: ChatCategory, chat: ConversationChat) {
    await run(t("Update category"), async () => {
      const updated = await assignChatCategory(accountId, category.id, chat.id, !category.chatIds.includes(chat.id));
      if (alive.current) setCategories((current) => current.map((item) => item.id === updated.id ? updated : item));
      return [];
    });
  }

  return { folders, categories, loading, busy, failures, notice, load, act, create, remove, assign };
}

type Organization = ChatOrganizationState;

export function ChatNavigation({ organization, selectedId, onSelect, sending, localDataButton, onLocalData, downloadsButton, onDownloads, onSearchMessages }: {
  organization: Organization; selectedId: string | null; onSelect: (chat: ConversationChat) => void; sending: boolean;
  localDataButton: RefObject<HTMLButtonElement | null>; onLocalData: () => void; onSearchMessages?: () => void;
  downloadsButton: RefObject<HTMLButtonElement | null>; onDownloads: () => void;
}) {
  const { accountId, chats, loaded, refreshing, connection, error, refresh } = useConversations();
  const locale = useLocale();
  const storageKey = `rustgram:${accountId}:default-chat-tab`;
  const [defaultTab, setDefaultTab] = useState(() => { try { return localStorage.getItem(storageKey) ?? 'All'; } catch { return 'All'; } });
  const [tab, setTab] = useState(defaultTab);
  const [query, setQuery] = useState('');
  const [sort, setSort] = useState<ChatSort>('activity');
  const [includeArchive, setIncludeArchive] = useState(false);
  const [selecting, setSelecting] = useState(false);
  const [selected, setSelected] = useState<Set<string>>(() => new Set());
  const [categoryName, setCategoryName] = useState('');
  const [manageCategories, setManageCategories] = useState(false);
  const [storageErrorSource, setStorageError] = useState<() => string>(() => () => '');
  const storageError = storageErrorSource();
  const [hiddenTabs, setHiddenTabs] = useState<string[]>(() => readHiddenTabs());
  useEffect(() => {
    const update = () => setHiddenTabs(readHiddenTabs());
    window.addEventListener('rustgram-appearance-change', update);
    return () => window.removeEventListener('rustgram-appearance-change', update);
  }, []);
  const visibleBuiltIns = builtInTabs.filter((name) => !hiddenTabs.includes(name));
  const fallbackTab = visibleBuiltIns[0] ?? 'All';
  const tabs = useMemo(() => [
    ...(visibleBuiltIns.length ? visibleBuiltIns : ['All']).map((name) => ({ id: name, title: t(name) })),
    ...organization.folders.map((folder) => ({ id: `folder:${folder.id}`, title: folder.title })),
    ...[...organization.categories].sort((a, b) => a.position - b.position).map((category) => ({ id: `category:${category.id}`, title: category.name })),
  ], [organization.folders, organization.categories, hiddenTabs, locale]);
  // Keep an unavailable saved folder until its first load finishes; then fall back safely.
  const activeTab = tabs.some((item) => item.id === tab) ? tab : builtInTabs.some((name) => name === tab) || !organization.loading ? fallbackTab : tab;
  const folder = organization.folders.find((item) => `folder:${item.id}` === activeTab);
  const category = organization.categories.find((item) => `category:${item.id}` === activeTab);
  const visible = useMemo(() => sortChats(chats.filter((chat) =>
    (activeTab === 'Archive' ? chat.isArchived : includeArchive || !chat.isArchived)
    && (folder ? matchesFolder(chat, folder) : category ? category.chatIds.includes(chat.id) : matchesBuiltIn(chat, activeTab))
    && chat.title.toLocaleLowerCase().includes(query.trim().toLocaleLowerCase())), sort, folder),
  [chats, activeTab, includeArchive, folder, category, query, sort]);
  const selectedChats = chats.filter((chat) => selected.has(chat.id));
  const shortcuts = sortChats(chats.filter((chat) => (chat.isPinned || chat.isFavorite) && (includeArchive || !chat.isArchived)), 'activity').slice(0, 8);
  const status = connection === 'online' ? t("Online · live updates") : connection === 'connecting' ? t("Connecting · showing saved chats") : t("Offline · showing saved chats");

  function toggleSelection(id: string) {
    setSelected((current) => { const next = new Set(current); if (next.has(id)) next.delete(id); else next.add(id); return next; });
  }

  function saveDefault() {
    try { localStorage.setItem(storageKey, activeTab); setDefaultTab(activeTab); setStorageError(() => () => ('')); }
    catch { setStorageError(() => () => (t("Could not save your default tab on this device."))); }
  }

  function submitCategory(event: FormEvent) {
    event.preventDefault();
    if (categoryName.trim()) void organization.create(categoryName);
  }

  return <aside className="chat-sidebar" aria-labelledby="chats-heading">
    <div className="sidebar-heading"><h1 id="chats-heading">{t("Chats")}</h1><div className="sidebar-heading-actions">
      {onSearchMessages && <button className="secondary-button" type="button" onClick={onSearchMessages}>{t("Search messages")}</button>}
      <button className="secondary-button" type="button" disabled={refreshing || organization.loading || organization.busy} onClick={() => { void refresh(); void organization.load(); }}>{t("Refresh")}</button>
    </div></div>
    <p className="list-note" role="status">{status}</p>
    {error && <ErrorNotice error={error} />}
    <nav className="chat-tabs" aria-label={t("Chat views")}>{tabs.map((item) => <button type="button" key={item.id} data-tab={item.id} aria-current={activeTab === item.id ? 'page' : undefined} onClick={() => setTab(item.id)}>{item.title}</button>)}</nav>
    <div className="chat-controls">
      <label htmlFor="chat-search">{t("Search chat titles")}</label><input id="chat-search" dir="auto" type="search" value={query} onChange={(event) => setQuery(event.target.value)} />
      <div className="chat-control-row"><label htmlFor="chat-sort">{t("Sort by")}</label><select id="chat-sort" value={sort} onChange={(event) => setSort(event.target.value as ChatSort)}><option value="activity">{t("Last activity")}</option><option value="unread">{t("Unread count")}</option><option value="title">{t("Title")}</option></select></div>
      <div className="chat-control-row"><label className="check-label"><input type="checkbox" checked={includeArchive} disabled={activeTab === 'Archive'} onChange={(event) => setIncludeArchive(event.target.checked)} />{t("Include archived")}</label><button className="text-button" type="button" onClick={saveDefault} disabled={defaultTab === activeTab}>{defaultTab === activeTab ? t("Default view") : t("Set as default")}</button></div>
      {storageError && <p className="organization-error" role="alert">{storageError}</p>}
      {folder && folder.contacts !== folder.nonContacts && <p className="field-hint">{t(folder.contacts ? 'Contact status is unavailable. This folder includes all private chats, not just contacts.' : 'Contact status is unavailable. This folder includes all private chats, not just non-contacts.')}</p>}
      <div className="chat-control-row"><p className="field-hint chat-counter" role="status">{plural("{visible} of {count} chat", "{visible} of {count} chats", chats.length, { visible: formatNumber(visible.length) })}</p><button type="button" className="secondary-button" disabled={organization.busy} aria-pressed={selecting} onClick={() => { setSelecting(!selecting); setSelected(new Set()); }}>{selecting ? t("Done selecting") : t("Select chats")}</button></div>
    </div>
    {shortcuts.length > 0 && <div className="chat-shortcuts" role="group" aria-label={t("Pinned and favorite quick switch")}>{shortcuts.map((chat) => <button className="secondary-button" key={chat.id} type="button" disabled={sending} onClick={() => onSelect(chat)} aria-label={`${t('Open {title}', { title: chat.title })}${chat.isPinned ? t(', pinned') : ''}${chat.isFavorite ? t(', favorite') : ''}`}><bdi>{chat.title}</bdi></button>)}</div>}
    {selecting && <div className="bulk-actions" role="group" aria-label={t("Bulk chat actions")}><strong>{plural("{count} chat selected", "{count} chats selected", selectedChats.length)}</strong><button type="button" className="text-button" disabled={organization.busy || !visible.length} onClick={() => setSelected(new Set(visible.map((chat) => chat.id)))}>{t("Select visible")}</button><button type="button" className="text-button" disabled={organization.busy || !selected.size} onClick={() => setSelected(new Set())}>{t("Clear selection")}</button><ActionButtons chats={selectedChats} organization={organization} bulk /></div>}
    <OrganizationFeedback organization={organization} />
    <div className="chat-list-region" aria-busy={refreshing || !loaded}>
      {!loaded && <p className="list-status" role="status">{t("Loading saved chats…")}</p>}
      {loaded && visible.length === 0 && <div className="list-empty"><h2>{chats.length ? t("No matching chats") : t("No saved chats")}</h2><p>{chats.length ? t("Try another view or search title.") : t("Refresh when connected to load your Telegram chats.")}</p></div>}
      <ul className="chat-list">{visible.map((chat) => <li key={chat.id} className="chat-list-row">
        {selecting && <input className="chat-checkbox" type="checkbox" aria-label={t("Select {title}", { title: chat.title })} checked={selected.has(chat.id)} disabled={organization.busy} onChange={() => toggleSelection(chat.id)} />}
        <button type="button" className={`chat-item${selectedId === chat.id ? ' selected' : ''}`} aria-pressed={selectedId === chat.id} disabled={sending} onClick={() => selecting ? toggleSelection(chat.id) : onSelect(chat)}>
          <span className="chat-title"><bdi>{chat.title}</bdi><span className="chat-metadata">{[t(({ private: 'Private chat', bot: 'Bot', group: 'Group', supergroup: 'Supergroup', channel: 'Channel' })[chat.chatType]), chat.isPinned && t("Pinned"), chat.isFavorite && t("Favorite"), chat.isMuted && t("Muted"), chat.isArchived && t("Archived")].filter(Boolean).join(' · ')}</span></span>
          {chat.unreadCount > 0 && <span className="unread-count" aria-label={plural("{count} unread message", "{count} unread messages", chat.unreadCount)}>{formatNumber(chat.unreadCount)}</span>}
        </button>
      </li>)}</ul>
    </div>
    <div className="category-tools"><button type="button" className="text-button" aria-expanded={manageCategories} onClick={() => setManageCategories(!manageCategories)}>{t("Manage local categories")}</button>
      {manageCategories && <div className="category-management"><form onSubmit={submitCategory}><label htmlFor="category-name">{t("New category")}</label><input id="category-name" dir="auto" value={categoryName} maxLength={64} onChange={(event) => setCategoryName(event.target.value)} required /><button type="submit" className="secondary-button" disabled={organization.busy || !categoryName.trim()}>{t("Create category")}</button></form>
        {organization.categories.map((item) => <div className="chat-control-row" key={item.id}><bdi>{item.name}</bdi><button className="secondary-button" type="button" disabled={organization.busy} aria-label={t("Delete category {name}", { name: item.name })} onClick={() => void organization.remove(item.id)}>{t("Delete")}</button></div>)}<p className="field-hint">{t("Categories are local to this account. Deleting one does not delete its chats.")}</p></div>}
    </div>
    <div className="sidebar-footer"><div className="sidebar-footer-actions"><button ref={localDataButton} className="secondary-button" type="button" onClick={onLocalData}>{t("Local data")}</button><button ref={downloadsButton} className="secondary-button" type="button" aria-haspopup="dialog" onClick={onDownloads}>{t("Downloads")}</button></div><p>{t("Unsent drafts are stored only in the encrypted local database.")}</p></div>
  </aside>;
}

function OrganizationFeedback({ organization }: { organization: Organization }) {
  return <div className="organization-feedback" aria-live="polite">{organization.loading && <p className="field-hint">{t("Loading folders and categories…")}</p>}{organization.notice && <p className="field-hint">{organization.notice}</p>}{organization.failures.length > 0 && <div role="alert" className="organization-error"><p>{t("Some changes could not be completed:")}</p><ul>{organization.failures.map((failure, index) => <li key={index}>{failure}</li>)}</ul></div>}</div>;
}

function ActionButtons({ chats, organization, bulk = false }: { chats: ConversationChat[]; organization: Organization; bulk?: boolean }) {
  const all = (flag: 'isPinned' | 'isMuted' | 'isArchived' | 'isFavorite') => chats.length > 0 && chats.every((chat) => chat[flag]);
  const actions: { label: string; action: ChatAction }[] = [
    ...(!bulk ? [{ label: all('isPinned') ? t("Unpin") : t("Pin"), action: all('isPinned') ? 'unpin' as const : 'pin' as const }] : []),
    { label: all('isMuted') ? t("Unmute") : t("Mute"), action: all('isMuted') ? 'unmute' : 'mute' },
    { label: all('isArchived') ? t("Unarchive") : t("Archive"), action: all('isArchived') ? 'unarchive' : 'archive' },
    { label: all('isFavorite') ? t("Unfavorite") : t("Favorite"), action: all('isFavorite') ? 'unfavorite' : 'favorite' },
    { label: t("Mark read"), action: 'read' },
    ...(!bulk ? [{ label: t("Mark unread"), action: 'unread' as const }, { label: t("Sync mute status"), action: 'notifications' as const }] : []),
  ];
  return <div className="chat-action-buttons">{actions.map(({ label, action }) => <button type="button" className="secondary-button" key={action} disabled={organization.busy || !chats.length} onClick={() => void organization.act(chats, action)}>{t(label)}</button>)}</div>;
}

export function SelectedChatActions({ chat, organization }: { chat: ConversationChat; organization: Organization }) {
  return <section className="selected-chat-actions" aria-label={t("Actions for {title}", { title: chat.title })} aria-busy={organization.busy}>
    <ActionButtons chats={[chat]} organization={organization} />
    {organization.categories.length > 0 && <details><summary>{t("Assign local categories")}</summary><div className="category-assignments">{organization.categories.map((category) => <label className="check-label" key={category.id}><input type="checkbox" checked={category.chatIds.includes(chat.id)} disabled={organization.busy} onChange={() => void organization.assign(category, chat)} /><bdi>{category.name}</bdi></label>)}</div></details>}
    {chat.isMuted && <p className="field-hint">{chat.muteUntil && chat.muteUntil < 2_147_483_647 ? t("Muted until {date}", { date: formatDateTime(new Date(chat.muteUntil * 1000)) }) : t("Muted until you unmute this chat.")}</p>}
  </section>;
}
