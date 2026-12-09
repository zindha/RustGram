import { t, formatNumber } from './i18n';
import { useEffect, useRef, useState } from 'react';
import type { FormEvent } from 'react';
import { ErrorNotice } from './AuthPanel';
import { deleteDraft, getBotCommands, listDrafts, saveDraft, sendMessage, toApiError } from './api';
import type { ApiError, BotCommand, ConversationChat, ConversationMessage } from './api';
import { ConversationProvider, useConversations } from './ConversationProvider';
import { ChatHeader } from './ChatHeader';
import { MessageHistory } from './MessageHistory';
import { LocalDataPanel } from './LocalDataPanel';
import { DownloadsPanel } from './DownloadsPanel';
import { PollDialog } from './PollDialog';
import { ChatNavigation, SelectedChatActions, useChatOrganization } from './ChatOrganization';
import { SearchDialog } from './SearchPanel';
import type { SearchScope } from './SearchPanel';
import { ChatInfoPanel, ContactsPanel, ProfilePanel, SocialLauncher } from './SocialPanels';
import { PrivacyPanel } from './PrivacyPanel';
import { MediaComposer } from './MediaComposer';
import { ChatWallpaper, MediaGallery, MediaSettingsPanel } from './MediaLibrary';

interface ChatWorkspaceProps {
  accountId: string;
  onUnauthorized: (error: ApiError) => void;
}

type ReplyTarget = { id: number; text: string };
type ComposerOptions = { silent: boolean; schedule: string; sendWhenOnline: boolean };
type ComposerDraft = { text: string; reply: ReplyTarget | null; options: ComposerOptions };
type FocusTarget = { chatId: string; messageId: number; token: number };
const DEFAULT_COMPOSER_OPTIONS: ComposerOptions = { silent: false, schedule: '', sendWhenOnline: false };
export function ChatWorkspace({ accountId, onUnauthorized }: ChatWorkspaceProps) {
  return <ConversationProvider key={accountId} accountId={accountId} onUnauthorized={onUnauthorized}><Workspace /></ConversationProvider>;
}

