import { getLocale, t, plural, formatNumber, formatDateTime } from './i18n';
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { KeyboardEvent } from 'react';
import { open } from '@tauri-apps/plugin-dialog';
import { ErrorNotice } from './AuthPanel';
import { deleteMessage, editMessage, forwardWithoutAuthor, getMessageContext, getPinnedMessage, listPinnedMessages, markChatRead, pressBotButton, startDocumentDownload, setMessagePinned, setMessageReaction, toApiError, translateMessage } from './api';
import type { ApiError, ConversationChat, ConversationMessage, MessageReaction, OutboxItem, OutboxStatus } from './api';
import { useConversations } from './ConversationProvider';
import { PollCard } from './PollCard';
import { FormattedText } from './FormattedText';
import { useMessageWindow } from './hooks/useMessageWindow';
import { safeExternalUrl } from './urlSafety';
import { MessageMediaView } from './MessageMedia';

interface MessageHistoryProps {
  accountId: string;
  chatId: string;
  chats: ConversationChat[];
  sending: boolean;
  onReply: (message: ConversationMessage) => void;
  onSearch?: () => void;
  onDownloadStarted: () => void;
  focusTarget?: { messageId: number; token: number } | null;
}

const REACTION_EMOJIS = ['👍', '❤️', '😂', '😮', '😢', '🔥'] as const;

interface OpenMenu {
  message: ConversationMessage;
  x: number;
  y: number;
  trigger: HTMLElement;
  selectedText: string;
}
type HistoryEntry =
  | { kind: 'message'; message: ConversationMessage; sortTime: number; sortOrder: number }
  | { kind: 'outbox'; item: OutboxItem; blockedByEarlier: boolean; sortTime: number; sortOrder: number };

const OUTBOX_STATUS_LABELS: Record<OutboxStatus, string> = {
  queued: 'Queued',
  sending: 'Sending',
  uncertain: 'Delivery uncertain',
  sent: 'Sent',
  failed: 'Failed',
  cancelled: 'Cancelled',
};


