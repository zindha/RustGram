import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import { listen } from '@tauri-apps/api/event';
import type { UnlistenFn } from '@tauri-apps/api/event';
import { cancelOutbox as cancelOutboxCommand, getChats, initUpdates, listOutbox, refreshChats, retryOutbox as retryOutboxCommand, toApiError } from './api';
import type { ApiError, ConnectionState, ConversationChat, ConversationEvent, OutboxItem } from './api';

export interface PresencePayload {
  account_id: string;
  chat_id: number;
  user_id: number;
  action: 'typing' | 'online' | 'offline';
  until?: number | null;
}

type Subscriber = (event: ConversationEvent) => void;
interface WorkspaceState {
  accountId: string;
  chats: ConversationChat[];
  mergeChats: (incoming: ConversationChat[]) => void;
  connection: ConnectionState;
  error: ApiError | null;
  loaded: boolean;
  refreshing: boolean;
  outbox: OutboxItem[];
  localDataBoundary: { revision: number; generation: number };
  mergeOutbox: (items: OutboxItem[]) => void;
  retryOutboxItem: (clientId: string) => Promise<OutboxItem>;
  cancelOutboxItem: (clientId: string) => Promise<OutboxItem>;
  presence: Map<number, PresencePayload>;
  refresh: () => Promise<void>;
  subscribe: (subscriber: Subscriber) => () => void;
  invalidate: (chatId: string) => void;
  reportError: (cause: unknown) => void;
}
const WorkspaceContext = createContext<WorkspaceState | null>(null);

