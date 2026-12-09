import { t, plural, formatNumber } from './i18n';
import { useEffect, useRef, useState } from 'react';
import type { RefObject } from 'react';
import { listen } from '@tauri-apps/api/event';
import type { UnlistenFn } from '@tauri-apps/api/event';
import { ErrorNotice } from './AuthPanel';
import { cancelDownload, listDownloads, pauseDownload, retryDownload, toApiError } from './api';
import type { ApiError, ConversationChat, DownloadItem } from './api';

const statusLabels: Record<DownloadItem['state'], string> = {
  queued: 'Queued',
  downloading: 'Downloading',
  paused: 'Paused',
  completed: 'Completed',
  failed: 'Failed',
  cancelled: 'Cancelled',
};

function formatBytes(bytes: number): string {
  if (bytes < 1024) return t('{size} B', { size: formatNumber(bytes) });
  const units = ['KB', 'MB', 'GB', 'TB'];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) { value /= 1024; unit++; }
  return t('{size} {unit}', { size: formatNumber(value, { maximumFractionDigits: 1 }), unit: t(units[unit]) });
}

export function DownloadsPanel({ accountId, chats, returnFocus, onClose }: {
  accountId: string;
  chats: ConversationChat[];
  returnFocus: RefObject<HTMLButtonElement | null>;
  onClose: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const alive = useRef(false);
  const pending = useRef(new Set<string>());
  const eventVersions = useRef(new Map<string, number>());
  const [items, setItems] = useState<DownloadItem[]>([]);
  const [loading, setLoading] = useState(true);
  const [busyIds, setBusyIds] = useState<ReadonlySet<string>>(() => new Set());
  const [error, setError] = useState<ApiError | null>(null);
  const [subscriptionError, setSubscriptionError] = useState<ApiError | null>(null);
  const [reload, setReload] = useState(0);

  useEffect(() => {
    alive.current = true;
    const element = dialog.current;
    const previousFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    element?.showModal();
    return () => {
      alive.current = false;
      element?.close();
      (previousFocus?.isConnected && previousFocus !== document.body ? previousFocus : returnFocus.current)?.focus();
    };
  }, [returnFocus]);

  useEffect(() => {
    let active = true;
    let stop: UnlistenFn | undefined;
    setLoading(true);
    setError(null);
    setSubscriptionError(null);
    async function load() {
      try {
        const unlisten = await listen<DownloadItem>('telegram://download', ({ payload }) => {
          if (!active || payload.accountId !== accountId) return;
          eventVersions.current.set(payload.id, (eventVersions.current.get(payload.id) ?? 0) + 1);
          setItems((current) => {
            const index = current.findIndex((item) => item.id === payload.id);
            if (index === -1) return [payload, ...current];
            if ((current[index].revision ?? 0) > (payload.revision ?? 0) || current[index].updatedAt > payload.updatedAt) return current;
            const next = current.slice();
            next[index] = payload;
            return next;
          });
        });
        if (!active) { unlisten(); return; }
        stop = unlisten;
      } catch (cause) {
        if (active) setSubscriptionError(toApiError(cause));
      }
      try {
        const versionsAtRequest = new Map(eventVersions.current);
        const snapshot = await listDownloads(accountId);
        if (active) setItems((current) => {
          // Events received during the snapshot request take precedence, even
          // when multiple changes have the same backend timestamp.
          const merged = new Map(snapshot.filter((item) => item.accountId === accountId).map((item) => [item.id, item]));
          for (const item of current) {
            const saved = merged.get(item.id);
            const receivedDuringRequest = eventVersions.current.get(item.id) !== versionsAtRequest.get(item.id);
            if (!saved || receivedDuringRequest || item.updatedAt > saved.updatedAt) merged.set(item.id, item);
          }
          return [...merged.values()];
        });
      } catch (cause) {
        if (active) setError(toApiError(cause));
      } finally {
        if (active) setLoading(false);
      }
    }
    void load();
    return () => { active = false; stop?.(); };
  }, [accountId, reload]);

  async function update(item: DownloadItem, action: 'cancel' | 'retry' | 'pause') {
    if (pending.current.has(item.id)) return;
    pending.current.add(item.id);
    setBusyIds(new Set(pending.current));
    setError(null);
    const version = eventVersions.current.get(item.id) ?? 0;
    try {
      const result = await (action === 'cancel' ? cancelDownload(accountId, item.id) : action === 'pause' ? pauseDownload(accountId, item.id) : retryDownload(accountId, item.id));
      if (alive.current && version === (eventVersions.current.get(item.id) ?? 0)) {
        setItems((current) => current.map((entry) => entry.id === result.id ? result : entry));
      }
    } catch (cause) {
      if (alive.current) setError(toApiError(cause));
    } finally {
      pending.current.delete(item.id);
      if (alive.current) setBusyIds(new Set(pending.current));
    }
  }

  const sorted = [...items].sort((left, right) => right.createdAt - left.createdAt || left.id.localeCompare(right.id));
  const activeCount = items.filter((item) => item.state === 'queued' || item.state === 'downloading').length;

  return <dialog ref={dialog} className="downloads-dialog" aria-labelledby="downloads-title" aria-describedby="downloads-description"
    onCancel={(event) => { event.preventDefault(); onClose(); }}>
    <div className="downloads-header"><h2 id="downloads-title">{t("Downloads")}</h2><button className="secondary-button" type="button" autoFocus onClick={onClose}>{t("Close")}</button></div>
    <p id="downloads-description" className="downloads-description">{t("Documents saved with their original names. Pause retains partial bytes while RustGram is open; Resume continues from that offset. After restart, interrupted records can be retried safely from the beginning.")}</p>
    <div className="downloads-toolbar"><p role="status" aria-live="polite">{loading ? t("Loading downloads…") : t('{active} · {total}', { active: plural('{count} active download', '{count} active downloads', activeCount), total: plural('{count} download in total', '{count} downloads in total', items.length) })}</p><button className="secondary-button" type="button" disabled={loading} onClick={() => setReload((value) => value + 1)}>{t("Refresh")}</button></div>
    {error && <ErrorNotice error={error} />}
    {subscriptionError && <><p className="download-error" dir="auto" role="alert">{t("Live progress is unavailable. Refresh to reconnect and get the latest download status.")}</p><ErrorNotice error={subscriptionError} id="download-subscription-error" /></>}
    {!loading && !error && items.length === 0 && <p className="list-status">{t("No downloads yet. In a message’s actions, choose “Save with original name” to start one.")}</p>}
    <ol className="download-list" aria-label={t("Document downloads")} aria-busy={loading}>
      {sorted.map((item) => {
        const active = item.state === 'queued' || item.state === 'downloading';
        const knownTotal = item.total > 0;
        const bytes = `${formatBytes(item.transferred)} / ${knownTotal ? formatBytes(item.total) : t('size unknown')}`;
        const percentage = knownTotal ? Math.min(100, Math.floor(item.transferred / item.total * 100)) : null;
        return <li key={item.id} className="download-row">
          <div className="download-heading"><h3><bdi>{item.fileName}</bdi></h3><span className={`download-status ${item.state}`} role="status" aria-live="polite">{t(statusLabels[item.state])}</span></div>
          <p className="download-meta"><bdi>{chats.find((chat) => chat.id === item.chatId)?.title ?? t('Chat {id}', { id: item.chatId })}</bdi> · {t('Message {id}', { id: formatNumber(item.messageId, { useGrouping: false }) })}</p>
          {(active || item.transferred > 0 || item.state === 'completed') && <>
            <progress className="download-progress" max={knownTotal ? item.total : 1} value={knownTotal ? Math.min(item.transferred, item.total) : active ? undefined : item.state === 'completed' ? 1 : 0}
              aria-label={t("Download progress for {name}", { name: `⁨${item.fileName}⁩` })} aria-valuetext={`${t(statusLabels[item.state])}: ${bytes}`} />
            <p className="download-bytes" aria-live="polite" aria-atomic="true">{bytes}{percentage !== null ? ` · ${formatNumber(percentage / 100, { style: 'percent' })}` : ''}</p>
          </>}
          <p className="download-destination"><strong>{t("Destination:")}</strong> <bdi>{item.destination}</bdi></p>
          {item.error && <p className="download-error" dir="auto" role="alert">{t(item.error)}</p>}
          {(item.canCancel || item.canRetry) && <div className="download-actions" aria-label={t("Actions for {name}", { name: `⁨${item.fileName}⁩` })}>
            {active && <button className="secondary-button" type="button" disabled={busyIds.has(item.id)} aria-label={t("Pause download of {name}", { name: `⁨${item.fileName}⁩` })} onClick={() => void update(item, 'pause')}>{t("Pause")}</button>}
            {item.canCancel && <button className="secondary-button" type="button" disabled={busyIds.has(item.id)} aria-label={t("Cancel download of {name}", { name: `⁨${item.fileName}⁩` })} onClick={() => void update(item, 'cancel')}>{busyIds.has(item.id) ? t("Updating…") : t("Cancel")}</button>}
            {(item.state === 'failed' || item.state === 'cancelled' || item.state === 'paused') && item.canRetry && <button className="secondary-button" type="button" disabled={busyIds.has(item.id)} aria-label={t(item.state === "paused" ? "Resume download of {name}" : "Retry download of {name}", { name: `⁨${item.fileName}⁩` })} onClick={() => void update(item, 'retry')}>{busyIds.has(item.id) ? t("Updating…") : item.state === 'paused' ? t("Resume") : t("Retry")}</button>}
          </div>}
        </li>;
      })}
    </ol>
  </dialog>;
}
