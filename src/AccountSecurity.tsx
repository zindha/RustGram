import { t, plural, formatDateTime } from './i18n';
import { useEffect, useRef, useState } from 'react';
import type { FormEvent } from 'react';
import {
  changeTwoFactor, confirmTwoFactorEmail, disableTwoFactor, enableTwoFactor,
  getTwoFactorStatus, listActiveSessions, terminateActiveSession, terminateOtherSessions, toApiError,
} from './api';
import type { ActiveSessionsInfo, ApiError, TwoFactorStatus } from './api';
import { ErrorNotice } from './AuthPanel';

type Mode = 'none' | 'enable' | 'change' | 'disable' | 'email';
type Confirmation = { kind: 'session'; id: string; label: string } | { kind: 'all' } | null;

function when(seconds: number) {
  if (!seconds) return t('Unknown');
  return formatDateTime(new Date(seconds * 1000));
}

export function AccountSecurity({ accountId, onClose }: { accountId: string; onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const confirmationCancel = useRef<HTMLButtonElement>(null);
  const confirmationOpener = useRef<HTMLButtonElement | null>(null);
  const alive = useRef(false);
  const [status, setStatus] = useState<TwoFactorStatus | null>(null);
  const [sessions, setSessions] = useState<ActiveSessionsInfo | null>(null);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<ApiError | null>(null);
  const [notice, setNotice] = useState('');
  const [mode, setMode] = useState<Mode>('none');
  const [confirmation, setConfirmation] = useState<Confirmation>(null);
  const [password, setPassword] = useState('');
  const [currentPassword, setCurrentPassword] = useState('');
  const [newPassword, setNewPassword] = useState('');
  const [hint, setHint] = useState('');
  const [email, setEmail] = useState('');
  const [code, setCode] = useState('');

  async function load() {
    setLoading(true);
    setError(null);
    const [statusResult, sessionResult] = await Promise.allSettled([
      getTwoFactorStatus(accountId), listActiveSessions(accountId),
    ]);
    if (!alive.current) return;
    if (statusResult.status === 'fulfilled') setStatus(statusResult.value);
    if (sessionResult.status === 'fulfilled') setSessions(sessionResult.value);
    const failure = statusResult.status === 'rejected' ? statusResult.reason
      : sessionResult.status === 'rejected' ? sessionResult.reason : null;
    if (failure) setError(toApiError(failure));
    setLoading(false);
  }

  async function reloadSessions() {
    try {
      const result = await listActiveSessions(accountId);
      if (alive.current) setSessions(result);
    } catch (cause) {
      if (alive.current) setError(toApiError(cause));
    }
  }

  useEffect(() => {
    alive.current = true;
    const element = dialog.current;
    const opener = document.activeElement;
    element?.showModal();
    void load();
    return () => {
      alive.current = false;
      element?.close();
      if (opener instanceof HTMLElement) opener.focus();
    };
  }, [accountId]);

  useEffect(() => {
    if (!confirmation || busy) return;
    confirmationCancel.current?.focus();
    return () => confirmationOpener.current?.focus();
  }, [confirmation, busy]);

  async function run(action: () => Promise<TwoFactorStatus>, message: string) {
    if (busy) return;
    setBusy(true);
    setError(null);
    setNotice('');
    try {
      const result = await action();
      if (!alive.current) return;
      setStatus(result);
      setMode('none');
      setPassword('');
      setCurrentPassword('');
      setNewPassword('');
      setHint('');
      setEmail('');
      setCode('');
      setNotice(message);
    } catch (cause) {
      if (!alive.current) return;
      const failure = toApiError(cause);
      setError(failure);
      if (failure.code === 'email_unconfirmed') {
        setMode('email');
        setPassword('');
        setNotice(t('Confirm the recovery email to complete two-step verification.'));
        try {
          const latest = await getTwoFactorStatus(accountId);
          if (alive.current) setStatus(latest);
        } catch { /* Keep the original actionable error. */ }
      }
    } finally {
      if (alive.current) setBusy(false);
    }
  }

  function leaveForm() {
    if (busy) return;
    setMode('none');
    setPassword('');
    setCurrentPassword('');
    setNewPassword('');
    setHint('');
    setCode('');
  }

  function enable(event: FormEvent) {
    event.preventDefault();
    void run(
      () => enableTwoFactor(accountId, {
        password,
        hint: hint.trim() || undefined,
        email: email.trim() || undefined,
      }),
      t('Two-step verification enabled.'),
    );
  }

  function change(event: FormEvent) {
    event.preventDefault();
    void run(
      () => changeTwoFactor(accountId, {
        currentPassword,
        newPassword,
        hint: hint.trim() || undefined,
      }),
      t('Two-step verification password changed.'),
    );
  }

  function disable(event: FormEvent) {
    event.preventDefault();
    void run(
      () => disableTwoFactor(accountId, { password }),
      t('Two-step verification disabled.'),
    );
  }

  function confirmEmail(event: FormEvent) {
    event.preventDefault();
    void run(
      () => confirmTwoFactorEmail(accountId, { code }),
      t('Recovery email confirmed.'),
    );
  }

  async function terminate(sessionId: string) {
    if (busy) return;
    setBusy(true);
    setError(null);
    setNotice('');
    try {
      await terminateActiveSession(accountId, sessionId);
      if (!alive.current) return;
      setConfirmation(null);
      setNotice(t('Session terminated.'));
      await reloadSessions();
    } catch (cause) {
      if (alive.current) setError(toApiError(cause));
    } finally {
      if (alive.current) setBusy(false);
    }
  }

  async function terminateAll() {
    if (busy) return;
    setBusy(true);
    setError(null);
    setNotice('');
    try {
      await terminateOtherSessions(accountId);
      if (!alive.current) return;
      setConfirmation(null);
      setNotice(t('All other sessions terminated.'));
      await reloadSessions();
    } catch (cause) {
      if (alive.current) setError(toApiError(cause));
    } finally {
      if (alive.current) setBusy(false);
    }
  }

  const close = () => { if (!busy) onClose(); };
  return (
    <dialog ref={dialog} className="security-dialog" aria-labelledby="security-heading"
      onCancel={(event) => { event.preventDefault(); close(); }}>
      <div className="security-header">
        <h2 id="security-heading">{t("Account security")}</h2>
        <button className="secondary-button" type="button" disabled={busy} onClick={close}>{t("Close")}</button>
      </div>
      {loading && <p className="request-status" role="status">{t("Loading account security…")}</p>}
      {error && !confirmation && <ErrorNotice error={error} />}
      {notice && <p className="success-notice" role="status">{t(notice)}</p>}

      <section aria-labelledby="two-step-heading">
        <h3 id="two-step-heading">{t("Two-step verification")}</h3>
        {status && <p className="security-status">
          {status.enabled ? t('Enabled') : t('Not enabled')}
          {status.enabled && status.hint ? ' · ' + t('Hint: {hint}', { hint: '\u2068' + status.hint + '\u2069' }) : ''}
          {status.hasRecovery ? t(' · Recovery email available') : ''}
        </p>}
        {status?.pendingResetDate && <p className="field-hint">{t('Telegram has scheduled a two-step password reset for {date}.', { date: when(status.pendingResetDate) })}</p>}
        {status?.emailUnconfirmedPattern && (
          <div className="security-notice">
            <p>{t('Confirm the code sent to {email}.', { email: '\u2068' + status.emailUnconfirmedPattern + '\u2069' })}</p>
            <button className="secondary-button" type="button" disabled={busy} onClick={() => setMode(mode === 'email' ? 'none' : 'email')}>{t("Confirm recovery email")}</button>
          </div>
        )}
        {status && mode === 'none' && (
          <div className="security-actions">
            {status.enabled ? (
              <>
                <button className="secondary-button" type="button" disabled={busy} onClick={() => setMode('change')}>{t("Change password")}</button>
                <button className="secondary-button" type="button" disabled={busy} onClick={() => setMode('disable')}>{t("Disable")}</button>
              </>
            ) : (
              <button className="primary-button" type="button" disabled={busy} onClick={() => setMode('enable')}>{t("Enable two-step verification")}</button>
            )}
          </div>
        )}

        {mode === 'enable' && (
          <form className="security-form" onSubmit={enable}>
            <p className="field-hint">{t("This cloud password is checked by Telegram and is not stored by RustGram.")}</p>
            <div className="field"><label htmlFor="security-new">{t("New cloud password")}</label><input dir="auto" id="security-new" type="password" autoComplete="new-password" value={password} onChange={(event) => setPassword(event.target.value)} required disabled={busy} /></div>
            <div className="field"><label htmlFor="security-hint">{t("Hint (optional)")}</label><input dir="auto" id="security-hint" type="text" maxLength={255} value={hint} onChange={(event) => setHint(event.target.value)} disabled={busy} /></div>
            <div className="field"><label htmlFor="security-email">{t("Recovery email (optional)")}</label><input dir="auto" id="security-email" type="email" autoComplete="email" value={email} onChange={(event) => setEmail(event.target.value)} disabled={busy} /><p className="field-hint">{t("Telegram may mail a confirmation code.")}</p></div>
            <div className="security-actions"><button className="primary-button" type="submit" disabled={busy}>{busy ? t('Saving…') : t('Enable')}</button><button className="secondary-button" type="button" disabled={busy} onClick={leaveForm}>{t("Cancel")}</button></div>
          </form>
        )}

        {mode === 'change' && (
          <form className="security-form" onSubmit={change}>
            <div className="field"><label htmlFor="security-current">{t("Current cloud password")}</label><input dir="auto" id="security-current" type="password" autoComplete="current-password" value={currentPassword} onChange={(event) => setCurrentPassword(event.target.value)} required disabled={busy} /></div>
            <div className="field"><label htmlFor="security-new">{t("New cloud password")}</label><input dir="auto" id="security-new" type="password" autoComplete="new-password" value={newPassword} onChange={(event) => setNewPassword(event.target.value)} required disabled={busy} /></div>
            <div className="field"><label htmlFor="security-hint">{t("Hint (optional)")}</label><input dir="auto" id="security-hint" type="text" maxLength={255} value={hint} onChange={(event) => setHint(event.target.value)} disabled={busy} /></div>
            <div className="security-actions"><button className="primary-button" type="submit" disabled={busy}>{busy ? t('Saving…') : t('Change password')}</button><button className="secondary-button" type="button" disabled={busy} onClick={leaveForm}>{t("Cancel")}</button></div>
          </form>
        )}

        {mode === 'disable' && (
          <form className="security-form" onSubmit={disable}>
            <div className="field"><label htmlFor="security-current">{t("Current cloud password")}</label><input dir="auto" id="security-current" type="password" autoComplete="current-password" value={password} onChange={(event) => setPassword(event.target.value)} required disabled={busy} /></div>
            <div className="security-actions"><button className="primary-button" type="submit" disabled={busy}>{busy ? t('Disabling…') : t('Disable')}</button><button className="secondary-button" type="button" disabled={busy} onClick={leaveForm}>{t("Cancel")}</button></div>
          </form>
        )}

        {mode === 'email' && (
          <form className="security-form" onSubmit={confirmEmail}>
            <div className="field"><label htmlFor="security-code">{t("Email confirmation code")}</label><input dir="auto" id="security-code" type="text" inputMode="numeric" autoComplete="one-time-code" pattern="[0-9]{4,8}" value={code} onChange={(event) => setCode(event.target.value)} required disabled={busy} /></div>
            <div className="security-actions"><button className="primary-button" type="submit" disabled={busy}>{busy ? t('Confirming…') : t('Confirm email')}</button><button className="secondary-button" type="button" disabled={busy} onClick={leaveForm}>{t("Cancel")}</button></div>
          </form>
        )}
      </section>

      <section aria-labelledby="sessions-heading">
        <div className="security-section-heading">
          <h3 id="sessions-heading">{t("Active sessions")}</h3>
          <button className="secondary-button" type="button" disabled={busy || !sessions?.sessions.some((session) => !session.current)} onClick={(event) => { confirmationOpener.current = event.currentTarget; setConfirmation({ kind: 'all' }); }}>{t("Terminate all other sessions")}</button>
        </div>
        {sessions && sessions.sessions.length === 0 && <p className="field-hint">{t("No active sessions were reported.")}</p>}
        <ul className="session-list">
          {sessions?.sessions.map((session) => (
            <li key={session.id} className="session-row">
              <div className="session-detail">
                <p className="session-device"><bdi>{session.deviceModel || session.applicationName || t('Telegram session')}</bdi>{session.current ? t(' · This device') : ''}</p>
                <p className="field-hint"><bdi>{session.platform} {session.systemVersion}</bdi> · <bdi>{session.applicationName} {session.applicationVersion}</bdi></p>
                <p className="field-hint"><bdi>{session.location || t('Unknown location')}</bdi> · <bdi>{session.ipAddress || t('No IP')}</bdi> · {t('Active {date}', { date: when(session.lastActiveDate) })}</p>
                {session.passwordPending && <p className="field-hint">{t("Password confirmation pending.")}</p>}
                {session.unconfirmed && <p className="field-hint">{t("Login not yet confirmed.")}</p>}
              </div>
              {!session.current && <button className="secondary-button" type="button" disabled={busy || confirmation !== null} onClick={(event) => { confirmationOpener.current = event.currentTarget; setConfirmation({ kind: 'session', id: session.id, label: session.deviceModel || session.applicationName || t('this session') }); }}>{t("Terminate")}</button>}
            </li>
          ))}
        </ul>
        <p className="field-hint">{sessions ? plural('Sessions expire after {count} inactive day.', 'Sessions expire after {count} inactive days.', sessions.inactiveSessionTtlDays) : t('Sessions expire after a server-defined number of inactive days.')}</p>
        {confirmation && (
          <div className="session-confirm" role="alertdialog" aria-labelledby="session-confirm-heading"
            onKeyDown={(event) => {
              if (event.key === 'Escape') {
                event.preventDefault();
                event.stopPropagation();
                if (!busy) setConfirmation(null);
              }
            }}>
            <h4 id="session-confirm-heading">{confirmation.kind === 'all' ? t('Terminate all other sessions?') : t('Terminate {device}?', { device: '\u2068' + confirmation.label + '\u2069' })}</h4>
            <p>{t("That device will need to sign in again. This device stays signed in.")}</p>
            {error && <ErrorNotice error={error} />}
            <div className="security-actions">
              <button className="primary-button" type="button" disabled={busy} onClick={() => void (confirmation.kind === 'all' ? terminateAll() : terminate(confirmation.id))}>{busy ? t('Terminating…') : t('Terminate')}</button>
              <button ref={confirmationCancel} className="secondary-button" type="button" disabled={busy} onClick={() => setConfirmation(null)}>{t("Cancel")}</button>
            </div>
          </div>
        )}
      </section>
    </dialog>
  );
}
