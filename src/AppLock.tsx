import { t } from './i18n';
import { useEffect, useId, useRef, useState } from 'react';
import type { FormEvent } from 'react';
import { disableAppLock, getAppLockStatus, setAppLock, unlockApp } from './privacyApi';
import type { AppLockStatus } from './privacyApi';
import './privacy.css';

export function AppLockSetup({ onClose, onSaved }: { onClose: () => void; onSaved: (status: AppLockStatus) => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const alive = useRef(false);
  const pending = useRef(false);
  const prefix = useId();
  const [status, setStatus] = useState<AppLockStatus | null>(null);
  const [mode, setMode] = useState<'save' | 'disable'>('save');
  const [current, setCurrent] = useState('');
  const [passcode, setPasscode] = useState('');
  const [confirmation, setConfirmation] = useState('');
  const [seconds, setSeconds] = useState('300');
  const [minimize, setMinimize] = useState(true);
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState('');
  async function load() {
    setBusy(true); setError('');
    try {
      const result = await getAppLockStatus();
      if (alive.current) { setStatus(result); setSeconds(String(result.autoLockSeconds)); setMinimize(result.lockOnMinimize); }
    } catch { if (alive.current) setError(t('Could not load app lock settings. Try again.')); }
    finally { if (alive.current) setBusy(false); }
  }
  useEffect(() => {
    alive.current = true;
    const element = dialog.current;
    element?.showModal(); void load();
    return () => { alive.current = false; element?.close(); };
  }, []);
  async function submit(event: FormEvent) {
    event.preventDefault(); if (pending.current || busy || !status) return;
    if (mode === 'save') {
      const length = Array.from(passcode).length;
      if (length < 6 || length > 128 || /[\u0000-\u001f\u007f-\u009f]/.test(passcode)) { setError(t('Use 6–128 characters without control characters.')); return; }
      if (passcode !== confirmation) { setError(t('The new passcodes do not match.')); return; }
      const duration = Number(seconds);
      if (!/^\d+$/.test(seconds) || !Number.isInteger(duration) || (duration !== 0 && (duration < 15 || duration > 86400))) { setError(t('Auto-lock must be 0 (off) or 15–86,400 seconds.')); return; }
    }
    pending.current = true; setBusy(true); setError('');
    try {
      let result: AppLockStatus;
      if (mode === 'disable') result = await disableAppLock(current);
      else {
        if (status.enabled && !(await unlockApp(current))) {
          if (alive.current) setError(t('The current passcode was not accepted.'));
          return;
        }
        result = await setAppLock(passcode, Number(seconds), minimize);
      }
      if (alive.current) { setCurrent(''); setPasscode(''); setConfirmation(''); setStatus(result); onSaved(result); }
    } catch { if (alive.current) setError(mode === 'disable' ? t('Could not disable app lock. Check your current passcode and try again.') : t('Could not save app lock. Check your current passcode and try again.')); }
    finally { pending.current = false; if (alive.current) { setBusy(false); setCurrent(''); setPasscode(''); setConfirmation(''); } }
  }
  function close() { if (!pending.current) onClose(); }
  return <dialog ref={dialog} className="privacy-dialog app-lock-setup" aria-labelledby={`${prefix}-title`} onCancel={event => { event.preventDefault(); close(); }}><header className="privacy-header"><h2 id={`${prefix}-title`}>{t("App lock")}</h2><button type="button" onClick={close} disabled={busy} autoFocus>{t("Close")}</button></header><p className="privacy-note">{t("Protect access to RustGram on this device. This is separate from your Telegram password and does not encrypt downloaded files or replace device security.")}</p>{status && <p className="privacy-notice">{t(status.enabled ? 'App lock is enabled.' : 'App lock is disabled.')}</p>}<form onSubmit={submit} aria-busy={busy}><fieldset className="privacy-fieldset" disabled={busy || !status}><legend>{mode === 'disable' ? t('Disable app lock') : status?.enabled ? t('Change passcode & preferences') : t('Enable app lock')}</legend>{status?.enabled && <label className="privacy-field">{t("Current passcode")}<input dir="auto" type="password" autoComplete="current-password" required value={current} maxLength={256} onChange={event => setCurrent(event.target.value)} /></label>}{mode === 'save' && <><label className="privacy-field">{status?.enabled ? t('New passcode') : t('Passcode')}<input dir="auto" type="password" autoComplete="new-password" required value={passcode} maxLength={256} onChange={event => setPasscode(event.target.value)} aria-describedby={`${prefix}-passcode-note`} /></label><label className="privacy-field">{t("Confirm passcode")}<input dir="auto" type="password" autoComplete="new-password" required value={confirmation} maxLength={256} onChange={event => setConfirmation(event.target.value)} /></label><p id={`${prefix}-passcode-note`} className="privacy-note">{t("Use 6–128 characters. There is no passcode recovery in RustGram.")}</p><label className="privacy-field">{t("Auto-lock after inactivity (seconds)")}<input dir="auto" type="number" min="0" max="86400" step="1" required value={seconds} onChange={event => setSeconds(event.target.value)} aria-describedby={`${prefix}-duration-note`} /></label><p id={`${prefix}-duration-note`} className="privacy-note">{t("0 disables auto-lock. Otherwise choose 15–86,400 seconds.")}</p><label className="privacy-check"><input dir="auto" type="checkbox" checked={minimize} onChange={event => setMinimize(event.target.checked)} /><span>{t("Lock when RustGram is minimized")}</span></label></>}</fieldset>{error && <p className="privacy-error" role="alert">{t(error)}</p>}<div className="privacy-actions"><button type="submit" className={mode === 'disable' ? 'privacy-danger' : 'privacy-primary'} disabled={busy || !status}>{busy ? t('Working…') : mode === 'disable' ? t('Disable app lock') : status?.enabled ? t('Save new passcode') : t('Enable app lock')}</button>{status?.enabled && <button type="button" disabled={busy} onClick={() => { setMode(mode === 'save' ? 'disable' : 'save'); setError(''); setCurrent(''); setPasscode(''); setConfirmation(''); }}>{mode === 'save' ? t('Disable instead…') : t('Keep lock enabled')}</button>}{!status && <button type="button" disabled={busy} onClick={() => void load()}>{t("Retry")}</button>}</div></form></dialog>;
}

export function AppLockScreen({ onUnlocked }: { onUnlocked: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const alive = useRef(false);
  const pending = useRef(false);
  const prefix = useId();
  const [passcode, setPasscode] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  useEffect(() => {
    alive.current = true;
    const element = dialog.current;
    element?.showModal(); input.current?.focus();
    return () => { alive.current = false; element?.close(); };
  }, []);
  useEffect(() => { if (!busy) input.current?.focus(); }, [busy]);
  async function submit(event: FormEvent) {
    event.preventDefault(); if (pending.current || !passcode) return;
    pending.current = true; setBusy(true); setError('');
    const attempt = passcode; setPasscode('');
    try {
      const accepted = await unlockApp(attempt);
      if (alive.current) {
        if (accepted) onUnlocked();
        else setError(t('Passcode not accepted. Try again.'));
      }
    } catch { if (alive.current) setError(t('Could not unlock RustGram. Check your passcode and try again.')); }
    finally { pending.current = false; if (alive.current) setBusy(false); }
  }
  return <dialog ref={dialog} className="app-lock-screen" aria-labelledby={`${prefix}-title`} aria-describedby={`${prefix}-description`} onCancel={event => { event.preventDefault(); input.current?.focus(); }} onKeyDown={event => { event.stopPropagation(); if (event.key === 'Escape') { event.preventDefault(); setPasscode(''); input.current?.focus(); } }}><main className="app-lock-content"><h1 id={`${prefix}-title`}>{t("RustGram is locked")}</h1><p id={`${prefix}-description`} className="privacy-note">{t("Enter your local passcode to continue.")}</p><form onSubmit={submit} aria-busy={busy}><label className="privacy-field">{t("Passcode")}<input dir="auto" ref={input} type="password" autoComplete="current-password" value={passcode} maxLength={256} required readOnly={busy} onChange={event => setPasscode(event.target.value)} autoFocus aria-invalid={Boolean(error)} aria-describedby={error ? `${prefix}-error` : undefined} /></label>{error && <p id={`${prefix}-error`} className="privacy-error" role="alert">{t(error)}</p>}<button className="privacy-primary" type="submit" disabled={busy || !passcode}>{busy ? t('Unlocking…') : t('Unlock')}</button></form><p className="privacy-note">{t("Escape clears the passcode; it does not dismiss the lock.")}</p></main></dialog>;
}

export function AppLockControls({ status, onLock, onSetup }: { status: AppLockStatus | null; onLock: () => void; onSetup: () => void }) {
  return <div className="app-lock-controls" role="group" aria-label={t("App lock")}><span>{status ? status.enabled ? status.locked ? t('App locked') : t('App lock enabled') : t('App lock off') : t('App lock unavailable')}</span>{status?.enabled && <button type="button" onClick={onLock} disabled={status.locked}>{t("Lock now")}</button>}<button type="button" onClick={onSetup}>{status?.enabled ? t('Lock settings') : t('Set up app lock')}</button></div>;
}
