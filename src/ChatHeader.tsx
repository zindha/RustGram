import { useState } from 'react';
import { t, useLocale } from './i18n';
import type { ConversationChat } from './api';
import { usePresence } from './hooks/usePresence';
import { startCall } from './callsApi';
import { toApiError } from './api';

export function ChatHeader({ chat }: { chat: ConversationChat }) {
  useLocale();
  const numericId = /^-?\d+$/.test(chat.id) ? Number(chat.id) : NaN;
  const presence = usePresence(chat.accountId, Number.isSafeInteger(numericId) ? numericId : null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const canCall = chat.chatType === 'private' && Number.isSafeInteger(numericId) && numericId > 0;
  const call = async (video: boolean) => {
    if (busy) return;
    setBusy(true); setError('');
    try { await startCall(chat.accountId, numericId, video); }
    catch (cause) { setError(toApiError(cause).message); }
    finally { setBusy(false); }
  };
  return (
    <header className="message-heading">
      <div className="message-heading-main">
        <h2 id="message-heading" dir="auto">{chat.title}</h2>
        <p role="status">{presence?.action === 'typing' ? t("typing…") : presence?.action === 'online' ? t("online") : presence?.action === 'offline' ? t("offline") : t("Messages · oldest first")}</p>
      </div>
      {canCall && <div className="message-heading-actions">
        <button type="button" className="secondary-button" disabled={busy} onClick={() => void call(false)}>{t('Voice call')}</button>
        <button type="button" className="secondary-button" disabled={busy} onClick={() => void call(true)}>{t('Video call')}</button>
      </div>}
      {error && <p className="call-header-error" role="alert">{t(error)}</p>}
    </header>
  );
}