export function ConversationProvider({ accountId, onUnauthorized, children }: {
  accountId: string; onUnauthorized: (error: ApiError) => void; children: ReactNode;
}) {
  const [chats, setChats] = useState<ConversationChat[]>([]);
  const [outbox, setOutbox] = useState<OutboxItem[]>([]);
  const outboxRef = useRef(new Map<string, OutboxItem>());
  const localDataBoundary = useRef({ revision: -1, generation: 0 }).current;
  const removedClientIds = useRef(new Set<string>());
  const [connection, setConnection] = useState<ConnectionState>('connecting');
  const [error, setError] = useState<ApiError | null>(null);
  const [loaded, setLoaded] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [presence, setPresence] = useState(() => new Map<number, PresencePayload>());
  const subscribers = useRef(new Set<Subscriber>());
  const alive = useRef(false);
  const lifecycle = useRef(0);
  const refreshingRef = useRef(false);
  const listenersReady = useRef(false);
  const [listenerAttempt, setListenerAttempt] = useState(0);
  const mergeChats = useCallback((incoming: ConversationChat[]) => {
    setChats((current) => {
      const next = new Map(current.map((chat) => [chat.id, chat]));
      for (const chat of incoming) {
        if (chat.accountId === accountId && chat.revision >= (next.get(chat.id)?.revision ?? -1)) next.set(chat.id, chat);
      }
      return [...next.values()].sort((a, b) => b.lastMessageDate - a.lastMessageDate || a.id.localeCompare(b.id));
    });
  }, [accountId]);
  const mergeOutbox = useCallback((incoming: OutboxItem[]) => {
    const next = outboxRef.current;
    let changed = false;
    for (const item of incoming) {
      if (removedClientIds.current.has(item.clientId)) continue;
      if (item.accountId !== accountId) continue;
      const current = next.get(item.clientId);
      if (!current || item.revision > current.revision) {
        next.set(item.clientId, item);
        changed = true;
      }
    }
    if (changed) {
      outboxRef.current = next;
      setOutbox([...next.values()].filter((item) => item.state !== 'cancelled' && (item.state !== 'sent' || !item.cacheSynced))
        .sort((left, right) => left.sequence - right.sequence));
    }
  }, [accountId]);
  const reportError = useCallback((cause: unknown) => {
    if (!alive.current) return;
    const failure = toApiError(cause);
    if (failure.code === 'unauthorized' || failure.code === 'authentication_required') onUnauthorized(failure);
    else setError(failure);
  }, [onUnauthorized]);
  const refresh = useCallback(async () => {
    if (!alive.current || refreshingRef.current) return;
    if (!listenersReady.current) { setListenerAttempt((value) => value + 1); return; }
    refreshingRef.current = true;
    const generation = lifecycle.current;
    setRefreshing(true);
    setError(null);
    try {
      const [chatResult, updatesResult] = await Promise.allSettled([refreshChats(accountId), initUpdates(accountId)]);
      if (updatesResult.status === 'rejected') throw updatesResult.reason;
      if (chatResult.status === 'rejected') throw chatResult.reason;
      if (alive.current && lifecycle.current === generation) { mergeChats(chatResult.value); setLoaded(true); }
    } catch (cause) { if (lifecycle.current === generation) reportError(cause); }
    finally {
      if (lifecycle.current === generation) {
        refreshingRef.current = false;
        if (alive.current) setRefreshing(false);
      }
    }
  }, [accountId, mergeChats, reportError]);
  const subscribe = useCallback((subscriber: Subscriber) => {
    subscribers.current.add(subscriber);
    return () => { subscribers.current.delete(subscriber); };
  }, []);
  const invalidate = useCallback((chatId: string) => {
    const event: ConversationEvent = { accountId, revision: 0, change: { kind: 'resync', chatId } };
    for (const subscriber of subscribers.current) subscriber(event);
  }, [accountId]);
  const retryOutboxItem = useCallback(async (clientId: string) => {
    const item = await retryOutboxCommand(accountId, clientId);
    mergeOutbox([item]);
    return item;
  }, [accountId, mergeOutbox]);
  const cancelOutboxItem = useCallback(async (clientId: string) => {
    const item = await cancelOutboxCommand(accountId, clientId);
    mergeOutbox([item]);
    return item;
  }, [accountId, mergeOutbox]);

  useEffect(() => {
    let disposed = false;
    alive.current = true;
    lifecycle.current++;
    refreshingRef.current = false;
    setRefreshing(false);
    setPresence(new Map());
    setConnection('connecting');
    outboxRef.current = new Map();
    setOutbox([]);
    const stops: UnlistenFn[] = [];
    const timers = new Map<string, ReturnType<typeof setTimeout>>();
    const typing = new Map<number, Map<number, PresencePayload>>();
    const statuses = new Map<number, PresencePayload>();
    const publishPresence = () => {
      if (disposed) return;
      const next = new Map(statuses);
      for (const [chatId, users] of typing) for (const payload of users.values()) next.set(chatId, payload);
      setPresence(next);
    };
    const schedule = (key: string, until: number, expire: () => void) => {
      clearTimeout(timers.get(key));
      const tick = () => {
        if (disposed) return;
        const remaining = until - Date.now();
        if (remaining <= 0) { timers.delete(key); expire(); publishPresence(); }
        else timers.set(key, setTimeout(tick, Math.min(remaining, 2_147_483_647)));
      };
      tick();
    };
    const receivePresence = (payload: PresencePayload) => {
      if (disposed || payload.account_id !== accountId || !Number.isSafeInteger(payload.chat_id) || !Number.isSafeInteger(payload.user_id)) return;
      const key = `${payload.chat_id}:${payload.user_id}`;
      if (payload.action === 'typing') {
        const users = typing.get(payload.chat_id) ?? new Map<number, PresencePayload>();
        typing.set(payload.chat_id, users);
        users.delete(payload.user_id);
        users.set(payload.user_id, payload);
        schedule(key, Date.now() + 5000, () => { users.delete(payload.user_id); if (!users.size) typing.delete(payload.chat_id); });
      } else {
        clearTimeout(timers.get(`online:${payload.chat_id}`));
        if (payload.action === 'offline') {
          for (const user of typing.get(payload.chat_id)?.keys() ?? []) { clearTimeout(timers.get(`${payload.chat_id}:${user}`)); timers.delete(`${payload.chat_id}:${user}`); }
          typing.delete(payload.chat_id);
          statuses.set(payload.chat_id, payload);
        } else if (payload.until == null) statuses.set(payload.chat_id, payload);
        else if (Number.isFinite(payload.until) && payload.until * 1000 > Date.now()) {
          statuses.set(payload.chat_id, payload);
          schedule(`online:${payload.chat_id}`, payload.until * 1000, () => { statuses.delete(payload.chat_id); });
        } else statuses.delete(payload.chat_id);
      }
      publishPresence();
    };
    const install = async () => {
      try {
        const conversationStop = await listen<ConversationEvent>('telegram://conversation', ({ payload }) => {
          if (disposed || payload.accountId !== accountId) return;
          const change = payload.change;
          if (change.kind === 'local_data_cleared') {
            if (payload.revision <= localDataBoundary.revision) return;
            localDataBoundary.revision = payload.revision;
            localDataBoundary.generation++;
            for (const id of change.removedClientIds) {
              removedClientIds.current.add(id);
              outboxRef.current.delete(id);
            }
            setOutbox([...outboxRef.current.values()].filter((item) => item.state !== 'cancelled' && (item.state !== 'sent' || !item.cacheSynced))
              .sort((left, right) => left.sequence - right.sequence));
          } else if (payload.revision <= localDataBoundary.revision && change.kind !== 'connection' && change.kind !== 'chats') return;
          if (change.kind === 'chats') mergeChats(change.chats);
          else if (change.kind === 'outbox') mergeOutbox(change.items);
          else if (change.kind === 'messages' || change.kind === 'read' || change.kind === 'deleted') {
            if (change.chat) mergeChats([change.chat]);
          } else if (change.kind === 'connection') {
            setConnection(change.state);
            if (change.state !== 'online') {
              for (const timer of timers.values()) clearTimeout(timer);
              timers.clear();
              typing.clear();
              statuses.clear();
              publishPresence();
            }
            if (change.state === 'authentication_required') {
              onUnauthorized({ code: 'unauthorized', message: 'Your Telegram session has expired. Please sign in again.' });
            } else if (change.state === 'error') setError({ code: 'telegram_error', message: change.detail ?? 'Could not connect to Telegram. Try refreshing.' });
            else setError(null);
          }
          for (const subscriber of subscribers.current) subscriber(payload);
        });
        if (disposed) { conversationStop(); return; }
        stops.push(conversationStop);
        // Subscribe before taking local snapshots: an existing native worker can
        // finish a send during a React remount. Row revisions close the read race.
        void getChats(accountId).then((result) => {
          if (!disposed) { mergeChats(result); setLoaded(true); }
        }).catch((cause) => { if (!disposed) reportError(cause); });
        void listOutbox(accountId).then((items) => {
          if (!disposed) mergeOutbox(items);
        }).catch((cause) => { if (!disposed) reportError(cause); });
        const presenceStop = await listen<PresencePayload>('telegram://presence', ({ payload }) => receivePresence(payload));
        if (disposed) { presenceStop(); return; }
        stops.push(presenceStop);
        listenersReady.current = true;
        await initUpdates(accountId);
      } catch (cause) {
        if (!disposed) {
          listenersReady.current = false;
          for (const stop of stops.splice(0)) stop();
          for (const timer of timers.values()) clearTimeout(timer);
          timers.clear();
          typing.clear();
          statuses.clear();
          publishPresence();
          setConnection('error');
          reportError(cause);
        }
      }
    };
    void install();
    return () => {
      disposed = true;
      alive.current = false;
      listenersReady.current = false;
      for (const stop of stops) stop();
      for (const timer of timers.values()) clearTimeout(timer);
    };
  }, [accountId, mergeChats, mergeOutbox, onUnauthorized, reportError, listenerAttempt]);

  const value = useMemo(() => ({ accountId, chats, mergeChats, outbox, localDataBoundary, mergeOutbox, retryOutboxItem, cancelOutboxItem, connection, error, loaded, refreshing, presence, refresh, subscribe, invalidate, reportError }),
    [accountId, chats, mergeChats, outbox, localDataBoundary, mergeOutbox, retryOutboxItem, cancelOutboxItem, connection, error, loaded, refreshing, presence, refresh, subscribe, invalidate, reportError]);
  return <WorkspaceContext.Provider value={value}>{children}</WorkspaceContext.Provider>;
}

export function useConversations() {
  const context = useContext(WorkspaceContext);
  if (!context) throw new Error('Conversation workspace is not mounted.');
  return context;
}