function Workspace() {
  const { accountId, chats, connection, reportError, mergeOutbox, refresh } = useConversations();
  const organization = useChatOrganization();
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [text, setText] = useState('');
  const [reply, setReply] = useState<ReplyTarget | null>(null);
  const [options, setOptions] = useState<ComposerOptions>({ ...DEFAULT_COMPOSER_OPTIONS });
  const [sending, setSending] = useState(false);
  const [sendError, setSendError] = useState<ApiError | null>(null);
  const [scheduleErrorSource, setScheduleError] = useState<() => string>(() => () => '');
  const scheduleError = scheduleErrorSource();
  const [queueUnconfirmedKey, setQueueUnconfirmedKey] = useState<string | null>(null);
  const [queueNoticeSource, setQueueNotice] = useState<() => string>(() => () => '');
  const queueNotice = queueNoticeSource();
  const [search, setSearch] = useState<{ scope: SearchScope } | null>(null);
  const [focusTarget, setFocusTarget] = useState<FocusTarget | null>(null);
  const [workspaceNoticeSource, setWorkspaceNotice] = useState<() => string>(() => () => '');
  const workspaceNotice = workspaceNoticeSource();
  const [pollOpen, setPollOpen] = useState(false);
  const [botCommands, setBotCommands] = useState<BotCommand[]>([]);
  const botCommandsFor = useRef('');
  const focusSerial = useRef(0);
  const [localDataOpen, setLocalDataOpen] = useState(false);
  const [downloadsOpen, setDownloadsOpen] = useState(false);
  const [galleryOpen, setGalleryOpen] = useState(false);
  const [mediaSettingsOpen, setMediaSettingsOpen] = useState(false);
  const [socialPanel, setSocialPanel] = useState<'info' | 'contacts' | 'profile' | null>(null);
  const [privacyOpen, setPrivacyOpen] = useState(false);
  const [profileUserId, setProfileUserId] = useState<string | null>(null);
  const downloadsButton = useRef<HTMLButtonElement>(null);
  const localDataButton = useRef<HTMLButtonElement>(null);
  const wasLocalDataOpen = useRef(false);
  useEffect(() => {
    if (wasLocalDataOpen.current && !localDataOpen) localDataButton.current?.focus();
    wasLocalDataOpen.current = localDataOpen;
  }, [localDataOpen]);
  const drafts = useRef(new Map<string, ComposerDraft>());
  const editedDrafts = useRef(new Set<string>());
  const draftWrites = useRef(new Map<string, Promise<void>>());
  const draftTimer = useRef<number | undefined>(undefined);
  const replyRef = useRef<ReplyTarget | null>(null);
  const optionsRef = useRef<ComposerOptions>({ ...DEFAULT_COMPOSER_OPTIONS });
  const pendingIntents = useRef(new Map<string, string>());
  const sendingRef = useRef(false);
  const mounted = useRef(false);
  const selectedChatIdRef = useRef<string | null>(null);
  const textRef = useRef('');
  const composerRef = useRef<HTMLTextAreaElement>(null);
  const selectedChat = chats.find((chat) => chat.id === selectedId);
  const online = connection === 'online';
  const commandPrefix = /^\/([a-z0-9_]*)$/i.exec(text)?.[1];
  useEffect(() => {
    if (!selectedChat || selectedChat.chatType !== 'bot' || commandPrefix === undefined) {
      setBotCommands([]);
      return;
    }
    if (botCommandsFor.current === selectedChat.id) return;
    botCommandsFor.current = selectedChat.id;
    const userId = Number(selectedChat.id);
    if (!Number.isSafeInteger(userId) || userId <= 0) { setBotCommands([]); return; }
    let active = true;
    void getBotCommands(accountId, userId).then((commands) => { if (active) setBotCommands(commands); }).catch(() => { if (active) setBotCommands([]); });
    return () => { active = false; };
  }, [accountId, commandPrefix, selectedChat]);
  const currentIntentKey = selectedChat
    ? JSON.stringify([accountId, selectedChat.id, text, reply?.id ?? null, options.silent, options.schedule, options.sendWhenOnline])
    : null;
  const canRetryQueue = currentIntentKey !== null && currentIntentKey === queueUnconfirmedKey;

  function persistDraft(chatId: string, draft: ComposerDraft): Promise<void> {
    const previous = draftWrites.current.get(chatId) ?? Promise.resolve();
    const write = previous.then(async () => {
      if (draft.text) await saveDraft(accountId, chatId, draft.text, draft.reply?.id ?? null);
      else await deleteDraft(accountId, chatId);
    }).catch(() => { /* Keep the in-memory draft when local storage is unavailable. */ });
    draftWrites.current.set(chatId, write);
    void write.then(() => { if (draftWrites.current.get(chatId) === write) draftWrites.current.delete(chatId); });
    return write;
  }

  function flushDraft() {
    clearTimeout(draftTimer.current);
    const chatId = selectedChatIdRef.current;
    return chatId && (editedDrafts.current.has(chatId) || drafts.current.has(chatId))
      ? persistDraft(chatId, { text: textRef.current, reply: replyRef.current, options: optionsRef.current }) : Promise.resolve();
  }

  useEffect(() => {
    mounted.current = true;
    void listDrafts(accountId).then((saved) => {
      if (!mounted.current) return;
      for (const draft of saved) {
        if (editedDrafts.current.has(draft.chatId)) continue;
        const value: ComposerDraft = {
          text: draft.text,
          reply: draft.replyToId == null ? null : { id: draft.replyToId, text: t("Message {id}", { id: formatNumber(draft.replyToId) }) },
          options: { ...DEFAULT_COMPOSER_OPTIONS },
        };
        drafts.current.set(draft.chatId, value);
        if (selectedChatIdRef.current === draft.chatId) {
          textRef.current = value.text;
          replyRef.current = value.reply;
          optionsRef.current = value.options;
          setText(value.text);
          setReply(value.reply);
          setOptions(value.options);
        }
      }
    }).catch(() => { /* In-memory drafts remain usable. */ });
    return () => { mounted.current = false; void flushDraft(); };
  }, [accountId]);

  function updateDraft(value: ComposerDraft) {
    const chatId = selectedChatIdRef.current;
    if (!chatId) return;
    editedDrafts.current.add(chatId);
    drafts.current.set(chatId, value);
    textRef.current = value.text;
    replyRef.current = value.reply;
    optionsRef.current = value.options;
    setText(value.text);
    setReply(value.reply);
    setOptions(value.options);
    clearTimeout(draftTimer.current);
    draftTimer.current = window.setTimeout(() => { void persistDraft(chatId, value); }, 600);
    setSendError(null);
    setQueueNotice(() => () => (''));
  }

  function beginReply(message: ConversationMessage) {
    if (sendingRef.current) return;
    updateDraft({ text: textRef.current, reply: { id: message.id, text: `${message.outgoing ? t('You') : selectedChat?.title ?? t('Received')}: ${message.text || message.documentName || t('Media message')}` }, options: optionsRef.current });
    document.getElementById('message')?.focus();
  }

  function activateChat(chat: ConversationChat) {
    void flushDraft();
    const draft = drafts.current.get(chat.id) ?? { text: '', reply: null, options: { ...DEFAULT_COMPOSER_OPTIONS } };
    selectedChatIdRef.current = chat.id;
    textRef.current = draft.text;
    replyRef.current = draft.reply;
    optionsRef.current = draft.options;
    setSelectedId(chat.id);
    setText(draft.text);
    setReply(draft.reply);
    setOptions(draft.options);
    setSendError(null);
    setScheduleError(() => () => (''));
    setQueueNotice(() => () => (''));
  }

  function selectChat(chat: ConversationChat) {
    if (sendingRef.current || selectedId === chat.id) return;
    setGalleryOpen(false);
    setPollOpen(false);
    activateChat(chat);
    setFocusTarget(null);
    setSearch(null);
    setWorkspaceNotice(() => () => (''));
  }

  function openMessage(chat: ConversationChat, messageId: number): boolean {
    if (sendingRef.current) {
      setWorkspaceNotice(() => () => (t("Wait for the current send to finish before opening another message.")));
      return false;
    }
    if (selectedId !== chat.id) activateChat(chat);
    setSearch(null);
    setWorkspaceNotice(() => () => (''));
    focusSerial.current += 1;
    setFocusTarget({ chatId: chat.id, messageId, token: focusSerial.current });
    return true;
  }

  function updateText(value: string) {
    updateDraft({ text: value, reply: replyRef.current, options: optionsRef.current });
  }

  function insertFormatting(kind: 'bold' | 'italic' | 'code' | 'spoiler' | 'link' | 'quote') {
    const textarea = composerRef.current;
    if (!textarea || sendingRef.current) return;
    const start = textarea.selectionStart;
    const end = textarea.selectionEnd;
    const selected = textRef.current.slice(start, end);
    let replacement: string;
    let selectionStart: number;
    let selectionEnd: number;
    if (kind === 'quote') {
      const lineStart = textRef.current.lastIndexOf('\n', start - 1) + 1;
      replacement = textRef.current.slice(lineStart, end).replace(/^/gm, '> ');
      const value = textRef.current.slice(0, lineStart) + replacement + textRef.current.slice(end);
      if (value.length > textarea.maxLength) return;
      updateText(value);
      selectionStart = start + 2;
      selectionEnd = end + replacement.length - (end - lineStart);
    } else {
      const markers = { bold: '**', italic: '*', code: '`', spoiler: '||', link: '[' };
      const prefix = markers[kind];
      const content = selected || (kind === 'link' ? t("text") : '');
      replacement = prefix + content + (kind === 'link' ? '](https://example.com)' : prefix);
      const value = textRef.current.slice(0, start) + replacement + textRef.current.slice(end);
      if (value.length > textarea.maxLength) return;
      updateText(value);
      selectionStart = start + prefix.length;
      selectionEnd = selectionStart + content.length;
    }
    requestAnimationFrame(() => {
      if (composerRef.current !== textarea) return;
      textarea.focus();
      textarea.setSelectionRange(selectionStart, selectionEnd);
    });
  }

  function updateOptions(patch: Partial<ComposerOptions>) {
    updateDraft({ text: textRef.current, reply: replyRef.current, options: { ...optionsRef.current, ...patch } });
    setScheduleError(() => () => (''));
  }

  async function submitMessage(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!selectedChat || !text.trim() || sendingRef.current) return;
    const submittedText = text;
    const chatId = selectedChat.id;
    const submittedReply = replyRef.current;
    const submittedOptions = { ...optionsRef.current };
    const scheduledMs = submittedOptions.schedule ? new Date(submittedOptions.schedule).getTime() : null;
    if (scheduledMs !== null && (!Number.isFinite(scheduledMs) || scheduledMs <= Date.now())) {
      setScheduleError(() => () => (t("Choose a future date and time for scheduled delivery, or clear the schedule.")));
      return;
    }
    const scheduleDate = scheduledMs === null ? null : Math.floor(scheduledMs / 1000);
    const intentKey = JSON.stringify([accountId, chatId, submittedText, submittedReply?.id ?? null, submittedOptions.silent, submittedOptions.schedule, submittedOptions.sendWhenOnline]);
    let clientId = pendingIntents.current.get(intentKey);
    if (!clientId) {
      clientId = crypto.randomUUID();
      pendingIntents.current.set(intentKey, clientId);
    }
    sendingRef.current = true;
    setSending(true);
    setSendError(null);
    setScheduleError(() => () => (''));
    setQueueNotice(() => () => (''));
    try {
      await flushDraft();
      const item = await sendMessage(accountId, chatId, submittedText, clientId, submittedReply?.id ?? null, {
        silent: submittedOptions.silent,
        scheduleDate,
        sendWhenOnline: submittedOptions.sendWhenOnline,
        format: 'markdown',
      });
      const clearedOptions = { ...submittedOptions, schedule: '' };
      if (item.state !== 'cancelled' && textRef.current === submittedText && replyRef.current?.id === submittedReply?.id) {
        clearTimeout(draftTimer.current);
        editedDrafts.current.add(chatId);
        textRef.current = '';
        replyRef.current = null;
        drafts.current.set(chatId, { text: '', reply: null, options: clearedOptions });
        await persistDraft(chatId, { text: '', reply: null, options: clearedOptions });
      }
      if (!mounted.current) return;
      mergeOutbox([item]);
      pendingIntents.current.delete(intentKey);
      setQueueUnconfirmedKey(null);
      if (item.state === 'cancelled') {
        setQueueNotice(() => () => (t("The saved message was cancelled. Your draft is unchanged. Submit again to queue a new message.")));
        return;
      }
      optionsRef.current = clearedOptions;
      setOptions(clearedOptions);
      setQueueNotice(() => () => (item.state === 'sent' ? t("Delivery already confirmed") : item.scheduleDate != null ? t("Scheduled message saved.") : t("Queued")));
      if (selectedChatIdRef.current === chatId && textRef.current === '') {
        setText('');
        setReply(null);
      }
    } catch (cause: unknown) {
      if (mounted.current) {
        setQueueUnconfirmedKey(intentKey);
        const failure = toApiError(cause);
        setSendError(failure);
        if (failure.code === 'unauthorized' || failure.code === 'authentication_required') reportError(failure);
      }
    } finally {
      sendingRef.current = false;
      if (mounted.current) setSending(false);
    }
  }


  return (
    <main className="workspace">
      <ChatNavigation organization={organization} selectedId={selectedId} onSelect={selectChat} sending={sending} localDataButton={localDataButton} onLocalData={() => setLocalDataOpen(true)}
        downloadsButton={downloadsButton} onDownloads={() => setDownloadsOpen(true)} onSearchMessages={() => setSearch({ scope: 'all' })} />

      <section className="message-panel" aria-labelledby="message-heading">
        {selectedChat ? (
          <>
            <ChatHeader chat={selectedChat} />
            <div className="history-toolbar-actions">
              <button className="secondary-button" type="button" onClick={() => { if (selectedChat.chatType === 'private' || selectedChat.chatType === 'bot') { setProfileUserId(selectedChat.id); setSocialPanel('profile'); } else setSocialPanel('info'); }}>
                {selectedChat.chatType === 'private' || selectedChat.chatType === 'bot' ? t("Profile") : t("Chat info")}
              </button>
              <button className="secondary-button" type="button" onClick={() => setGalleryOpen(true)}>{t("Media gallery")}</button>
              <button className="secondary-button" type="button" onClick={() => setMediaSettingsOpen(true)}>{t("Media settings")}</button>
              <button className="secondary-button" type="button" onClick={() => setPrivacyOpen(true)}>{t("Privacy & safety")}</button>
            </div>
            <SocialLauncher accountId={accountId} onChatCreated={(created) => { void refresh(); setSelectedId(created.id); }}
              onContacts={() => setSocialPanel('contacts')} onOpenProfile={() => { setProfileUserId(null); setSocialPanel('profile'); }} />
            <ChatWallpaper key={`${accountId}:${selectedChat.id}:wallpaper`} accountId={accountId} chatId={selectedChat.id} />
            <SelectedChatActions chat={selectedChat} organization={organization} />
            {workspaceNotice && <p className="workspace-notice" role="status">{t(workspaceNotice)}</p>}
            <MessageHistory key={`${accountId}:${selectedChat.id}`} accountId={accountId} chatId={selectedChat.id} chats={chats} sending={sending} onReply={beginReply}
              onDownloadStarted={() => setDownloadsOpen(true)} onSearch={() => setSearch({ scope: 'chat' })} focusTarget={focusTarget?.chatId === selectedChat.id ? focusTarget : null} />
            <form className="composer" onSubmit={(event) => void submitMessage(event)} aria-busy={sending}>
              {canRetryQueue && <div id="queue-confirmation">{sendError && <ErrorNotice error={sendError} id="send-error" />}<p className="field-hint" role="status">{t("Queue confirmation unavailable. The message may already be saved; retry the same message to confirm.")}</p></div>}
              {sendError && !canRetryQueue && <ErrorNotice error={sendError} id="send-error" />}
              {queueNotice && <p className="success-notice" role="status">{t(queueNotice)}</p>}
              <label htmlFor="message">{t("Message to {title}", { title: selectedChat.title })}</label>
              {reply && <div className="reply-bar"><div><strong>{t("Replying to message {id}", { id: formatNumber(reply.id) })}</strong><p dir="auto">{reply.text}</p></div><button type="button" className="secondary-button" disabled={sending} onClick={() => updateDraft({ text, reply: null, options: optionsRef.current })}>{t("Cancel reply")}</button></div>}
              {commandPrefix !== undefined && botCommands.some((command) => command.command.startsWith(commandPrefix.toLowerCase())) && <div className="bot-command-menu" role="listbox" aria-label={t('Bot commands')}>
                {botCommands.filter((command) => command.command.startsWith(commandPrefix.toLowerCase())).map((command) => <button key={command.command} type="button" role="option" aria-selected="false" className="bot-command-option"
                  onClick={() => { updateText(`/${command.command} `); composerRef.current?.focus(); }}>
                  <strong>/{command.command}</strong><span>{command.description}</span>
                </button>)}
              </div>}
              <div className="formatting-toolbar" role="group" aria-label={t("Message formatting")}>
                <button className="secondary-button" type="button" disabled={sending} title={t("Bold (**text**)")} onMouseDown={(event) => event.preventDefault()} onClick={() => insertFormatting('bold')}><strong>{t("Bold")}</strong></button>
                <button className="secondary-button" type="button" disabled={sending} title={t("Italic (*text*)")} onMouseDown={(event) => event.preventDefault()} onClick={() => insertFormatting('italic')}><em>{t("Italic")}</em></button>
                <button className="secondary-button" type="button" disabled={sending} title={t("Code (`text`)")} onMouseDown={(event) => event.preventDefault()} onClick={() => insertFormatting('code')}>{t("Code")}</button>
                <button className="secondary-button" type="button" disabled={sending} title={t("Spoiler (||text||)")} onMouseDown={(event) => event.preventDefault()} onClick={() => insertFormatting('spoiler')}>{t("Spoiler")}</button>
                <button className="secondary-button" type="button" disabled={sending} title={t("Link ([text](url))")} onMouseDown={(event) => event.preventDefault()} onClick={() => insertFormatting('link')}>{t("Link")}</button>
                <button className="secondary-button" type="button" disabled={sending} title={t("Quote (> text)")} onMouseDown={(event) => event.preventDefault()} onClick={() => insertFormatting('quote')}>{t("Quote")}</button>
              </div>
              <textarea dir="auto" ref={composerRef} id="message" name="message" rows={3} value={text} onChange={(event) => updateText(event.target.value)}
                disabled={sending} required maxLength={4096} aria-describedby={`${canRetryQueue ? 'queue-confirmation ' : sendError ? 'send-error ' : ''}composer-markdown-hint composer-hint`} />
              <p className="field-hint" id="composer-markdown-hint">{t("Markdown: **bold**, *italic*, `code`, ||spoiler||, [text](url), or > quote. Formatting is applied when sent.")}</p>
              <div className="composer-options">
                <label className="check-label"><input type="checkbox" checked={options.silent} disabled={sending} onChange={(event) => updateOptions({ silent: event.target.checked })} />{t("Silent")}</label>
                <label className="check-label"><input type="checkbox" checked={options.sendWhenOnline} disabled={sending} onChange={(event) => updateOptions({ sendWhenOnline: event.target.checked })} />{t("Send when online")}</label>
                <label className="schedule-field" htmlFor="message-schedule">{t("Schedule delivery")}<input id="message-schedule" type="datetime-local" value={options.schedule} disabled={sending}
                    min={new Date(Date.now() + 60_000 - new Date().getTimezoneOffset() * 60_000).toISOString().slice(0, 16)}
                    onChange={(event) => updateOptions({ schedule: event.target.value })} />
                </label>
              </div>
              {scheduleError && <p className="composer-error" role="alert">{t(scheduleError)}</p>}
              <div className="composer-actions">
                <p className="field-hint" id="composer-hint">{online ? t("Enter adds a new line. Send message adds it to your delivery queue. Silent, scheduled, and online-only options apply to this send.") : t("Queue message to store it on this device; delivery resumes when connected.")}</p>
                <div className="composer-buttons">
                  <button className="secondary-button" type="button" disabled={sending} onClick={() => setPollOpen(true)}>{t("Create poll")}</button>
                  <button className="primary-button" type="submit" disabled={sending || !text.trim()}>{sending ? (options.schedule ? t("Scheduling…") : t("Queueing…")) : canRetryQueue ? t("Retry queue request") : options.schedule ? t("Schedule message") : online ? t("Send message") : t("Queue message")}</button>
                </div>
              </div>
            </form>
            <MediaComposer key={`${accountId}:${selectedChat.id}:media`} accountId={accountId} chatId={selectedChat.id}
              caption={text} format="markdown" replyToId={reply?.id ?? null} silent={options.silent}
              onQueued={(item) => {
                mergeOutbox([item]);
                setWorkspaceNotice(() => () => (item.state === 'sent' ? t("Media delivery confirmed.") : item.state === 'cancelled' ? t("Media send cancelled.") : t("Attachments saved in the delivery queue.")));
                if (item.state !== 'cancelled' && item.text === textRef.current && item.replyToId === (replyRef.current?.id ?? null)) {
                  updateDraft({ text: '', reply: null, options: optionsRef.current });
                  void persistDraft(item.chatId, { text: '', reply: null, options: optionsRef.current });
                }
              }}
              onError={(error) => { setSendError(error); if (error.code === 'unauthorized') reportError(error); }}
              onInsertEmoji={(emoji) => {
                const field = composerRef.current;
                const start = field?.selectionStart ?? textRef.current.length;
                const end = field?.selectionEnd ?? start;
                updateText(textRef.current.slice(0, start) + emoji + textRef.current.slice(end));
                requestAnimationFrame(() => { field?.focus(); field?.setSelectionRange(start + emoji.length, start + emoji.length); });
              }} />
          </>
        ) : (
          <div className="selection-empty"><h2 id="message-heading">{t("Choose a chat")}</h2><p>{t("Select a chat to read saved messages or write a message.")}</p><p className="field-hint">{t("Live messages and presence update when connected.")}</p></div>
        )}
      </section>
      {search && <SearchDialog key={`${search.scope}:${selectedChat?.id ?? 'all'}`} accountId={accountId} chats={chats}
        currentChatId={selectedChat?.id ?? null} currentChatTitle={selectedChat?.title ?? null} initialScope={search.scope}
        onOpenMessage={openMessage} onClose={() => setSearch(null)} />}
      {pollOpen && selectedChat && <PollDialog accountId={accountId} chatId={selectedChat.id} chatTitle={selectedChat.title}
        onSent={() => setWorkspaceNotice(() => () => (t("Poll sent.")))} onClose={() => setPollOpen(false)} />}
      {localDataOpen && <LocalDataPanel accountId={accountId} onClose={() => setLocalDataOpen(false)} />}
      {downloadsOpen && <DownloadsPanel accountId={accountId} chats={chats} returnFocus={downloadsButton} onClose={() => setDownloadsOpen(false)} />}
      {galleryOpen && selectedChat && <MediaGallery key={`${accountId}:${selectedChat.id}:gallery`} accountId={accountId} chatId={selectedChat.id}
        onJump={(messageId) => { if (openMessage(selectedChat, messageId)) setGalleryOpen(false); }} onClose={() => setGalleryOpen(false)} />}
      {mediaSettingsOpen && <MediaSettingsPanel key={accountId} accountId={accountId} onClose={() => setMediaSettingsOpen(false)} />}
      {privacyOpen && <PrivacyPanel key={`${accountId}:privacy`} accountId={accountId} onClose={() => setPrivacyOpen(false)} />}
      {socialPanel === 'info' && selectedChat && <ChatInfoPanel key={`${accountId}:${selectedChat.id}:info`} accountId={accountId} chat={selectedChat}
        onClose={() => setSocialPanel(null)} onChanged={() => { void refresh(); }} />}
      {socialPanel === 'contacts' && <ContactsPanel key={`${accountId}:contacts`} accountId={accountId} onClose={() => setSocialPanel(null)}
        onOpenChat={(userId) => { setSocialPanel(null); void refresh(); setSelectedId(userId); }} />}
      {socialPanel === 'profile' && <ProfilePanel key={`${accountId}:${profileUserId ?? 'me'}`} accountId={accountId} userId={profileUserId ?? undefined} own={profileUserId === null}
        onClose={() => setSocialPanel(null)} onChat={(userId) => { setSocialPanel(null); void refresh(); setSelectedId(userId); }} />}
    </main>
  );
}
