import { t, plural, formatNumber, formatDateTime } from './i18n';
import { useEffect, useRef, useState } from 'react';
import type { FormEvent } from 'react';
import { resolveMessageLink, searchMessages, toApiError } from './api';
import type { ApiError, ConversationChat, SearchHit } from './api';
import { ErrorNotice } from './AuthPanel';

export type SearchScope = 'all' | 'chat';

interface SearchDialogProps {
  accountId: string;
  chats: ConversationChat[];
  currentChatId: string | null;
  currentChatTitle: string | null;
  initialScope: SearchScope;
  onOpenMessage: (chat: ConversationChat, messageId: number) => boolean;
  onClose: () => void;
}

type DialogMode = 'search' | 'link';

export function SearchDialog({ accountId, chats, currentChatId, currentChatTitle, initialScope, onOpenMessage, onClose }: SearchDialogProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const searchInputRef = useRef<HTMLInputElement>(null);
  const linkInputRef = useRef<HTMLInputElement>(null);
  const opener = useRef<HTMLElement | null>(null);
  const mounted = useRef(false);
  const [mode, setMode] = useState<DialogMode>('search');
  const [scope, setScope] = useState<SearchScope>(initialScope === 'chat' && currentChatId ? 'chat' : 'all');
  const [query, setQuery] = useState('');
  const [results, setResults] = useState<SearchHit[]>([]);
  const [searchedQuery, setSearchedQuery] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<ApiError | null>(null);
  const [link, setLink] = useState('');
  const [linkError, setLinkError] = useState<ApiError | null>(null);

  if (opener.current === null && typeof document !== 'undefined' && document.activeElement instanceof HTMLElement) {
    opener.current = document.activeElement;
  }

  useEffect(() => {
    mounted.current = true;
    const dialog = dialogRef.current;
    dialog?.showModal();
    searchInputRef.current?.focus();
    return () => {
      mounted.current = false;
      dialog?.close();
      opener.current?.focus();
    };
  }, []);

  useEffect(() => {
    if (mode === 'link') linkInputRef.current?.focus();
    else searchInputRef.current?.focus();
  }, [mode]);

  async function runSearch(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const value = query.trim();
    if (!value || busy) return;
    const chatFilter = scope === 'chat' ? currentChatId : null;
    if (scope === 'chat' && !chatFilter) {
      setError({ code: 'chat_unavailable', message: t("Select a chat before searching within it.") });
      return;
    }
    setBusy(true);
    setError(null);
    setResults([]);
    setSearchedQuery(value);
    try {
      const hits = await searchMessages(accountId, value, chatFilter, 50);
      if (mounted.current) setResults(hits);
    } catch (cause) {
      if (mounted.current) setError(toApiError(cause));
    } finally {
      if (mounted.current) setBusy(false);
    }
  }

  function openHit(hit: SearchHit) {
    const chat = chats.find((item) => item.id === hit.chatId);
    if (!chat) {
      setError({ code: 'chat_unavailable', message: t("This chat is not in the current chat list. Refresh chats and try again.") });
      return;
    }
    if (onOpenMessage(chat, hit.message.id)) onClose();
    else setError({ code: 'jump_unavailable', message: t("Wait for the current send to finish before opening another message.") });
  }

  async function openLink(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const value = link.trim();
    if (!value || busy) return;
    if (!/^(?:https?:\/\/)?(?:t\.me|telegram\.me)\/[^\s]+$/i.test(value) && !/^tg:\/\/[^\s]+$/i.test(value)) {
      setLinkError({ code: 'invalid_link', message: t("Enter a t.me or tg:// message link, such as https://t.me/name/123.") });
      return;
    }
    setBusy(true);
    setLinkError(null);
    try {
      const target = await resolveMessageLink(accountId, value);
      if (!mounted.current) return;
      const chat = chats.find((item) => item.id === target.chatId);
      if (!chat) {
        setLinkError({ code: 'chat_unavailable', message: t("The linked chat is not in this account’s chat list. Refresh chats and try again.") });
        return;
      }
      if (onOpenMessage(chat, target.messageId)) onClose();
      else setLinkError({ code: 'jump_unavailable', message: t("Wait for the current send to finish before opening another message.") });
    } catch (cause) {
      if (mounted.current) setLinkError(toApiError(cause));
    } finally {
      if (mounted.current) setBusy(false);
    }
  }

  function switchMode(next: DialogMode) {
    setMode(next);
    setError(null);
    setLinkError(null);
  }

  return (
    <dialog ref={dialogRef} className="forward-dialog search-dialog" aria-labelledby="message-search-heading" aria-describedby="message-search-description"
      onCancel={(event) => { event.preventDefault(); onClose(); }}>
      <div className="search-dialog-header">
        <h3 id="message-search-heading">{mode === 'search' ? t("Search messages") : t("Open message link")}</h3>
        <button type="button" className="secondary-button" onClick={onClose}>{t("Close")}</button>
      </div>
      <p id="message-search-description" className="field-hint">
        {mode === 'search'
          ? t("Search saved and synced message text. Selecting a result opens its chat and jumps to the message.")
          : t("Paste a public t.me or tg:// link to open its chat and jump to the linked message.")}
      </p>
      {mode === 'search' ? (
        <form className="search-form" onSubmit={(event) => void runSearch(event)} aria-busy={busy}>
          <fieldset className="search-scope">
            <legend>{t("Search scope")}</legend>
            <label className="check-label"><input type="radio" name="search-scope" value="all" checked={scope === 'all'} disabled={busy} onChange={() => setScope('all')} />{t("All chats")}</label>
            <label className="check-label"><input type="radio" name="search-scope" value="chat" checked={scope === 'chat'} disabled={busy || !currentChatId} onChange={() => setScope('chat')} />{t("This chat")}{currentChatTitle ? ` (${currentChatTitle})` : ''}</label>
          </fieldset>
          <label htmlFor="message-search-query">{t("Search query")}</label>
          <div className="search-query-row">
            <input ref={searchInputRef} id="message-search-query" dir="auto" type="search" value={query} onChange={(event) => setQuery(event.target.value)} disabled={busy} maxLength={256} autoComplete="off" required />
            <button type="submit" className="primary-button" disabled={busy || !query.trim()}>{busy ? t("Searching…") : t("Search")}</button>
          </div>
          <p className="request-status" role="status" aria-live="polite">
            {busy ? t("Searching messages…") : error ? t("Search failed.") : searchedQuery ? plural("{count} result for “{query}”", "{count} results for “{query}”", results.length, { query: searchedQuery }) : t("Enter a word or phrase to search.")}
          </p>
          {error && <ErrorNotice error={error} />}
          {!busy && !error && searchedQuery && results.length === 0 && <p className="list-status">{t(scope === 'chat' ? 'No messages match “{query}” in this chat.' : 'No messages match “{query}”.', { query: searchedQuery })}</p>}
          {results.length > 0 && <ol className="search-results" aria-label={t("Message search results")}>
            {results.map((hit) => (
              <li key={`${hit.chatId}:${hit.message.id}`}>
                <button type="button" className="search-result" onClick={() => openHit(hit)} disabled={busy}>
                  <span className="search-result-title" dir="auto">{hit.chatTitle}</span>
                  <span className="search-result-text" dir="auto">{hit.message.text || hit.message.documentName || (hit.message.hasDocument ? t("Document") : t("Media or service message"))}</span>
                  <span className="search-result-meta">{formatDateTime(new Date(hit.message.date * 1000), { dateStyle: 'medium', timeStyle: 'short' })} · {t('Message {id}', { id: formatNumber(hit.message.id) })}{hit.message.outgoing ? t(" · Sent") : ''}</span>
                </button>
              </li>
            ))}
          </ol>}
          <div className="search-dialog-footer">
            <button type="button" className="text-button" onClick={() => switchMode('link')}>{t("Open message link…")}</button>
          </div>
        </form>
      ) : (
        <form className="search-form" onSubmit={(event) => void openLink(event)} aria-busy={busy}>
          <label htmlFor="message-link-input">{t("Message link")}</label>
          <input ref={linkInputRef} id="message-link-input" dir="ltr" type="text" inputMode="url" value={link} onChange={(event) => { setLink(event.target.value); setLinkError(null); }}
            disabled={busy} placeholder="https://t.me/name/123" autoComplete="off" spellCheck={false} required />
          <p className="field-hint">{t("Public links and tg:// links that belong to this account are supported. Invalid links show an error.")}</p>
          {linkError && <ErrorNotice error={linkError} />}
          {busy && <p className="request-status" role="status">{t("Resolving link…")}</p>}
          <div className="forward-actions">
            <button type="button" className="secondary-button" disabled={busy} onClick={() => switchMode('search')}>{t("Back to search")}</button>
            <button type="submit" className="primary-button" disabled={busy || !link.trim()}>{busy ? t("Opening…") : t("Open link")}</button>
          </div>
        </form>
      )}
    </dialog>
  );
}