export function MessageHistory({ accountId, chatId, chats, sending, onReply, onSearch, onDownloadStarted, focusTarget }: MessageHistoryProps) {
  const { connection, outbox, invalidate, reportError, retryOutboxItem, cancelOutboxItem } = useConversations();
  const { messages, loading, error, hasMore, source, refresh, loadOlder, mergeContext, applyMessage } = useMessageWindow(chatId);
  const chat = chats.find((item) => item.id === chatId);
  const scrollRef = useRef<HTMLDivElement>(null);
  const snapshot = useRef<{ id: string | null; offset: number; top: number; height: number; near: boolean } | null>(null);
  const olderRequested = useRef(false);
  const previousMax = useRef(0);
  const [newMessages, setNewMessages] = useState(false);
  const [nearBottom, setNearBottom] = useState(true);
  const [latestVisible, setLatestVisible] = useState(false);
  const [focused, setFocused] = useState(() => document.visibilityState === 'visible' && document.hasFocus());
  const readPending = useRef(0);
  const [menu, setMenu] = useState<OpenMenu | null>(null);
  const [forward, setForward] = useState<ConversationMessage | null>(null);
  const [destination, setDestination] = useState('');
  const [busy, setBusy] = useState(false);
  const [feedbackSource, setFeedback] = useState<() => string>(() => () => '');
  const feedback = feedbackSource();
  const [actionError, setActionError] = useState<ApiError | null>(null);
  const [translations, setTranslations] = useState<Record<number, string>>({});
  const [translating, setTranslating] = useState<number | null>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const dialogRef = useRef<HTMLDialogElement>(null);
  const actionTrigger = useRef<HTMLElement | null>(null);
  const pending = useRef(false);
  const mounted = useRef(false);
  const [pinned, setPinned] = useState<ConversationMessage | null>(null);
  const [pinLoaded, setPinLoaded] = useState(false);
  const [pinStatusSource, setPinStatus] = useState<() => string>(() => () => '');
  const pinStatus = pinStatusSource();
  const [editing, setEditing] = useState<ConversationMessage | null>(null);
  const [editText, setEditText] = useState('');
  const [editError, setEditError] = useState<ApiError | null>(null);
  const [info, setInfo] = useState<ConversationMessage | null>(null);
  const [deletion, setDeletion] = useState<{ message: ConversationMessage; forEveryone: boolean } | null>(null);
  const detailsDialogRef = useRef<HTMLDialogElement>(null);
  const inlineEditorRef = useRef<HTMLTextAreaElement>(null);
  const pinRequest = useRef(0);
  const [jumpBusy, setJumpBusy] = useState(false);
  const [jumpError, setJumpError] = useState<ApiError | null>(null);
  const [pendingJump, setPendingJump] = useState<number | null>(null);
  const [highlightedId, setHighlightedId] = useState<number | null>(null);
  const jumpRequest = useRef(0);
  const highlightTimer = useRef<number | undefined>(undefined);
  const [reactionsBusy, setReactionsBusy] = useState<ReadonlySet<string>>(() => new Set());
  const reactionsBusyRef = useRef(new Set<string>());
  const [pinnedListOpen, setPinnedListOpen] = useState(false);
  const [pinnedList, setPinnedList] = useState<ConversationMessage[] | null>(null);
  const [pinnedListBusy, setPinnedListBusy] = useState(false);
  const [pinnedListError, setPinnedListError] = useState<ApiError | null>(null);
  const pinnedListDialogRef = useRef<HTMLDialogElement>(null);
  const pinnedListTrigger = useRef<HTMLElement | null>(null);

  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  useEffect(() => {
    if (sending) setMenu(null);
  }, [sending]);
  useEffect(() => {
    if (connection !== 'online') {
      setPinStatus(() => () => (t("Pinned message unavailable while offline. Reconnect to refresh.")));
      return;
    }
    let active = true;
    const request = ++pinRequest.current;
    void getPinnedMessage(accountId, chatId).then((message) => {
      if (active && request === pinRequest.current) {
        setPinned(message);
        setPinLoaded(true);
        setPinStatus(() => () => (''));
      }
    }).catch(() => { if (active && request === pinRequest.current) setPinStatus(() => () => (t("Pinned message unavailable. Try refreshing messages."))); });
    return () => { active = false; };
  }, [accountId, chatId, connection]);
  useEffect(() => {
    if (!pinned) return;
    const live = messages.find((message) => message.id === pinned.id);
    if (live && (live.text !== pinned.text || live.editDate !== pinned.editDate)) {
      setPinned((current) => current?.id === live.id ? { ...current, text: live.text, editDate: live.editDate } : current);
    }
  }, [messages, pinned]);

  useEffect(() => {
    if (!info && !deletion) return;
    const dialog = detailsDialogRef.current;
    dialog?.showModal();
    return () => { dialog?.close(); actionTrigger.current?.focus(); };
  }, [info, deletion]);

  useEffect(() => {
    if (!editing) return;
    inlineEditorRef.current?.focus();
    return () => { actionTrigger.current?.focus(); };
  }, [editing]);

  useEffect(() => {
    if (!pinnedListOpen) return;
    const dialog = pinnedListDialogRef.current;
    dialog?.showModal();
    return () => {
      dialog?.close();
      pinnedListTrigger.current?.focus();
    };
  }, [pinnedListOpen]);

  async function beginJump(id: number) {
    const request = ++jumpRequest.current;
    setJumpError(null);
    setHighlightedId(null);
    setJumpBusy(true);
    try {
      let present = messages.some((message) => message.id === id);
      if (!present) {
        const context = await getMessageContext(accountId, chatId, id, 40);
        if (!mounted.current || request !== jumpRequest.current) return;
        present = context.some((message) => message.id === id) || messages.some((message) => message.id === id);
        if (present) mergeContext(context);
      }
      if (!mounted.current || request !== jumpRequest.current) return;
      if (!present) {
        setJumpError({ code: 'message_not_found', message: t("Message {id} is not available in this chat’s history.", { id: formatNumber(id) }) });
        return;
      }
      setPendingJump(id);
    } catch (cause: unknown) {
      if (mounted.current && request === jumpRequest.current) setJumpError(toApiError(cause));
    } finally {
      if (mounted.current && request === jumpRequest.current) setJumpBusy(false);
    }
  }

  useEffect(() => {
    if (!focusTarget) return;
    void beginJump(focusTarget.messageId);
    // The token changes for every explicit jump, including repeated jumps to the same row.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [focusTarget?.token]);

  useEffect(() => {
    if (pendingJump === null) return;
    const row = scrollRef.current?.querySelector<HTMLElement>(`[data-message-id="${pendingJump}"]`);
    if (!row) {
      setJumpError({ code: 'message_not_found', message: t("Message {id} is not loaded in this chat.", { id: formatNumber(pendingJump) }) });
      setPendingJump(null);
      return;
    }
    row.scrollIntoView({ block: 'center' });
    row.focus({ preventScroll: true });
    setHighlightedId(pendingJump);
    setFeedback(() => () => (t("Jumped to message {id}.", { id: formatNumber(pendingJump!) })));
    setPendingJump(null);
    clearTimeout(highlightTimer.current);
    highlightTimer.current = window.setTimeout(() => { if (mounted.current) setHighlightedId(null); }, 4000);
  }, [pendingJump, messages]);

  useEffect(() => () => clearTimeout(highlightTimer.current), []);

  function replyPreview(id: number | null, quoteText?: string | null) {
    if (id == null && !quoteText) return null;
    const target = id == null ? undefined : messages.find((message) => message.id === id);
    const preview = quoteText || target?.text || target?.documentName || (target?.hasDocument ? t("Document") : '');
    return <div className="quoted-preview"><p dir="auto">{preview || t("Replying to message {id}", { id: id == null ? t("None") : formatNumber(id) })}</p>{id != null && <button type="button" className="text-button" onClick={() => void beginJump(id)}>{target ? t("Go to message {id}", { id: formatNumber(id) }) : t("Load message {id}", { id: formatNumber(id) })}</button>}</div>;
  }

  async function copyText(message: ConversationMessage, selectedText: string) {
    closeMenu();
    try {
      await navigator.clipboard.writeText(selectedText || message.text);
      if (mounted.current) setFeedback(() => () => (t("Text copied.")));
    } catch {
      if (mounted.current) setFeedback(() => () => (t("Could not copy text. Select the text and use your device’s Copy command.")));
    }
  }

  async function translate(message: ConversationMessage) {
    closeMenu();
    setTranslating(message.id);
    setActionError(null);
    try {
      const text = await translateMessage(accountId, chatId, message.id, getLocale());
      if (mounted.current) setTranslations((current) => ({ ...current, [message.id]: text }));
    } catch (cause) {
      if (mounted.current) setActionError(toApiError(cause));
    } finally {
      if (mounted.current) setTranslating(null);
    }
  }

  async function pressButton(message: ConversationMessage, data: string) {
    setActionError(null);
    try {
      const result = await pressBotButton(accountId, chatId, message.id, data);
      const target = safeExternalUrl(result.url);
      if (target) window.open(target, '_blank', 'noopener,noreferrer');
      if (result.message) setFeedback(() => () => (result.message ?? ''));
    } catch (cause) {
      setActionError(toApiError(cause));
    }
  }

  async function toggleReaction(message: ConversationMessage, emoji: string, active: boolean) {
    const key = `${message.id}:${emoji}`;
    if (reactionsBusyRef.current.has(key)) return;
    reactionsBusyRef.current.add(key);
    setReactionsBusy(new Set(reactionsBusyRef.current));
    setActionError(null);
    try {
      const updated = await setMessageReaction(accountId, chatId, message.id, emoji, active);
      if (mounted.current) {
        applyMessage(updated);
        setFeedback(() => () => (active ? t("Reaction {emoji} added.", { emoji }) : t("Reaction {emoji} removed.", { emoji })));
      }
    } catch (cause: unknown) {
      if (mounted.current) setActionError(toApiError(cause));
    } finally {
      reactionsBusyRef.current.delete(key);
      if (mounted.current) setReactionsBusy(new Set(reactionsBusyRef.current));
    }
  }

  function chosenReaction(message: ConversationMessage, emoji: string): boolean {
    return message.reactions?.find((reaction) => reaction.emoji === emoji)?.chosen ?? false;
  }

  async function openPinnedList(trigger: HTMLElement) {
    pinnedListTrigger.current = trigger;
    setPinnedListOpen(true);
    setPinnedListBusy(true);
    setPinnedListError(null);
    setPinnedList(null);
    try {
      const list = await listPinnedMessages(accountId, chatId);
      if (mounted.current) setPinnedList(list);
    } catch (cause: unknown) {
      if (mounted.current) setPinnedListError(toApiError(cause));
    } finally {
      if (mounted.current) setPinnedListBusy(false);
    }
  }

  async function changePin(message: ConversationMessage, value: boolean) {
    if (pending.current) return;
    closeMenu();
    pending.current = true;
    setBusy(true);
    const request = ++pinRequest.current;
    setPinStatus(() => () => (''));
    try {
      await setMessagePinned(accountId, chatId, message.id, value);
      const current = await getPinnedMessage(accountId, chatId);
      if (mounted.current && request === pinRequest.current) { setPinned(current); setPinLoaded(true); setPinStatus(() => () => (value ? t("Message pinned.") : t("Message unpinned."))); }
    } catch (cause) {
      if (mounted.current) setPinStatus(() => () => (toApiError(cause).message));
    } finally {
      pending.current = false;
      if (mounted.current) setBusy(false);
    }
  }

  async function confirmEdit() {
    if (!editing || pending.current) return;
    pending.current = true;
    setBusy(true);
    setEditError(null);
    try {
      const updated = await editMessage(accountId, chatId, editing.id, editText, 'plain');
      if (mounted.current) {
        setPinned((current) => current?.id === updated.id ? { ...current, text: updated.text, editDate: updated.editDate } : current);
        setEditing(null);
        setFeedback(() => () => (t("Message edited.")));
      }
    } catch (cause) {
      if (mounted.current) setEditError(toApiError(cause));
    } finally {
      pending.current = false;
      if (mounted.current) setBusy(false);
    }
  }

  async function confirmDelete() {
    if (!deletion || pending.current) return;
    pending.current = true;
    setBusy(true);
    setActionError(null);
    try {
      await deleteMessage(accountId, chatId, deletion.message.id, deletion.forEveryone);
      if (mounted.current) {
        setPinned((current) => current?.id === deletion.message.id ? null : current);
        setDeletion(null);
        setFeedback(() => () => (t("Message deleted.")));
      }
    } catch (cause) {
      if (mounted.current) setActionError(toApiError(cause));
    } finally {
      pending.current = false;
      if (mounted.current) setBusy(false);
    }
  }
  const [outboxBusyIds, setOutboxBusyIds] = useState<ReadonlySet<string>>(() => new Set());
  const outboxBusyRef = useRef(new Set<string>());
  const [now, setNow] = useState(() => Date.now());
  const nextDeadlineAt = outbox.reduce<number | null>((earliest, item) => {
    if (item.accountId !== accountId || item.chatId !== chatId || item.state === 'cancelled' || item.nextAttemptAt === null || item.nextAttemptAt * 1000 <= now) return earliest;
    return earliest === null || item.nextAttemptAt < earliest ? item.nextAttemptAt : earliest;
  }, null);

  const historyEntries = useMemo<HistoryEntry[]>(() => {
    const confirmedMessageIds = new Set(messages.map((message) => message.id));
    const chatOutbox = outbox.filter((item) => item.accountId === accountId && item.chatId === chatId && item.state !== 'cancelled')
      .sort((left, right) => left.sequence - right.sequence);
    const blockedOutboxIds = new Set<string>();
    let earlierPending = false;
    for (const item of chatOutbox) {
      if (item.state === 'queued' || item.state === 'sending' || item.state === 'uncertain' || item.state === 'failed') {
        if (earlierPending) blockedOutboxIds.add(item.clientId);
        earlierPending = true;
      }
    }
    const visibleOutbox = chatOutbox.filter((item) => item.state !== 'sent' || (!item.cacheSynced && item.messageId !== null && !confirmedMessageIds.has(item.messageId)));
    return [
      ...messages.map((message): HistoryEntry => ({ kind: 'message', message, sortTime: message.date, sortOrder: message.id })),
      ...visibleOutbox.map((item): HistoryEntry => ({
        kind: 'outbox',
        item,
        blockedByEarlier: blockedOutboxIds.has(item.clientId),
        sortTime: item.state === 'sent' && item.messageDate != null ? item.messageDate : item.createdAt,
        sortOrder: item.state === 'sent' && item.messageId != null ? item.messageId : Number.MAX_SAFE_INTEGER,
      })),
    ].sort((left, right) => left.sortTime - right.sortTime || left.sortOrder - right.sortOrder || (left.kind === right.kind ? 0 : left.kind === 'message' ? -1 : 1));
  }, [messages, outbox, accountId, chatId]);
  useEffect(() => {
    if (nextDeadlineAt === null) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const tick = () => {
      const remaining = nextDeadlineAt * 1000 - Date.now();
      if (remaining <= 0) { setNow(Date.now()); return; }
      timer = setTimeout(tick, Math.min(remaining + 25, 2_147_483_647));
    };
    tick();
    return () => clearTimeout(timer);
  }, [nextDeadlineAt]);

  function rememberScroll() {
    const element = scrollRef.current;
    if (!element) return;
    const top = element.getBoundingClientRect().top;
    let anchor: HTMLElement | null = null;
    for (const row of element.querySelectorAll<HTMLElement>('[data-message-id]')) {
      if (row.getBoundingClientRect().bottom > top) { anchor = row; break; }
    }
    const near = element.scrollHeight - element.clientHeight - element.scrollTop < 72;
    snapshot.current = { id: anchor?.dataset.messageId ?? null, offset: anchor ? anchor.getBoundingClientRect().top - top : 0,
      top: element.scrollTop, height: element.scrollHeight, near };
    setNearBottom(near);
    const last = element.querySelector<HTMLElement>('[data-message-id]:last-child');
    setLatestVisible(!!last && last.getBoundingClientRect().bottom <= element.getBoundingClientRect().bottom + 1);
    if (near) setNewMessages(false);
  }

  useLayoutEffect(() => {
    const element = scrollRef.current;
    if (!element) return;
    const saved = snapshot.current;
    const max = messages[messages.length - 1]?.id ?? 0;
    if (!saved || (saved.near && !olderRequested.current)) element.scrollTop = element.scrollHeight;
    else {
      const anchor = saved.id ? element.querySelector<HTMLElement>(`[data-message-id="${saved.id}"]`) : null;
      if (anchor) element.scrollTop += anchor.getBoundingClientRect().top - element.getBoundingClientRect().top - saved.offset;
      else element.scrollTop = saved.top + element.scrollHeight - saved.height;
      if (previousMax.current > 0 && max > previousMax.current) setNewMessages(true);
    }
    previousMax.current = max;
    rememberScroll();
  }, [historyEntries, messages, loading]);

  useEffect(() => {
    if (!loading) olderRequested.current = false;
  }, [loading]);

  useEffect(() => {
    const update = () => { setFocused(document.visibilityState === 'visible' && document.hasFocus()); rememberScroll(); };
    document.addEventListener('visibilitychange', update);
    window.addEventListener('focus', update);
    window.addEventListener('blur', update);
    const observer = new ResizeObserver(rememberScroll);
    if (scrollRef.current) observer.observe(scrollRef.current);
    return () => { observer.disconnect(); document.removeEventListener('visibilitychange', update); window.removeEventListener('focus', update); window.removeEventListener('blur', update); };
  }, []);

  useEffect(() => {
    const max = messages[messages.length - 1]?.id ?? 0;
    if (!chat || connection !== 'online' || source !== 'server' || loading || !focused || !nearBottom || !latestVisible || max < chat.lastMessageId) return;
    if (max <= chat.readInboxMaxId || max <= readPending.current || !messages.some((message) => !message.outgoing && message.id > chat.readInboxMaxId)) return;
    readPending.current = max;
    void markChatRead(accountId, chatId, max).catch((cause) => {
      if (mounted.current) { readPending.current = 0; reportError(cause); }
    });
  }, [accountId, chatId, chat, connection, source, loading, focused, nearBottom, latestVisible, messages, reportError]);

  useEffect(() => {
    if (menu && !messages.some((message) => message.id === menu.message.id)) setMenu(null);
    if (forward && !messages.some((message) => message.id === forward.id)) setForward(null);
  }, [messages, menu, forward]);

  useEffect(() => {
    if (!menu) return;
    menuRef.current?.querySelector<HTMLButtonElement>('button:not(:disabled)')?.focus();
    const dismiss = (event: PointerEvent) => {
      if (!menuRef.current?.contains(event.target as Node)) {
        setMenu(null);
        menu.trigger.focus();
      }
    };
    const dismissOnScroll = () => { setMenu(null); menu.trigger.focus(); };
    document.addEventListener('pointerdown', dismiss);
    window.addEventListener('resize', dismissOnScroll);
    window.addEventListener('scroll', dismissOnScroll, true);
    return () => {
      document.removeEventListener('pointerdown', dismiss);
      window.removeEventListener('resize', dismissOnScroll);
      window.removeEventListener('scroll', dismissOnScroll, true);
    };
  }, [menu]);

  useEffect(() => {
    if (!forward) return;
    const dialog = dialogRef.current;
    dialog?.showModal();
    return () => {
      dialog?.close();
      actionTrigger.current?.focus();
    };
  }, [forward]);

  function showMenu(message: ConversationMessage, trigger: HTMLElement, x: number, y: number) {
    if (pending.current || forward || sending) return;
    actionTrigger.current = trigger;
    const selection = window.getSelection();
    const row = trigger.closest('[data-message-id]');
    const selectedText = selection && row && selection.anchorNode && selection.focusNode && row.contains(selection.anchorNode) && row.contains(selection.focusNode) ? selection.toString() : '';
    setMenu({ message, trigger, selectedText, x: Math.max(8, Math.min(x, window.innerWidth - 252)), y: Math.max(8, Math.min(y, window.innerHeight - 420)) });
  }

  function closeMenu() {
    menu?.trigger.focus();
    setMenu(null);
  }

  function menuKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    if (event.key === 'Escape' || event.key === 'Tab') {
      if (event.key === 'Escape') event.preventDefault();
      closeMenu();
      return;
    }
    if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) return;
    event.preventDefault();
    const items = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>('button:not(:disabled)'));
    const index = items.indexOf(document.activeElement as HTMLButtonElement);
    const next = event.key === 'Home' ? 0 : event.key === 'End' ? items.length - 1
      : (index + (event.key === 'ArrowUp' ? -1 : 1) + items.length) % items.length;
    items[next]?.focus();
  }

  async function save(message: ConversationMessage) {
    if (pending.current || !message.hasDocument) return;
    closeMenu();
    pending.current = true;
    setBusy(true);
    setActionError(null);
    setFeedback(() => () => (t("Choose a folder for the original document.")));
    try {
      const directory = await open({ directory: true, multiple: false, title: t('Save with original name') });
      if (!mounted.current) return;
      if (typeof directory !== 'string') {
        setFeedback(() => () => (t("Save canceled.")));
        return;
      }
      setFeedback(() => () => (t("Queueing download…")));
      const item = await startDocumentDownload(accountId, chatId, message.id, directory);
      if (mounted.current) {
        setFeedback(() => () => (item.state === 'queued' ? t("Download queued") : item.state === 'downloading' ? t("Download started") : item.state === 'completed' ? t("Download completed") : item.state === 'failed' ? t("Download failed. Open Downloads for details.") : t("Download cancelled.")));
        onDownloadStarted();
      }
    } catch (cause: unknown) {
      if (mounted.current) { setFeedback(() => () => ('')); setActionError(toApiError(cause)); reportError(cause); }
    } finally {
      pending.current = false;
      if (mounted.current) setBusy(false);
    }
  }
  async function updateOutbox(item: OutboxItem, action: 'retry' | 'cancel') {
    if (outboxBusyRef.current.has(item.clientId)) return;
    outboxBusyRef.current.add(item.clientId);
    setOutboxBusyIds(new Set(outboxBusyRef.current));
    setActionError(null);
    try {
      if (action === 'retry') await retryOutboxItem(item.clientId);
      else await cancelOutboxItem(item.clientId);
    } catch (cause: unknown) {
      if (mounted.current) { setActionError(toApiError(cause)); reportError(cause); }
    } finally {
      outboxBusyRef.current.delete(item.clientId);
      if (mounted.current) setOutboxBusyIds(new Set(outboxBusyRef.current));
    }
  }

  async function confirmForward() {
    if (!forward || !destination || pending.current) return;
    const target = chats.find((chat) => chat.id === destination);
    if (!target) return;
    pending.current = true;
    setBusy(true);
    setActionError(null);
    setFeedback(() => () => (t("Forwarding message…")));
    try {
      await forwardWithoutAuthor(accountId, chatId, forward.id, target.id);
      if (mounted.current) {
        setFeedback(() => () => (t("Message forwarded to {title} without quoting the original author.", { title: target.title })));
        setForward(null);
        invalidate(target.id);
      }
    } catch (cause: unknown) {
      if (mounted.current) { setFeedback(() => () => ('')); setActionError(toApiError(cause)); reportError(cause); }
    } finally {
      pending.current = false;
      if (mounted.current) setBusy(false);
    }
  }

  return (
    <div className="history-region">
      <div className="history-toolbar">
        <p className="field-hint" role="status">{source === 'cache' || connection !== 'online' ? t("Saved messages · cache may be incomplete") : t("Synced messages · oldest first")}</p>
        <div className="history-toolbar-actions">
          {onSearch && <button type="button" className="secondary-button" disabled={busy} onClick={onSearch}>{t("Search this chat")}</button>}
          <button type="button" className="secondary-button" disabled={loading || busy || connection !== 'online'} onClick={refresh}>{t("Refresh messages")}</button>
        </div>
      </div>
      {pinned && <div className="pinned-bar"><div><strong>{t("Pinned")}</strong><button className="text-button pinned-target" dir="auto" type="button" onClick={() => void beginJump(pinned.id)}>{pinned.text || pinned.documentName || (pinned.hasDocument ? t("Document") : t("Media message"))}{!messages.some((message) => message.id === pinned.id) && t(" · load message")}</button></div>
        <div className="pinned-bar-actions">
          <button type="button" className="secondary-button" disabled={busy} onClick={(event) => void openPinnedList(event.currentTarget)}>{t("View all pinned")}</button>
          <button type="button" className="secondary-button" disabled={busy} onClick={() => void changePin(pinned, false)}>{t("Unpin")}</button>
        </div>
      </div>}
      {pinStatus && <p className="field-hint" role="status">{pinStatus}</p>}
      {jumpBusy && <p className="request-status" role="status">{t("Loading message context…")}</p>}
      {jumpError && <ErrorNotice error={jumpError} />}
      {error && <ErrorNotice error={error} />}
      {loading && <p className="request-status" role="status">{messages.length ? t("Updating messages…") : t("Loading messages…")}</p>}
      <div className="history-scroll" ref={scrollRef} onScroll={rememberScroll} tabIndex={0} role="region" aria-label={t("Message history")} aria-busy={loading}>
      {hasMore && <button type="button" className="secondary-button load-older" disabled={loading} onClick={() => { rememberScroll(); olderRequested.current = true; loadOlder(); }}>{t(source === 'cache' ? 'Load older saved messages' : 'Load older messages')}</button>}
      {!loading && historyEntries.length === 0 && <p className="list-status">{source === 'cache' ? t("No saved messages. Connect to load this chat.") : t("No messages in this chat yet.")}</p>}
      {historyEntries.length > 0 && (
        <ol className="message-list" aria-label={t("Messages")}>
          {historyEntries.map((entry) => {
            if (entry.kind === 'message') {
              const { message } = entry;
              return (
                <li key={message.id} data-message-id={message.id} tabIndex={-1} className={`message-row${message.outgoing ? ' outgoing' : ''}${highlightedId === message.id ? ' highlighted' : ''}`}
                  onContextMenu={(event) => {
                    event.preventDefault();
                    const trigger = event.currentTarget.querySelector<HTMLButtonElement>('.message-actions');
                    if (trigger) showMenu(message, trigger, event.clientX, event.clientY);
                  }}>
                  <div className="message-content">
                    <p className="message-meta"><span className="delivery-status" role="img" aria-label={t(message.outgoing ? (message.id <= (chat?.readOutboxMaxId ?? 0) ? 'Read' : 'Sent') : 'Received')}><span className="delivery-text" aria-hidden="true">{t(message.outgoing ? (message.id <= (chat?.readOutboxMaxId ?? 0) ? 'Read' : 'Sent') : 'Received')}</span><span className="delivery-checks" aria-hidden="true">{message.outgoing ? <svg aria-hidden="true" viewBox="0 0 24 16" width="24" height="16" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round"><path d="m2 8 4 4L16 2" />{message.id <= (chat?.readOutboxMaxId ?? 0) && <path d="m10 11 2 2L22 3" />}</svg> : t('Received')}</span></span> · {t('Message {id}', { id: formatNumber(message.id) })}{message.editDate ? t(' · edited') : ''}</p>
                    {replyPreview(message.replyToId, message.quoteText)}
                    {editing?.id === message.id ? <form className="inline-editor" aria-busy={busy} onSubmit={(event) => { event.preventDefault(); void confirmEdit(); }}>
                      <label htmlFor={`edit-message-${message.id}`}>{t("Edit text or caption")}</label>
                      <textarea dir="auto" ref={inlineEditorRef} id={`edit-message-${message.id}`} rows={3} maxLength={4096} value={editText} disabled={busy} onChange={(event) => setEditText(event.target.value)} aria-describedby={editError ? 'edit-error' : undefined} />
                      {editError && <ErrorNotice error={editError} id="edit-error" />}
                      <div className="forward-actions"><button type="button" className="secondary-button" disabled={busy} onClick={() => setEditing(null)}>{t("Cancel")}</button><button type="submit" className="primary-button" disabled={busy}>{busy ? t("Saving…") : t("Save")}</button></div>
                    </form> : message.text && <FormattedText text={message.text} entities={message.entities} />}
                    {translations[message.id] && <div className="message-translation" dir="auto">{translations[message.id]}<small>{t('Translated by Telegram.')}</small></div>}
                    {!message.poll && <MessageMediaView key={`${accountId}:${chatId}:${message.id}:${message.editDate ?? 0}`} accountId={accountId} chatId={chatId} messageId={message.id} />}
                    {message.hasDocument && <p className="document-label">{t('Document: {name}', { name: message.documentName ?? t('Original filename unavailable') })}</p>}
                    {message.poll && <PollCard accountId={accountId} chatId={chatId} message={message} />}
                    {(message.inlineKeyboard?.length ?? 0) > 0 && <div className="inline-keyboard" role="group" aria-label={t('Bot buttons')}>
                      {message.inlineKeyboard!.map((row, rowIndex) => <div className="inline-keyboard-row" key={rowIndex}>
                        {row.map((button, buttonIndex) => {
                          const href = button.action === 'url' ? safeExternalUrl(button.value) : undefined;
                          if (href) return <a key={buttonIndex} className="inline-keyboard-button" href={href} target="_blank" rel="noopener noreferrer">{button.text}</a>;
                          if (button.action === 'callback' && button.value) return <button key={buttonIndex} type="button" className="inline-keyboard-button" onClick={() => void pressButton(message, button.value!)}>{button.text}</button>;
                          if (button.action === 'copy' && button.value) return <button key={buttonIndex} type="button" className="inline-keyboard-button" onClick={() => void navigator.clipboard.writeText(button.value!).catch(() => setActionError(toApiError(new Error('Could not copy text.'))))}>{button.text}</button>;
                          return <span key={buttonIndex} className="inline-keyboard-button disabled" aria-disabled="true">{button.text}</span>;
                        })}
                      </div>)}
                    </div>}
                    {(message.reactions?.length ?? 0) > 0 && <div className="reaction-row" role="group" aria-label={t("Reactions to message {id}", { id: formatNumber(message.id) })}>
                      {message.reactions.map((reaction: MessageReaction) => {
                        const key = `${message.id}:${reaction.emoji}`;
                        return <button key={reaction.emoji} type="button" className={`reaction-chip${reaction.chosen ? ' chosen' : ''}`} aria-pressed={reaction.chosen}
                          aria-label={t(reaction.chosen ? '{emoji}: {reactions}. Your reaction is selected. Activate to remove it.' : '{emoji}: {reactions}. Activate to react.', { emoji: reaction.emoji, reactions: plural("{count} reaction", "{count} reactions", reaction.count) })}
                          disabled={sending || reactionsBusy.has(key)}
                          onClick={() => void toggleReaction(message, reaction.emoji, !reaction.chosen)}>
                          <span aria-hidden="true">{reaction.emoji}</span><span className="reaction-count">{formatNumber(reaction.count)}</span>
                        </button>;
                      })}
                      <button type="button" className="reaction-chip reaction-add" aria-label={t("Add a reaction to message {id}", { id: formatNumber(message.id) })} aria-haspopup="menu"
                        disabled={busy || sending} onClick={(event) => { const rect = event.currentTarget.getBoundingClientRect(); showMenu(message, event.currentTarget, rect.left, rect.bottom); }}>
                        <span aria-hidden="true">＋</span>
                      </button>
                    </div>}
                  </div>
                  <button type="button" className="secondary-button message-actions" aria-label={t("Actions for message {id}", { id: formatNumber(message.id) })}
                    aria-haspopup="menu" aria-expanded={menu?.message.id === message.id} disabled={busy || sending}
                    onKeyDown={(event) => {
                      if (event.key === 'ContextMenu' || (event.shiftKey && event.key === 'F10')) {
                        event.preventDefault();
                        const rect = event.currentTarget.getBoundingClientRect();
                        showMenu(message, event.currentTarget, rect.left, rect.bottom);
                      }
                    }}
                    onClick={(event) => {
                      const rect = event.currentTarget.getBoundingClientRect();
                      showMenu(message, event.currentTarget, rect.left, rect.bottom);
                    }}>{t("Actions")}</button>
                </li>
              );
            }

            const { item } = entry;
            const retryWait = item.nextAttemptAt !== null && item.nextAttemptAt * 1000 > now;
            const retryTime = retryWait ? formatDateTime(new Date(item.nextAttemptAt! * 1000), { dateStyle: 'short', timeStyle: 'short' }) : '';
            const canRetry = item.canRetry && (item.state === 'failed' || item.state === 'uncertain');
            const canCancel = item.canCancel && (item.state === 'queued' || item.state === 'failed');
            const rowBusy = outboxBusyIds.has(item.clientId);
            return (
              <li key={`outbox:${item.clientId}`} className="message-row outgoing outbox-row" data-outbox-client-id={item.clientId}>
                <div className="message-content">
                  <p className="message-meta"><span className="outbox-status">{t(OUTBOX_STATUS_LABELS[item.state])}</span>{item.messageId !== null && ` · ${t('Message {id}', { id: formatNumber(item.messageId) })}`}{item.silent && t(" · Silent")}{item.sendWhenOnline && t(" · Send when online")}</p>
                  {replyPreview(item.replyToId)}
                  {item.text && <FormattedText text={item.text} entities={item.entities} />}
                  {(item.media?.length ?? 0) > 0 && <p className="outbox-detail">{plural("{count} attachment", "{count} attachments", item.media!.length)}</p>}
                  {item.scheduleDate != null && <p className="outbox-detail" role="status">{t("Scheduled for {date}. Delivery is not confirmed until it is sent.", { date: formatDateTime(new Date(item.scheduleDate * 1000), { dateStyle: "medium", timeStyle: "short" }) })}</p>}
                  {item.silent && <p className="outbox-detail">{t("Silent delivery: the recipient is not notified with a sound.")}</p>}
                  {item.sendWhenOnline && <p className="outbox-detail">{t("Held until this account is online and the recipient is reachable.")}</p>}
                  {item.state === 'sent' && <p className="outbox-detail">{t("Telegram confirmed this message; it is syncing with saved history.")}</p>}
                  {item.errorMessage && <p className="outbox-detail">{item.errorMessage}</p>}
                  {entry.blockedByEarlier && <p className="outbox-detail">{t("Waiting for an earlier message in this chat to finish.")}</p>}
                  {retryWait && <p className="outbox-detail" role="status">{t(canRetry ? 'Retry available after {date}.' : 'Delivery waits until {date}.', { date: retryTime })}</p>}
                  {canCancel && <p className="outbox-detail">{t("Cancellation removes only this unsent queue item; it cannot unsend a delivered message.")}</p>}
                </div>
                {(canRetry || canCancel) && <div className="outbox-actions">
                  {canRetry && <button type="button" className="secondary-button" aria-label={t("Retry message {id}", { id: item.clientId })} disabled={rowBusy || retryWait} onClick={() => void updateOutbox(item, 'retry')}>{t("Retry")}</button>}
                  {canCancel && <button type="button" className="secondary-button" aria-label={t("Cancel queued message {id}", { id: item.clientId })} disabled={rowBusy} onClick={() => void updateOutbox(item, 'cancel')}>{t("Cancel")}</button>}
                  {rowBusy && <span className="field-hint" role="status">{t("Updating queue…")}</span>}
                </div>}
              </li>
            );
          })}
        </ol>
      )}
      </div>
      {newMessages && <button className="secondary-button new-messages" type="button" onClick={() => { const element = scrollRef.current; if (element) element.scrollTop = element.scrollHeight; rememberScroll(); }}>{t("New messages · Jump to latest")}</button>}
      {feedback && <p className="action-feedback" role="status">{feedback}</p>}
      {actionError && !forward && !deletion && !pinnedListOpen && <ErrorNotice error={actionError} />}
      {menu && <div ref={menuRef} className="message-context-menu" role="menu" aria-label={t("Message {id} actions", { id: formatNumber(menu.message.id) })}
        style={{ left: menu.x, top: menu.y }} onKeyDown={menuKeyDown}>
        <button type="button" role="menuitem" tabIndex={-1} disabled={busy} onClick={() => { const message = menu.message; closeMenu(); onReply(message); }}>{t("Reply")}</button>
        <div className="reaction-picker" role="group" aria-label={t("React to message {id}", { id: formatNumber(menu.message.id) })}>
          {REACTION_EMOJIS.map((emoji) => {
            const key = `${menu.message.id}:${emoji}`;
            return <button key={emoji} type="button" role="menuitem" tabIndex={-1} className="reaction-picker-button"
              aria-label={chosenReaction(menu.message, emoji) ? t("Remove your {emoji} reaction", { emoji }) : t("React with {emoji}", { emoji })}
              disabled={busy || sending || reactionsBusy.has(key)}
              onClick={() => { const message = menu.message; const active = !chosenReaction(message, emoji); closeMenu(); void toggleReaction(message, emoji, active); }}>
              <span aria-hidden="true">{emoji}</span>
            </button>;
          })}
        </div>
        {menu.message.outgoing && <button type="button" role="menuitem" tabIndex={-1} disabled={busy} onClick={() => { setEditing(menu.message); setEditText(menu.message.text); setEditError(null); closeMenu(); }}>{t("Edit text or caption")}</button>}
        <button type="button" role="menuitem" tabIndex={-1} disabled={!menu.message.text && !menu.selectedText} onClick={() => void copyText(menu.message, menu.selectedText)}>{menu.selectedText ? t("Copy selection") : t("Copy text")}</button>
        <button type="button" role="menuitem" tabIndex={-1} disabled={!menu.message.text || translating === menu.message.id} onClick={() => void translate(menu.message)}>{translating === menu.message.id ? t("Translating…") : t("Translate")}</button>
        <button type="button" role="menuitem" tabIndex={-1} onClick={() => { setInfo(menu.message); closeMenu(); }}>{t("Message info")}</button>
        <button type="button" role="menuitem" tabIndex={-1} disabled={busy || !pinLoaded} onClick={() => void changePin(menu.message, pinned?.id !== menu.message.id)}>{pinned?.id === menu.message.id ? t("Unpin") : t("Pin")}</button>
        <button type="button" role="menuitem" tabIndex={-1} className="destructive-button" disabled={busy} onClick={() => { setDeletion({ message: menu.message, forEveryone: false }); setActionError(null); closeMenu(); }}>{t("Delete for me")}</button>
        {menu.message.outgoing && <button type="button" role="menuitem" tabIndex={-1} className="destructive-button" disabled={busy} onClick={() => { setDeletion({ message: menu.message, forEveryone: true }); setActionError(null); closeMenu(); }}>{t("Delete for everyone")}</button>}
        <button type="button" role="menuitem" tabIndex={-1} onClick={() => {
          setForward(menu.message); setDestination(''); setActionError(null); setFeedback(() => () => ('')); closeMenu();
        }}>{t("Forward without quoting")}</button>
        <button type="button" role="menuitem" tabIndex={-1} disabled={!menu.message.hasDocument} onClick={() => void save(menu.message)}>{t("Save with original name")}</button>
      </div>}
      {forward && <dialog ref={dialogRef} className="forward-dialog" aria-labelledby="forward-heading" aria-describedby="forward-description"
        onCancel={(event) => { if (pending.current) event.preventDefault(); else setForward(null); }}>
        <form onSubmit={(event) => { event.preventDefault(); void confirmForward(); }} aria-busy={busy}>
          <h3 id="forward-heading">{t("Forward without quoting")}</h3>
          <p id="forward-description">{t("Send this message to the selected chat without the original author attribution. Protected content cannot be forwarded.")}</p>
          <label htmlFor="forward-destination">{t("Destination chat")}</label>
          <select id="forward-destination" value={destination} onChange={(event) => setDestination(event.target.value)} disabled={busy} required autoFocus>
            <option value="" disabled>{t("Choose a chat")}</option>
            {chats.map((chat) => <option key={chat.id} value={chat.id}>{chat.title}</option>)}
          </select>
          {actionError && <ErrorNotice error={actionError} />}
          {busy && <p role="status">{t("Forwarding message…")}</p>}
          <div className="forward-actions">
            <button className="secondary-button" type="button" disabled={busy} onClick={() => setForward(null)}>{t("Cancel")}</button>
            <button className="primary-button" type="submit" disabled={busy || !destination}>{busy ? t("Forwarding…") : t("Confirm forward")}</button>
          </div>
        </form>
      </dialog>}
      {(info || deletion) && <dialog ref={detailsDialogRef} className="forward-dialog message-info-dialog" aria-labelledby="message-dialog-heading" aria-describedby="message-dialog-description" onCancel={(event) => { if (pending.current) event.preventDefault(); else { setInfo(null); setDeletion(null); } }}>
        {info ? <div className="message-info"><h3 id="message-dialog-heading">{t("Message info")}</h3><p id="message-dialog-description">{t("Details for this message.")}</p><dl><dt>{t("Message ID")}</dt><dd>{formatNumber(info.id)}</dd><dt>{t("Date and time")}</dt><dd>{formatDateTime(new Date(info.date * 1000))}</dd><dt>{t("Edited")}</dt><dd>{info.editDate ? formatDateTime(new Date(info.editDate * 1000)) : t("Not edited")}</dd><dt>{t("Direction")}</dt><dd>{info.outgoing ? t("Outgoing") : t("Incoming")}</dd><dt>{t("Document name")}</dt><dd dir="auto">{info.documentName || t("None")}</dd><dt>{t("Reply target")}</dt><dd>{info.replyToId == null ? t('None') : formatNumber(info.replyToId)}</dd></dl><div className="forward-actions"><button type="button" className="secondary-button" autoFocus onClick={() => setInfo(null)}>{t("Close")}</button></div></div> : deletion && <form onSubmit={(event) => { event.preventDefault(); void confirmDelete(); }} aria-busy={busy}>
          <h3 id="message-dialog-heading">{t(deletion.forEveryone ? 'Delete for everyone?' : 'Delete for me?')}</h3><p id="message-dialog-description">{deletion.forEveryone ? t("This permanently deletes the message from Telegram for everyone. This cannot be undone.") : t("This permanently hides the message on this device only. It does not delete it from Telegram or for other people.")}</p>
          {actionError && <ErrorNotice error={actionError} />}<div className="forward-actions"><button type="button" className="secondary-button" autoFocus disabled={busy} onClick={() => setDeletion(null)}>{t("Cancel")}</button><button type="submit" className="secondary-button destructive-button" disabled={busy}>{busy ? t("Deleting…") : t("Delete message")}</button></div>
        </form>}
      </dialog>}
      {pinnedListOpen && <dialog ref={pinnedListDialogRef} className="forward-dialog pinned-list-dialog" aria-labelledby="pinned-list-heading" aria-describedby="pinned-list-description"
        onCancel={(event) => { event.preventDefault(); setPinnedListOpen(false); }}>
        <div className="pinned-list-header">
          <h3 id="pinned-list-heading">{t("Pinned messages")}</h3>
          <button type="button" className="secondary-button" onClick={() => setPinnedListOpen(false)}>{t("Close")}</button>
        </div>
        <p id="pinned-list-description">{t("All pinned messages in this chat. Select one to open and jump to it in the history.")}</p>
        {pinnedListBusy && <p className="request-status" role="status">{t("Loading pinned messages…")}</p>}
        {pinnedListError && <ErrorNotice error={pinnedListError} />}
        {pinnedList && pinnedList.length === 0 && <p className="list-status">{t("No pinned messages in this chat.")}</p>}
        {pinnedList && pinnedList.length > 0 && <ol className="pinned-list">
          {pinnedList.map((message) => (
            <li key={message.id}>
              <button type="button" className="pinned-list-row" onClick={() => { setPinnedListOpen(false); void beginJump(message.id); }}>
                <span className="pinned-list-text" dir="auto">{message.text || message.documentName || (message.hasDocument ? t("Document") : t("Media or service message"))}</span>
                <span className="pinned-list-meta">{formatDateTime(new Date(message.date * 1000), { dateStyle: 'medium', timeStyle: 'short' })} · {t('Message {id}', { id: formatNumber(message.id) })}</span>
              </button>
            </li>
          ))}
        </ol>}
      </dialog>}
    </div>
  );
}
