import { t, plural } from './i18n';
import { useState } from 'react';
import type { FormEvent } from 'react';
import { desktopAvailable } from './api';
import type { ApiError, LoginRequest, LoginStatus } from './api';

interface AuthPanelProps {
  phase: Exclude<LoginStatus, 'authenticated'> | 'checking' | 'unavailable';
  busy: boolean;
  error: ApiError | null;
  onLogin: (request: LoginRequest) => Promise<void>;
  onSwitchPhone: () => void;
  onQrLogin?: () => void;
}

export function ErrorNotice({ error, id }: { error: ApiError; id?: string }) {
  return (
    <div className="error-notice" role="alert" id={id}>
      <p>{t(error.message)}</p>
      {error.retryAfterSeconds !== undefined && (
        <p>{plural('Wait {count} second before trying again.', 'Wait {count} seconds before trying again.', error.retryAfterSeconds)}</p>
      )}
    </div>
  );
}

export function AuthPanel({ phase, busy, error, onLogin, onSwitchPhone, onQrLogin }: AuthPanelProps) {
  const [phone, setPhone] = useState('');
  const [code, setCode] = useState('');
  const [password, setPassword] = useState('');
  const disabled = busy || !desktopAvailable;

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (disabled) return;
    if (phase === 'phone') {
      void onLogin({ action: 'phone', phone: phone.trim() });
    } else if (phase === 'code') {
      void onLogin({ action: 'code', code: code.trim() });
      setCode('');
    } else if (phase === 'password') {
      void onLogin({ action: 'password', password });
      setPassword('');
    }
  }

  function changePhone() {
    setCode('');
    setPassword('');
    onSwitchPhone();
  }

  const heading = phase === 'code' ? t('Enter your sign-in code')
    : phase === 'password' ? t('Enter your password')
    : phase === 'checking' ? t('Connecting to Telegram')
    : phase === 'unavailable' ? t('Connection needs attention')
    : t('Sign in to Telegram');

  return (
    <main className="auth-stage">
      <section className="auth-panel" aria-labelledby="auth-heading" aria-busy={busy}>
        <h1 id="auth-heading">{t(heading)}</h1>
        {phase === 'phone' && <p className="supporting-copy">{t("Use the phone number linked to your Telegram account.")}</p>}
        {phase === 'code' && <p className="supporting-copy">{t("Enter the code Telegram sent you. Check your Telegram app or SMS.")}</p>}
        {phase === 'password' && <p className="supporting-copy">{t("Your account has two-step verification enabled. Enter your Telegram password to continue.")}</p>}
        {phase === 'checking' && <p className="supporting-copy" role="status">{t("Checking your saved session…")}</p>}
        {phase === 'unavailable' && <p className="supporting-copy">{t("Resolve the issue below, then check your sign-in status again.")}</p>}

        {!desktopAvailable && (
          <div className="desktop-notice" role="status">
            <strong>{t("Launch the desktop app to sign in")}</strong>
            <p>{t("This browser preview cannot connect to Telegram. Open RustGram as a desktop app; sign-in and messaging are disabled here.")}</p>
          </div>
        )}

        {error && <ErrorNotice error={error} id="auth-error" />}

        {phase === 'unavailable' ? (
          <button className="primary-button full-width" type="button" disabled={disabled} onClick={() => void onLogin({ action: 'status' })}>
            {t("Check sign-in status")}
          </button>
        ) : phase !== 'checking' && (
          <form key={phase} onSubmit={submit} aria-describedby={error ? 'auth-error' : undefined}>
            {phase === 'phone' && (
              <div className="field">
                <label htmlFor="phone">{t("Phone number")}</label>
                <input dir="auto" id="phone" name="phone" type="tel" autoComplete="tel" inputMode="tel" autoFocus={desktopAvailable}
                  value={phone} onChange={(event) => setPhone(event.target.value)} disabled={disabled} required
                  pattern="\+[1-9][0-9]{1,14}" maxLength={16} aria-describedby="phone-hint" />
                <p className="field-hint" id="phone-hint">{t("Use + and the country code, without spaces.")}</p>
              </div>
            )}
            {phase === 'code' && (
              <div className="field">
                <label htmlFor="code">{t("Sign-in code")}</label>
                <input dir="auto" id="code" name="code" type="text" autoComplete="one-time-code" inputMode="numeric" autoFocus
                  value={code} onChange={(event) => setCode(event.target.value)} disabled={disabled} required
                  pattern="[0-9]{4,8}" minLength={4} maxLength={8} spellCheck={false} />
              </div>
            )}
            {phase === 'password' && (
              <div className="field">
                <label htmlFor="password">{t("Two-step verification password")}</label>
                <input dir="auto" id="password" name="password" type="password" autoComplete="current-password" autoFocus
                  value={password} onChange={(event) => setPassword(event.target.value)} disabled={disabled} required />
              </div>
            )}
            <button className="primary-button full-width" type="submit" disabled={disabled}>
              {busy ? t('Connecting…') : phase === 'phone' ? t('Send sign-in code') : t('Sign in')}
            </button>
            {(phase === 'code' || phase === 'password') && (
              <button className="text-button full-width" type="button" disabled={disabled} onClick={changePhone}>{t("Use a different phone number")}</button>
            )}
            {busy && <p className="request-status" role="status">{t("Waiting for Telegram…")}</p>}
          </form>
        )}
        {phase === 'phone' && onQrLogin && (
          <button className="secondary-button full-width qr-login-button" type="button" disabled={disabled} onClick={onQrLogin}>
            {t("Sign in with QR code")}
          </button>
        )}
        <p className="privacy-note">{t("Your session stays on this device. Sign-in codes and passwords are not saved by RustGram.")}</p>
      </section>
    </main>
  );
}
