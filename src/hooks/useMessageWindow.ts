import { useCallback, useEffect, useRef, useState } from 'react';
import { getMessages, refreshMessages, toApiError } from '../api';
import type { ApiError, ConversationMessage, MessagePage } from '../api';
import { useConversations } from '../ConversationProvider';

export function useMessageWindow(chatId: string) {
  const { accountId, connection, subscribe, reportError, localDataBoundary } = useConversations();
  const [messages, setMessages] = useState<ConversationMessage[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<ApiError | null>(null);
  const [hasMore, setHasMore] = useState(false);
  const [source, setSource] = useState<'cache' | 'server'>('cache');
  const operations = useRef({
    refresh: () => {},
    older: () => {},
    mergeContext: (_context: ConversationMessage[]) => {},
    applyMessage: (_message: ConversationMessage) => {},
  });
  const online = useRef(connection === 'online');
  online.current = connection === 'online';

  useEffect(() => {
    let disposed = false;
    let busy = false;
    let refreshQueued = false;
    let cursor: number | null = null;
    let pageCount = 1;
    let authoritative = false;
    const rows = new Map<number, ConversationMessage>();
    let generation = localDataBoundary.generation;
    // Live tombstones are permanent for this window. Snapshot omissions can reappear
    // only in a newer authoritative response, never a stale cached page.
    const deleted = new Map<number, { revision: number; permanent: boolean }>();
    const publish = () => {
      if (!disposed) setMessages([...rows.values()].sort((a, b) => a.id - b.id));
    };
    const merge = (incoming: ConversationMessage[], server = false) => {
      for (const message of incoming) {
        if (message.accountId !== accountId || message.chatId !== chatId) continue;
        const tombstone = deleted.get(message.id);
        if (tombstone && (tombstone.permanent || !server || message.revision <= tombstone.revision)) continue;
        if (message.revision >= (rows.get(message.id)?.revision ?? -1)) {
          deleted.delete(message.id);
          rows.set(message.id, message);
        }
      }
    };
    const apply = (page: MessagePage) => {
      if (disposed || page.accountId !== accountId || page.chatId !== chatId || page.revision < localDataBoundary.revision) return;
      for (const id of page.deletedIds) {
        if ((rows.get(id)?.revision ?? -1) <= page.revision) rows.delete(id);
        const old = deleted.get(id);
        if (!old || (!old.permanent && old.revision <= page.revision)) deleted.set(id, { revision: page.revision, permanent: false });
      }
      merge(page.messages, page.source === 'server');
      publish();
    };
    const failure = (cause: unknown) => {
      if (!disposed) { setError(toApiError(cause)); reportError(cause); }
    };
    const finish = () => {
      busy = false;
      if (!disposed) {
        setLoading(false);
        if (refreshQueued && online.current) { refreshQueued = false; void refresh(); }
      }
    };
    const refresh = async () => {
      if (disposed || !online.current) return;
      if (busy) { refreshQueued = true; return; }
      busy = true;
      authoritative = false;
      setHasMore(false);
      setLoading(true);
      const requestGeneration = generation;
      setError(null);
      let floor: number | null = null;
      for (const id of rows.keys()) if (floor === null || id < floor) floor = id;
      const count = pageCount;
      let before: number | null = null;
      let fetched = 0;
      try {
        // Re-walk the entire visible window using fresh server cursors. Fixed old
        // page boundaries would leave a gap after new messages shift page one.
        while (!disposed) {
          const page = await refreshMessages(accountId, chatId, before);
          if (disposed || generation !== requestGeneration) return;
          apply(page);
          authoritative = true;
          setSource('server');
          fetched++;
          cursor = page.nextBeforeId;
          setHasMore(page.hasMore && cursor !== null);
          if (!page.hasMore || cursor === null || (fetched >= count && (floor === null || cursor <= floor))) break;
          if (cursor === before) break;
          before = cursor;
        }
        pageCount = fetched;
      } catch (cause) { failure(cause); }
      finally { finish(); }
    };
    const older = async () => {
      if (disposed || busy || cursor === null || (online.current && !authoritative)) return;
      busy = true;
      setLoading(true);
      setError(null);
      const requestGeneration = generation;
      const before = cursor;
      try {
        const cached = await getMessages(accountId, chatId, before).catch((cause: unknown) => {
          if (!online.current) throw cause;
          return null;
        });
        if (disposed || generation !== requestGeneration) return;
        if (cached) apply(cached);
        if (online.current) {
          const page = await refreshMessages(accountId, chatId, before);
          if (disposed || generation !== requestGeneration) return;
          apply(page);
          authoritative = true;
          setSource('server');
          cursor = page.nextBeforeId;
          setHasMore(page.hasMore && cursor !== null);
        } else if (cached) {
          setSource('cache');
          cursor = cached.nextBeforeId;
          setHasMore(cached.hasMore && cursor !== null);
        }
        pageCount++;
      } catch (cause) { failure(cause); }
      finally { finish(); }
    };
    const mergeContext = (context: ConversationMessage[]) => {
      // Context is a read-only viewport around a jump target. It must never
      // move the pagination cursor, flip hasMore, or claim server authority.
      merge(context, true);
      publish();
    };
    const applyMessage = (message: ConversationMessage) => {
      if (disposed) return;
      merge([message], true);
      publish();
    };
    operations.current = { refresh: () => { void refresh(); }, older: () => { void older(); }, mergeContext, applyMessage };
    const unsubscribe = subscribe((event) => {
      const change = event.change;
      // React may batch offline -> online into one render. Consume the link
      // transition synchronously so reconnect reconciliation cannot be skipped.
      if (change.kind === 'local_data_cleared') {
        generation = localDataBoundary.generation;
        refreshQueued = false;
        for (const [id, message] of rows) {
          if (change.cutoff === null || message.date < change.cutoff) rows.delete(id);
        }
        cursor = null;
        pageCount = 1;
        authoritative = false;
        setHasMore(false);
        setSource('cache');
        setError(null);
        publish();
        return;
      }
      if (change.kind === 'connection') {
        const wasOnline = online.current;
        online.current = change.state === 'online';
        if (!online.current) setSource('cache');
        else if (!wasOnline) void refresh();
      } else if (change.kind === 'messages' && change.chatId === chatId) { merge(change.messages); publish(); }
      else if (change.kind === 'deleted' && change.chatId === chatId) {
        for (const id of change.messageIds) {
          deleted.set(id, { revision: event.revision, permanent: true });
          rows.delete(id);
        }
        publish();
      } else if (change.kind === 'resync' && (change.chatId === null || change.chatId === chatId)) void refresh();
    });
    busy = true;
    setLoading(true);
    const initialGeneration = generation;
    void getMessages(accountId, chatId).then((page) => {
      if (disposed || generation !== initialGeneration) return;
      apply(page);
      if (!authoritative) { cursor = page.nextBeforeId; setHasMore(page.hasMore && cursor !== null); }
    }).catch(failure).finally(() => {
      if (online.current && generation === initialGeneration) refreshQueued = true;
      finish();
    });
    return () => {
      disposed = true;
      unsubscribe();
      operations.current = { refresh: () => {}, older: () => {}, mergeContext: () => {}, applyMessage: () => {} };
    };
  }, [accountId, chatId, subscribe, reportError, localDataBoundary]);

  useEffect(() => {
    if (connection !== 'online') setSource('cache');
  }, [connection]);
  const refresh = useCallback(() => operations.current.refresh(), []);
  const loadOlder = useCallback(() => operations.current.older(), []);
  const mergeContext = useCallback((context: ConversationMessage[]) => operations.current.mergeContext(context), []);
  const applyMessage = useCallback((message: ConversationMessage) => operations.current.applyMessage(message), []);
  return { messages, loading, error, hasMore, source, refresh, loadOlder, mergeContext, applyMessage };
}
