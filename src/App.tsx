import { useCallback, useEffect, useRef, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { AccountSecurity } from './AccountSecurity';
import { AuthPanel, ErrorNotice } from './AuthPanel';
import { ChatWorkspace } from './ChatWorkspace';
import { QrLoginDialog } from './QrLoginDialog';
import { AppLockScreen, AppLockSetup } from './AppLock';
import { AppearancePanel, applyAppearance } from './AppearancePanel';
import { CallOverlay } from './CallOverlay';
import { DEFAULT_APPEARANCE_SETTINGS, getAppearanceSettings, setAppearanceSettings } from './appearanceApi';
import type { AppearanceSettings } from './appearanceApi';
import { getAppLockStatus, lockApp } from './privacyApi';
import type { AppLockStatus } from './privacyApi';
import { plural, t, useLocale } from './i18n';
import {
  beginAddAccount, cancelAddAccount, cancelQrLogin, desktopAvailable, listAccounts, login,
  logoutAccount, startQrLogin, switchAccount, toApiError,
} from './api';
import type {
  AccountInfo, ApiError, LoginRequest, LoginStatus, QrLoginEvent, QrLoginInfo,
} from './api';

type Phase = LoginStatus | 'checking' | 'unavailable';

function displayName(account: AccountInfo) {
  return account.displayName || t('Telegram account {id}', { id: account.id });
}

export default function App() {
  useLocale();
  const [systemDark, setSystemDark] = useState(() => window.matchMedia('(prefers-color-scheme: dark)').matches);
  useEffect(() => {
    const media = window.matchMedia('(prefers-color-scheme: dark)');
    const changed = () => setSystemDark(media.matches);
    media.addEventListener('change', changed);
    return () => media.removeEventListener('change', changed);
  }, []);
  const [phase, setPhase] = useState<Phase>(desktopAvailable ? 'checking' : 'phone');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<ApiError | null>(null);
  const [accounts, setAccounts] = useState<AccountInfo[]>([]);
  const [account, setAccount] = useState<AccountInfo | null>(null);
  const [adding, setAdding] = useState(false);
  const [logoutTarget, setLogoutTarget] = useState<AccountInfo | null>(null);
  const [accountError, setAccountError] = useState<ApiError | null>(null);
  const [securityOpen, setSecurityOpen] = useState(false);
  const [lockStatus, setLockStatus] = useState<AppLockStatus | null>(null);
  const [lockChecked, setLockChecked] = useState(false);
  const [lockSetupOpen, setLockSetupOpen] = useState(false);
  const [appearance, setAppearance] = useState<AppearanceSettings | null>(null);
  const [appearanceOpen, setAppearanceOpen] = useState(false);
  const [appearanceChecked, setAppearanceChecked] = useState(false);
  const [qr, setQr] = useState<QrLoginInfo | null>(null);
  const [qrStatus, setQrStatus] = useState<'waiting' | 'password' | 'error'>('waiting');
  const [qrError, setQrError] = useState<string | null>(null);
  const [qrBusy, setQrBusy] = useState(false);
  const pending = useRef(false);
  const logoutDialog = useRef<HTMLDialogElement>(null);
  const addButton = useRef<HTMLButtonElement>(null);
  const qrRef = useRef<QrLoginInfo | null>(null);
  const qrOpener = useRef<HTMLElement | null>(null);
  qrRef.current = qr;

  const restoreQrFocus = useCallback(() => {
    window.setTimeout(() => {
      const opener = qrOpener.current;
      if (opener?.isConnected && !opener.matches(':disabled')) opener.focus();
      else addButton.current?.focus();
    }, 0);
  }, []);

  const chooseAccount = useCallback((list: AccountInfo[]) => {
    const active = list.find((item) => item.active) ?? list[0] ?? null;
    setAccounts(list);
    setAccount(active);
    setPhase(active ? 'authenticated' : 'phone');
    return active;
  }, []);

  const refreshAccounts = useCallback(async () => {
    const list = await listAccounts();
    return chooseAccount(list);
  }, [chooseAccount]);

  const requestLogin = useCallback(async (request: LoginRequest) => {
    if (!desktopAvailable || pending.current) return;
    pending.current = true;
    setBusy(true);
    setError(null);
    if (request.action === 'status') setPhase('checking');
    try {
      const response = await login(request);
      if (response.status === 'authenticated') {
        await refreshAccounts();
        setAdding(false);
      } else {
        setPhase(response.status);
      }
    } catch (cause: unknown) {
      const failure = toApiError(cause);
      setError(failure);
      if (failure.code === 'unauthorized' || failure.code === 'code_expired') setPhase('phone');
      else if (failure.code === 'auth_step_required') setPhase('unavailable');
      else setPhase((current) => current === 'checking' ? 'unavailable' : current);
    } finally {
      pending.current = false;
      setBusy(false);
    }
  }, [refreshAccounts]);

  useEffect(() => {
    let disposed = false;
    if (!desktopAvailable) return;
    void refreshAccounts().then((active) => {
      if (disposed) return;
      if (!active) setPhase('phone');
    }).catch((cause) => {
      if (disposed) return;
      setPhase('unavailable');
      setError(toApiError(cause));
    });
    return () => { disposed = true; };
  }, [refreshAccounts]);

  useEffect(() => {
    let active = true;
    void getAppearanceSettings().then((settings) => {
      if (!active) return;
      applyAppearance(settings, (message) => setError({ code: 'appearance_error', message }));
      setAppearance(settings);
    }).catch(() => {
      if (!active || !desktopAvailable) return;
      setAppearance(DEFAULT_APPEARANCE_SETTINGS);
      setError({ code: 'appearance_error', message: 'Appearance settings could not be loaded. Open Appearance to restore defaults.' });
    }).finally(() => { if (active) setAppearanceChecked(true); });
    return () => { active = false; };
  }, []);

  useEffect(() => {
    let active = true;
    void getAppLockStatus().then((status) => { if (active) { setLockStatus(status); setLockChecked(true); } })
      .catch(() => { if (active) setLockChecked(true); });
    return () => { active = false; };
  }, []);

  useEffect(() => {
    if (!desktopAvailable || !lockStatus?.enabled || lockStatus.locked) return;
    let lastActivity = Date.now();
    const bump = () => { lastActivity = Date.now(); };
    for (const event of ['pointerdown', 'keydown', 'touchstart'] as const) window.addEventListener(event, bump, { passive: true });
    const timer = window.setInterval(() => {
      if (lockStatus.autoLockSeconds > 0 && Date.now() - lastActivity >= lockStatus.autoLockSeconds * 1000) {
        void lockApp().then(setLockStatus).catch(() => undefined);
      }
    }, 5_000);
    return () => {
      window.clearInterval(timer);
      for (const event of ['pointerdown', 'keydown', 'touchstart'] as const) window.removeEventListener(event, bump);
    };
  }, [lockStatus?.enabled, lockStatus?.locked, lockStatus?.autoLockSeconds]);

  useEffect(() => {
    if (!desktopAvailable || !lockStatus?.enabled || !lockStatus.lockOnMinimize || lockStatus.locked) return;
    let active = true;
    const stops: (() => void)[] = [];
    const lockIfMinimized = () => {
      void getCurrentWindow().isMinimized().then((minimized) => {
        if (minimized && active) void lockApp().then(setLockStatus).catch(() => undefined);
      }).catch(() => undefined);
    };
    void getCurrentWindow().onFocusChanged(({ payload }) => {
      if (!payload) lockIfMinimized();
    }).then((unlisten) => { if (active) stops.push(unlisten); else unlisten(); }).catch(() => undefined);
    void getCurrentWindow().onResized(lockIfMinimized)
      .then((unlisten) => { if (active) stops.push(unlisten); else unlisten(); })
      .catch(() => undefined);
    return () => { active = false; for (const stop of stops) stop(); };
  }, [lockStatus?.enabled, lockStatus?.lockOnMinimize, lockStatus?.locked]);

  useEffect(() => {
    let disposed = false;
    let stop: (() => void) | undefined;
    if (!desktopAvailable) return;
    void listen<QrLoginEvent>('telegram://login_qr', ({ payload }) => {
      const current = qrRef.current;
      if (current && current.flowId !== payload.flowId) return;
      if (payload.status === 'url' && payload.url && payload.svg) {
        const info = {
          flowId: payload.flowId,
          url: payload.url,
          svg: payload.svg,
          expires: payload.expires ?? 0,
        };
        qrRef.current = info;
        setQr(info);
        setQrStatus('waiting');
        setQrError(null);
        setAdding(true);
      } else if (payload.status === 'password') {
        setQrStatus('password');
      } else if (payload.status === 'authenticated') {
        qrRef.current = null;
        setQr(null);
        setQrStatus('waiting');
        setQrError(null);
        setAdding(false);
        void refreshAccounts().then((active) => {
          if (active) setError(null);
          restoreQrFocus();
        }).catch((cause) => {
          setError(toApiError(cause));
          restoreQrFocus();
        });
      } else if (payload.status === 'error') {
        setQrStatus('error');
        setQrError(payload.message ?? 'The QR login could not be completed.');
      }
    }).then((unlisten) => {
      if (disposed) unlisten();
      else stop = unlisten;
    }).catch(() => {});
    return () => { disposed = true; stop?.(); };
  }, [refreshAccounts, restoreQrFocus]);

  const handleUnauthorized = useCallback((failure: ApiError) => {
    setAccount(null);
    setError(failure);
    setPhase('phone');
    void refreshAccounts().then((active) => {
      if (active) {
        setAdding(false);
        setError(null);
      } else {
        setAdding(true);
      }
    }).catch(() => { setAdding(true); });
  }, [refreshAccounts]);

  function switchPhone() {
    if (pending.current) return;
    setError(null);
    setPhase('phone');
  }

  async function addAccount() {
    if (pending.current) return;
    pending.current = true;
    setBusy(true);
    setError(null);
    setAccountError(null);
    try {
      const response = await beginAddAccount();
      setAdding(true);
      setPhase(response.status === 'authenticated' ? 'phone' : response.status);
    } catch (cause) {
      setAccountError(toApiError(cause));
    } finally {
      pending.current = false;
      setBusy(false);
    }
  }

  async function selectAccount(accountId: string) {
    if (pending.current || account?.id === accountId) return;
    pending.current = true;
    setBusy(true);
    setAccountError(null);
    try {
      const selected = await switchAccount(accountId);
      setAccounts((current) => current.map((item) => ({ ...item, active: item.id === selected.id })));
      setAccount(selected);
      setPhase('authenticated');
    } catch (cause) {
      setAccountError(toApiError(cause));
    } finally {
      pending.current = false;
      setBusy(false);
    }
  }

  function askLogout() {
    if (!account || pending.current) return;
    setLogoutTarget(account);
    setAccountError(null);
  }

  useEffect(() => {
    if (logoutTarget) logoutDialog.current?.showModal();
    else logoutDialog.current?.close();
  }, [logoutTarget]);

  async function confirmLogout() {
    if (!logoutTarget || pending.current) return;
    pending.current = true;
    setBusy(true);
    setAccountError(null);
    try {
      await logoutAccount(logoutTarget.id);
      setLogoutTarget(null);
      const active = await refreshAccounts();
      if (!active) {
        setAccount(null);
        setPhase('phone');
        setAdding(false);
      }
    } catch (cause) {
      setAccountError(toApiError(cause));
      setLogoutTarget(null);
    } finally {
      pending.current = false;
      setBusy(false);
    }
  }

  async function cancelAdd() {
    if (busy || pending.current) return;
    pending.current = true;
    setBusy(true);
    try {
      await cancelAddAccount();
    } catch {
      // A stale pending flow is discarded at next startup; keep the UI responsive.
    } finally {
      pending.current = false;
      setBusy(false);
      setAdding(false);
      setError(null);
      setPhase(account ? 'authenticated' : 'phone');
    }
  }

  async function startQr() {
    if (pending.current || qrBusy) return;
    if (!qrRef.current && document.activeElement instanceof HTMLElement) qrOpener.current = document.activeElement;
    pending.current = true;
    setBusy(true);
    setError(null);
    setQrError(null);
    setQrStatus('waiting');
    setAdding(true);
    try {
      const info = await startQrLogin();
      qrRef.current = info;
      setQr(info);
    } catch (cause) {
      const failure = toApiError(cause);
      if (qrRef.current) {
        setQrStatus('error');
        setQrError(failure.message);
      } else {
        setError(failure);
      }
    } finally {
      pending.current = false;
      setBusy(false);
    }
  }

  async function submitQrPassword(password: string) {
    if (qrBusy || !desktopAvailable) return;
    setQrBusy(true);
    setQrError(null);
    try {
      const response = await login({ action: 'password', password });
      if (response.status === 'authenticated') {
        qrRef.current = null;
        setQr(null);
        setQrStatus('waiting');
        setAdding(false);
        await refreshAccounts();
        restoreQrFocus();
      } else {
        setQrError('Telegram did not confirm the login. Try the QR code again.');
      }
    } catch (cause) {
      setQrError(toApiError(cause).message);
    } finally {
      setQrBusy(false);
    }
  }

  async function cancelQr() {
    if (qrBusy) return;
    setQrBusy(true);
    try {
      await cancelQrLogin();
    } catch {
      // The pending login is also discarded at next startup.
    } finally {
      qrRef.current = null;
      setQr(null);
      setQrStatus('waiting');
      setQrError(null);
      setQrBusy(false);
      setAdding(false);
      setPhase(account ? 'authenticated' : 'phone');
      restoreQrFocus();
    }
  }

  const addFlow = desktopAvailable && phase !== 'authenticated' && adding;
  if (!lockChecked || !appearanceChecked) return <div className="app-shell"><main className="auth-stage"><p role="status">{t('Loading RustGram…')}</p></main></div>;
  if (lockStatus?.enabled && lockStatus.locked) return <AppLockScreen onUnlocked={() => { void getAppLockStatus().then(setLockStatus).catch(() => undefined); }} />;
  return (
    <div className="app-shell">
      <a className="skip-link" href="#conversation-content">{t('Skip to conversations')}</a>
      <header className="app-header">
        <div className="brand">RustGram<span>{t('Telegram desktop client')}</span></div>
        {accounts.length > 0 ? (
          <div className="account-controls">
            <label className="visually-hidden" htmlFor="account-select">{t('Active account')}</label>
            <select id="account-select" value={account?.id ?? ''} disabled={busy || adding}
              onChange={(event) => void selectAccount(event.target.value)}>
              {accounts.map((item) => <option key={item.id} value={item.id}>{displayName(item)}</option>)}
            </select>
            <button ref={addButton} className="secondary-button" type="button" disabled={busy || adding || phase !== 'authenticated'} onClick={() => void addAccount()}>
              {t('Add account')}
            </button>
            <button className="secondary-button" type="button" disabled={busy || adding || !account} onClick={() => setSecurityOpen(true)}>
              {t('Security')}
            </button>
            <button className="secondary-button" type="button" disabled={busy || adding} onClick={() => { if (!appearance) return; const dark = appearance.theme === 'dark' || (appearance.theme === 'system' && systemDark); const next = { ...appearance, theme: dark ? 'light' as const : 'dark' as const }; void setAppearanceSettings(next).then((saved) => { applyAppearance(saved, (message) => setError({ code: 'appearance_error', message })); setAppearance(saved); }).catch((cause) => setError(toApiError(cause))); }}>
              {t(appearance?.theme === 'dark' || (appearance?.theme === 'system' && systemDark) ? 'Light mode' : 'Night mode')}
            </button>
            <button className="secondary-button" type="button" disabled={busy || adding} onClick={() => setAppearanceOpen(true)}>
              {t('Appearance')}
            </button>
            <button className="secondary-button" type="button" disabled={busy || adding} onClick={() => setLockSetupOpen(true)}>
              {t(lockStatus?.enabled ? 'App lock' : 'Set app lock')}
            </button>
            {lockStatus?.enabled && <button className="text-button" type="button" disabled={busy || adding} onClick={() => { void lockApp().then(setLockStatus).catch(() => undefined); }}>{t('Lock now')}</button>}
            <button className="text-button account-logout" type="button" disabled={busy || adding || !account} onClick={askLogout}>
              {t('Log out')}
            </button>
          </div>
        ) : (
          <div className="account-controls"><span className="runtime-label">
            {t(!desktopAvailable ? 'Browser preview' : adding ? 'Adding account' : 'Desktop app')}
          </span>{appearance && <button className="secondary-button" type="button" disabled={busy} onClick={() => setAppearanceOpen(true)}>{t('Appearance')}</button>}</div>
        )}
      </header>
      {accountError && <div className="header-error"><ErrorNotice error={accountError} /></div>}
      {error && account && phase === 'authenticated' && <div className="header-error"><ErrorNotice error={error} /></div>}
      {account && <CallOverlay accountId={account.id} />}
      <div id="conversation-content" className="conversation-content" tabIndex={-1}>
      {account && phase === 'authenticated' ? (
        <ChatWorkspace key={account.id} accountId={account.id} onUnauthorized={handleUnauthorized} />
      ) : (
        <>
          {addFlow && <button className="secondary-button add-account-cancel" type="button" disabled={busy} onClick={cancelAdd}>{t('Cancel adding account')}</button>}
          <AuthPanel
            phase={phase === 'authenticated' ? 'phone' : phase}
            busy={busy}
            error={error}
            onLogin={requestLogin}
            onSwitchPhone={switchPhone}
            onQrLogin={() => void startQr()}
          />
        </>
      )}
      </div>
      <footer className="app-footer">
        <span>RustGram</span>
        <span>{accounts.length > 1 ? plural('{count} signed-in account', '{count} signed-in accounts', accounts.length) : t('Encrypted local conversations and direct sending.')}</span>
      </footer>
      {qr && (
        <QrLoginDialog
          qr={qr}
          status={qrStatus}
          error={qrError}
          busy={qrBusy || busy}
          onPassword={submitQrPassword}
          onRetry={() => void startQr()}
          onCancel={() => void cancelQr()}
        />
      )}
      {securityOpen && account && (
        <AccountSecurity accountId={account.id} onClose={() => setSecurityOpen(false)} />
      )}
      {lockSetupOpen && (
        <AppLockSetup onClose={() => setLockSetupOpen(false)} onSaved={(status) => { setLockStatus(status); setLockSetupOpen(false); }} />
      )}
      {appearanceOpen && appearance && (
        <AppearancePanel settings={appearance} onClose={() => setAppearanceOpen(false)}
          onSaved={setAppearance} />
      )}
      <dialog ref={logoutDialog} className="logout-dialog" aria-labelledby="logout-heading" onCancel={(event) => { event.preventDefault(); if (!busy) setLogoutTarget(null); }}>
        <h2 id="logout-heading">{t('Log out of this account?')}</h2>
        <p>{logoutTarget ? displayName(logoutTarget) : ''}</p>
        <p>{t('This revokes the saved Telegram session. Cached conversations remain encrypted on this device. Unsent queued messages stay paused until you sign in again.')}</p>
        <div className="forward-actions">
          <button className="secondary-button" type="button" disabled={busy} onClick={() => setLogoutTarget(null)}>{t('Cancel')}</button>
          <button className="primary-button" type="button" disabled={busy} onClick={() => void confirmLogout()}>{t(busy ? 'Logging out…' : 'Log out')}</button>
        </div>
      </dialog>
    </div>
  );
}

