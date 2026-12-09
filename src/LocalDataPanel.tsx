import { t, plural } from './i18n';
import { useEffect, useRef, useState } from 'react';
import { clearCachedHistory, getLocalDataSettings, setLocalDataRetention, toApiError } from './api';
import type { ApiError, LocalDataSettings, RetentionPolicy } from './api';
import { ErrorNotice } from './AuthPanel';

const policies: { value: RetentionPolicy; label: string }[] = [
  { value: 'keep_all', label: 'Keep all' },
  { value: 'days_30', label: '30 days' },
  { value: 'days_90', label: '90 days' },
  { value: 'days_365', label: '365 days' },
];

export function LocalDataPanel({ accountId, onClose }: { accountId: string; onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const cancelButton = useRef<HTMLButtonElement>(null);
  const saveButton = useRef<HTMLButtonElement>(null);
  const clearButton = useRef<HTMLButtonElement>(null);
  const retentionSelect = useRef<HTMLSelectElement>(null);
  const alive = useRef(false);
  const [settings, setSettings] = useState<LocalDataSettings | null>(null);
  const [selection, setSelection] = useState<RetentionPolicy>('keep_all');
  const [busy, setBusy] = useState(true);
  const previousConfirmation = useRef<'retention' | 'clear' | null>(null);
  const [error, setError] = useState<ApiError | null>(null);
  const [notice, setNotice] = useState<string | (() => string)>('');
  const [confirmation, setConfirmation] = useState<'retention' | 'clear' | null>(null);

  async function load() {
    setBusy(true);
    setError(null);
    try {
      const result = await getLocalDataSettings(accountId);
      if (alive.current) { setSettings(result); setSelection(result.retention); }
    } catch (cause) { if (alive.current) setError(toApiError(cause)); }
    finally { if (alive.current) setBusy(false); }
  }

  useEffect(() => {
    alive.current = true;
    dialog.current?.showModal();
    void load();
    return () => { alive.current = false; };
  }, [accountId]);
  useEffect(() => {
    if (busy) return;
    if (confirmation) cancelButton.current?.focus();
    else if (previousConfirmation.current === 'clear') clearButton.current?.focus();
    else if (previousConfirmation.current === 'retention') (saveButton.current?.disabled ? retentionSelect.current : saveButton.current)?.focus();
    previousConfirmation.current = confirmation;
  }, [confirmation, busy]);

  function cancelConfirmation() {
    setConfirmation(null);
  }

  async function apply(action: 'retention' | 'clear') {
    setBusy(true);
    setError(null);
    setNotice('');
    try {
      if (action === 'retention') {
        const result = await setLocalDataRetention(accountId, selection);
        if (!alive.current) return;
        setSettings(result);
        setSelection(result.retention);
        setNotice(result.retention === 'keep_all' ? 'Keep all saved. Previously removed history is not restored.' : 'Retention saved. Older cached history, completed sends, and unreserved media have been removed.');
      } else {
        const result = await clearCachedHistory(accountId);
        if (!alive.current) return;
        setNotice(() => () => t('Cleared {messages}, {sends}, and unreserved media. Drafts, pending sends, and wallpapers were kept.', { messages: plural('{count} cached message', '{count} cached messages', result.messagesRemoved), sends: plural('{count} completed send', '{count} completed sends', result.outboxItemsRemoved) }));
      }
      setConfirmation(null);
    } catch (cause) {
      if (!alive.current) return;
      setError(toApiError(cause));
      // The command may have committed before a transport failure. Re-read the
      // persisted preference; never claim cleanup succeeded from the selection.
      try {
        const result = await getLocalDataSettings(accountId);
        if (alive.current) setSettings(result);
      } catch { /* Keep the last confirmed preference and the original error. */ }
    } finally { if (alive.current) setBusy(false); }
  }

  return (
    <dialog ref={dialog} className="local-data-dialog" aria-labelledby="local-data-title" onCancel={(event) => {
      event.preventDefault();
      if (busy && settings) return;
      if (confirmation) cancelConfirmation(); else onClose();
    }}>
      <div className="local-data-header"><h2 id="local-data-title">{t("Local data")}</h2><button autoFocus className="secondary-button" type="button" disabled={busy && settings !== null} onClick={onClose}>{t("Close")}</button></div>
      {!settings && <p className="request-status" role="status">{busy ? t("Loading local data settings…") : t("Settings could not be loaded. Try again.")}</p>}
      {settings && <>
        <section aria-labelledby="protection-title"><h3 id="protection-title">{t("Protection on this Windows device")}</h3><p>{t("The local database, including saved messages, outgoing queue and Telegram session, is encrypted with SQLCipher. Its key is protected by Windows DPAPI for your Windows user.")}</p><p className="field-hint">{t("This does not protect against software running as you while RustGram is unlocked, administrators or memory access. Losing your Windows profile can make this data unrecoverable; there is no portable key recovery.")}</p></section>
        <section aria-labelledby="retention-title"><h3 id="retention-title">{t("Cached history retention")}</h3><p>{t("Applies to this account on this device only. Telegram messages on the server are not deleted.")}</p>
          <div className="field"><label htmlFor="local-retention">{t("Keep cached history for")}</label><select ref={retentionSelect} id="local-retention" value={selection} disabled={busy || confirmation !== null} onChange={(event) => { setSelection(event.target.value as RetentionPolicy); setNotice(''); }}>
            {policies.map((policy) => <option key={policy.value} value={policy.value}>{t(policy.label)}</option>)}
          </select><p className="field-hint">{t('Saved setting: {policy}. Pending, sending, uncertain and retryable failed sends are always kept.', { policy: t(policies.find((policy) => policy.value === settings.retention)!.label) })}</p></div>
          <button ref={saveButton} className="primary-button" type="button" disabled={busy || confirmation !== null || selection === settings.retention} onClick={() => { setError(null); setNotice(''); if (selection === 'keep_all') void apply('retention'); else setConfirmation('retention'); }}>{t("Save retention")}</button>
        </section>
        <section aria-labelledby="clear-title"><h3 id="clear-title">{t("Clear cached history and completed sends")}</h3><p>{t("Also clears unreserved encrypted media on this device. Keeps drafts, pending sends and their attachments, wallpapers, chat summaries, your Telegram session, account, categories and settings. This is not a logout or a device wipe. Exported downloads and backups are not cleared; secure erasure of old disk blocks is not guaranteed.")}</p><div className="local-data-actions"><button ref={clearButton} className="secondary-button" type="button" disabled={busy || confirmation !== null} onClick={() => { setError(null); setNotice(''); setConfirmation('clear'); }}>{t("Clear cached history and completed sends…")}</button></div></section>
      </>}
      {confirmation && <section className="local-data-confirm" aria-labelledby="local-confirm-title"><h3 id="local-confirm-title">{confirmation === 'clear' ? t("Clear local cached history?") : t('Apply {policy} retention?', { policy: t(policies.find((policy) => policy.value === selection)!.label) })}</h3><p>{confirmation === 'clear' ? t("All cached message bodies and completed sends will be removed from this account on this device.") : t("Cached message bodies and completed sends older than this period will be removed now and on future cleanup.")} {t('Drafts and unresolved sends are kept. Telegram server messages are unchanged. This local removal cannot be undone.')}</p><div className="local-data-actions"><button ref={cancelButton} className="secondary-button" type="button" disabled={busy} onClick={cancelConfirmation}>{t("Cancel")}</button><button className="primary-button" type="button" disabled={busy} onClick={() => void apply(confirmation)}>{busy ? t("Applying…") : confirmation === 'clear' ? t("Confirm clear") : t("Confirm retention")}</button></div></section>}
      {error && <ErrorNotice error={error} />}
      {error && <p className="request-status">{t('The operation could not be confirmed. No successful cleanup is being reported.')} {settings ? t("The saved setting above is the last confirmed value; you can retry.") : ''}</p>}
      {!settings && !busy && <div className="local-data-actions"><button className="secondary-button" type="button" onClick={() => void load()}>{t("Retry loading settings")}</button></div>}
      {notice && <p className="success-notice" role="status">{typeof notice === 'function' ? notice() : t(notice)}</p>}
      {busy && settings && <p className="request-status" role="status">{t("Applying local data change…")}</p>}
    </dialog>
  );
}
