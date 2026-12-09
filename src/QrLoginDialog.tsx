import { t } from './i18n';
import { useEffect, useRef, useState } from 'react';
import type { FormEvent } from 'react';
import type { QrLoginInfo } from './api';

interface QrLoginDialogProps {
  qr: QrLoginInfo;
  status: 'waiting' | 'password' | 'error';
  error: string | null;
  busy: boolean;
  onPassword: (password: string) => Promise<void>;
  onRetry: () => void;
  onCancel: () => void;
}

export function QrLoginDialog({ qr, status, error, busy, onPassword, onRetry, onCancel }: QrLoginDialogProps) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [password, setPassword] = useState('');
  const image = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(qr.svg)}`;

  useEffect(() => {
    const element = dialog.current;
    element?.showModal();
    return () => element?.close();
  }, []);

  function submit(event: FormEvent) {
    event.preventDefault();
    if (busy || !password) return;
    void onPassword(password).then(() => setPassword(''));
  }

  return (
    <dialog ref={dialog} className="qr-dialog" aria-labelledby="qr-heading"
      onCancel={(event) => { event.preventDefault(); if (!busy) onCancel(); }}>
      <div className="security-header">
        <h2 id="qr-heading">{t("Sign in with QR code")}</h2>
        <button className="secondary-button" type="button" disabled={busy} onClick={onCancel}>{t("Cancel")}</button>
      </div>
      {status === 'error' ? (
        <div role="alert" className="qr-error">
          <p>{t(error ?? 'The QR login could not be completed.')}</p>
          <div className="security-actions">
            <button className="primary-button" type="button" disabled={busy} onClick={onRetry}>{t("Try again")}</button>
          </div>
        </div>
      ) : (
        <>
          <p className="supporting-copy">{t("Open Telegram on your phone, go to")} <strong>{t("Settings → Devices → Link Desktop Device")}</strong>{t(", and scan this code.")}</p>
          <img className="qr-image" src={image} alt={t("QR code linking this device to your Telegram account")} width={320} height={320} />
          <p className="field-hint">{t("The code refreshes automatically. Keep this window open until Telegram confirms the login.")}</p>
          {status === 'password' && (
            <form className="security-form" onSubmit={submit}>
              <p className="field-hint">{t("This account has two-step verification. Enter the cloud password to finish signing in.")}</p>
              <div className="field">
                <label htmlFor="qr-password">{t("Two-step verification password")}</label>
                <input dir="auto" id="qr-password" type="password" autoComplete="current-password" value={password}
                  onChange={(event) => setPassword(event.target.value)} required disabled={busy} autoFocus />
              </div>
              {error && <p className="error-notice" role="alert">{t(error)}</p>}
              <div className="security-actions"><button className="primary-button" type="submit" disabled={busy || !password}>{busy ? t('Signing in…') : t('Finish sign-in')}</button></div>
            </form>
          )}
          {status === 'waiting' && error && <p className="error-notice" role="alert">{t(error)}</p>}
        </>
      )}
    </dialog>
  );
}
