import { t, getLocale } from './i18n';
import { useEffect, useId, useRef, useState } from 'react';
import type { FormEvent, KeyboardEvent, ReactNode } from 'react';
import {
  getPrivacySetting, setPrivacySetting, getGhostSettings, setGhostSettings,
  getProxySettings, setProxySettings, getProxyStatus, getConnectionDiagnostics,
} from './privacyApi';
import type { Diagnostics, GhostSettings, PrivacyKey, PrivacyRuleDto, PrivacySetting, ProxyStatus } from './privacyApi';
import './privacy.css';

const keys: { key: PrivacyKey; label: string }[] = [
  { key: 'lastSeen', label: 'Last seen & online' }, { key: 'profilePhoto', label: 'Profile photos' },
  { key: 'phoneNumber', label: 'Phone number' }, { key: 'addedByPhone', label: 'Find me by phone number' },
  { key: 'forwards', label: 'Forwarded message attribution' }, { key: 'phoneCall', label: 'Calls' },
  { key: 'phoneP2P', label: 'Peer-to-peer calls' }, { key: 'chatInvite', label: 'Group & channel invitations' },
  { key: 'voiceMessages', label: 'Voice messages' }, { key: 'bio', label: 'Bio' },
  { key: 'birthday', label: 'Birthday' }, { key: 'gifts', label: 'Gifts' },
  { key: 'noPaidMessages', label: 'Messages without payment' }, { key: 'savedMusic', label: 'Saved music' },
];
const ruleLabels: Record<PrivacyRuleDto['kind'], string> = {
  allowAll: 'Allow everybody', allowContacts: 'Allow contacts', allowCloseFriends: 'Allow close friends',
  allowPremium: 'Allow Premium users', allowBots: 'Allow bots', allowUsers: 'Allow users',
  allowChatMembers: 'Allow chat members', disallowAll: 'Disallow everybody else',
  disallowContacts: 'Disallow contacts', disallowBots: 'Disallow bots',
  disallowUsers: 'Disallow users', disallowChatMembers: 'Disallow chat members',
};
type Scope = '' | 'everybody' | 'contacts' | 'nobody';
const exceptionKinds = ['allowUsers', 'disallowUsers', 'allowChatMembers', 'disallowChatMembers'] as const;
type ExceptionKind = typeof exceptionKinds[number];
type Exceptions = Record<ExceptionKind, string>;
const emptyExceptions: Exceptions = { allowUsers: '', disallowUsers: '', allowChatMembers: '', disallowChatMembers: '' };

function preset(rules: PrivacyRuleDto[]): Scope {
  const base = rules.filter(rule => !exceptionKinds.some(kind => kind === rule.kind)).map(rule => rule.kind).join(',');
  if (base === 'allowAll') return 'everybody';
  if (base === 'allowContacts,disallowAll') return 'contacts';
  if (base === 'disallowAll') return 'nobody';
  return '';
}
function ids(text: string): string[] | null {
  const values = text.trim() ? text.trim().split(/[\s,]+/) : [];
  return values.length <= 1000 && values.every(value => /^-?[1-9]\d*$/.test(value)) ? [...new Set(values)] : null;
}
function ErrorMessage({ children }: { children: ReactNode }) {
  return children ? <p className="privacy-error" role="alert">{children}</p> : null;
}
function SafeProxy({ status }: { status: ProxyStatus | null }) {
  return <dl className="privacy-facts"><dt>{t("Configured proxy")}</dt><dd dir="auto">{status?.enabled ? `${status.scheme} · ${status.host}:${status.port}` : t('Disabled')}</dd></dl>;
}

function PrivacyEditor({ accountId }: { accountId: string }) {
  const [key, setKey] = useState<PrivacyKey>('lastSeen');
  return <><label className="privacy-field">{t("Privacy setting")}<select value={key} onChange={event => setKey(event.target.value as PrivacyKey)}>{keys.map(item => <option key={item.key} value={item.key}>{t(item.label)}</option>)}</select></label><RuleEditor key={`${accountId}:${key}`} accountId={accountId} privacyKey={key} /></>;
}
function RuleEditor({ accountId, privacyKey }: { accountId: string; privacyKey: PrivacyKey }) {
  const active = useRef(false);
  const [confirmed, setConfirmed] = useState<PrivacySetting | null>(null);
  const [scope, setScope] = useState<Scope>('');
  const [exceptions, setExceptions] = useState<Exceptions>(emptyExceptions);
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  function accept(value: PrivacySetting) {
    setConfirmed(value); setScope(preset(value.rules));
    const next = { ...emptyExceptions };
    for (const rule of value.rules) {
      if (exceptionKinds.some(kind => kind === rule.kind)) {
        const kind = rule.kind as ExceptionKind;
        next[kind] = [next[kind], ...(rule.users ?? rule.chats ?? [])].filter(Boolean).join(', ');
      }
    }
    setExceptions(next);
  }
  async function reload() {
    setBusy(true); setError(''); setNotice('');
    try { const value = await getPrivacySetting(accountId, privacyKey); if (active.current) accept(value); }
    catch { if (active.current) setError(t('Could not load this setting from Telegram. Try Reload. Some settings may not be available for your account.')); }
    finally { if (active.current) setBusy(false); }
  }
  useEffect(() => { active.current = true; void reload(); return () => { active.current = false; }; }, [accountId, privacyKey]);
  async function apply(event: FormEvent) {
    event.preventDefault(); if (busy || !scope) return;
    const rules: PrivacyRuleDto[] = [];
    for (const kind of exceptionKinds) {
      const values = ids(exceptions[kind]);
      if (!values) { setError(t('Use nonzero numeric IDs separated by commas or spaces, at most 1,000 per list.')); return; }
      if (values.length) rules.push(kind.endsWith('Users') ? { kind, users: values } : { kind, chats: values });
    }
    rules.push(...(scope === 'everybody' ? [{ kind: 'allowAll' } as PrivacyRuleDto] : scope === 'contacts' ? [{ kind: 'allowContacts' }, { kind: 'disallowAll' }] as PrivacyRuleDto[] : [{ kind: 'disallowAll' } as PrivacyRuleDto]));
    setBusy(true); setError(''); setNotice('');
    try {
      const value = await setPrivacySetting(accountId, privacyKey, rules);
      if (active.current) { accept(value); setNotice(t('Telegram confirmed the rules shown below.')); }
    } catch { if (active.current) setError(t('Telegram did not confirm the change. Reload to check the current rules before trying again.')); }
    finally { if (active.current) setBusy(false); }
  }
  return <>
    <p className="privacy-note">{t("Telegram controls these settings. Changes are not active until the server confirms them. Some presets require Telegram Premium or are unavailable for certain settings.")}</p>
    <div className="privacy-confirmed" aria-live="polite"><h3>{t("Server-confirmed rules")}</h3>{confirmed ? confirmed.rules.length ? <ol>{confirmed.rules.map((rule, index) => <li key={index}>{t(ruleLabels[rule.kind])}{rule.users?.length ? <bdi>{`: ${rule.users.join(', ')}`}</bdi> : ''}{rule.chats?.length ? <bdi>{`: ${rule.chats.join(', ')}`}</bdi> : ''}</li>)}</ol> : <p>{t("No explicit rules returned.")}</p> : <p>{busy ? t('Loading from Telegram…') : t('No confirmed values loaded.')}</p>}</div>
    <form onSubmit={apply} aria-busy={busy}><fieldset disabled={busy || !confirmed} className="privacy-fieldset"><legend>{t("Draft changes")}</legend>
      <label className="privacy-field">{t("Who can access this?")}<select value={scope} onChange={event => { setScope(event.target.value as Scope); setNotice(''); }}><option value="" disabled>{t("Custom server rules — choose a preset to replace")}</option><option value="everybody">{t("Everybody")}</option><option value="contacts">{t("Contacts")}</option><option value="nobody">{t("Nobody")}</option></select></label>
      {confirmed && !preset(confirmed.rules) && <p className="privacy-note">{t("These server rules use a custom audience. Applying a preset replaces that audience, including close-friends, Premium, or bot rules.")}</p>}
      <details><summary>{t("User & chat exceptions")}</summary><p className="privacy-note">{t("Use numeric Telegram IDs, separated by commas or spaces. Chat exceptions apply to members of those chats. Allow exceptions take precedence when IDs overlap.")}</p><div className="privacy-exceptions">{exceptionKinds.map(kind => <label className="privacy-field" key={kind}>{t('{rule} IDs', { rule: t(ruleLabels[kind]) })}<textarea dir="auto" rows={2} value={exceptions[kind]} spellCheck={false} onChange={event => setExceptions(previous => ({ ...previous, [kind]: event.target.value }))} /></label>)}</div></details>
    </fieldset><ErrorMessage>{t(error)}</ErrorMessage>{notice && <p className="privacy-notice" role="status">{t(notice)}</p>}<div className="privacy-actions"><button type="submit" className="privacy-primary" disabled={busy || !confirmed || !scope}>{busy ? t('Working…') : t('Apply to Telegram')}</button><button type="button" disabled={busy} onClick={() => void reload()}>{t("Reload from Telegram")}</button></div></form>
  </>;
}

function GhostEditor({ accountId }: { accountId: string }) {
  const active = useRef(false);
  const [settings, setSettings] = useState<GhostSettings | null>(null);
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  async function load() {
    setBusy(true); setError('');
    try { const result = await getGhostSettings(accountId); if (active.current) setSettings(result); }
    catch { if (active.current) setError(t('Could not load ghost settings. Try again.')); }
    finally { if (active.current) setBusy(false); }
  }
  useEffect(() => { active.current = true; void load(); return () => { active.current = false; }; }, [accountId]);
  async function toggle(key: keyof GhostSettings) {
    if (!settings || busy) return;
    setBusy(true); setError(''); setNotice('');
    try { const result = await setGhostSettings(accountId, { ...settings, [key]: !settings[key] }); if (active.current) { setSettings(result); setNotice(t('Ghost preferences saved on this device.')); } }
    catch { if (active.current) setError(t('Could not save ghost settings. Your displayed preferences have not changed.')); }
    finally { if (active.current) setBusy(false); }
  }
  return <><h3>{t("Ghost preferences")}</h3><p className="privacy-note">{t("Local to this account on this device. Other Telegram clients are not affected.")}</p><fieldset disabled={busy || !settings} className="privacy-fieldset"><legend className="visually-hidden">{t("Ghost preferences")}</legend>{([
    ['hideReadReceipts', t('Suppress read receipts'), t('Do not mark incoming messages as read while viewing chats here.')],
    ['hideTyping', t('Suppress typing indicators'), t('Do not send typing activity from this client.')],
    ['hideOnline', t('Prefer hidden online status'), t('Advisory preference only; this toggle does not change server visibility.')],
  ] as const).map(([key, label, description]) => <label key={key} className="privacy-check"><input dir="auto" type="checkbox" checked={settings?.[key] ?? false} onChange={() => void toggle(key)} /><span>{t(label)}<small>{t(description)}</small></span></label>)}</fieldset><p className="privacy-note">{t("Online visibility is governed by Telegram’s Last seen & online server privacy. Change that setting in the Privacy tab; this preference alone cannot hide you.")}</p><ErrorMessage>{t(error)}</ErrorMessage>{notice && <p role="status" className="privacy-notice">{t(notice)}</p>}<button type="button" disabled={busy} onClick={() => void load()}>{busy ? t('Loading…') : t('Reload preferences')}</button></>;
}

function ProxyEditor() {
  const active = useRef(false);
  const [status, setStatus] = useState<ProxyStatus | null>(null);
  const [enabled, setEnabled] = useState<boolean | null>(null);
  const [link, setLink] = useState('');
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  async function load() {
    setBusy(true); setError('');
    try { const [settings, safe] = await Promise.all([getProxySettings(), getProxyStatus()]); if (active.current) { setEnabled(settings.enabled); setStatus(safe); } }
    catch { if (active.current) setError(t('Could not load proxy configuration. Try again.')); }
    finally { if (active.current) setBusy(false); }
  }
  useEffect(() => { active.current = true; void load(); return () => { active.current = false; }; }, []);
  async function save(disable: boolean) {
    if (busy) return;
    setBusy(true); setError(''); setNotice('');
    try {
      const result = await setProxySettings(disable ? null : link.trim());
      if (!active.current) return;
      setEnabled(result.enabled); setLink(''); setStatus(null);
      const safe = await getProxyStatus();
      if (active.current) { setStatus(safe); setNotice(t('Configuration saved. Restart RustGram to apply it to connections.')); }
    } catch { if (active.current) setError(t('Could not confirm the proxy configuration. Use a supported proxy link and refresh before retrying.')); }
    finally { if (active.current) setBusy(false); }
  }
  return <><h3>{t("Connection proxy")}</h3><p className="privacy-note">{t("App-wide configuration. Restart RustGram after enabling, changing, or disabling a proxy. Configured status does not prove the current connection uses it.")}</p>{enabled !== null && <><p>{t("Saved preference:")} <strong>{enabled ? t('Enabled') : t('Disabled')}</strong></p><SafeProxy status={status} /></>}<form onSubmit={event => { event.preventDefault(); void save(false); }}><label className="privacy-field">{t("Proxy link")}<input dir="auto" type="password" autoComplete="off" value={link} disabled={busy} onChange={event => setLink(event.target.value)} spellCheck={false} placeholder={t("Paste a proxy link")} /></label><p className="privacy-note">{t("Supports Telegram proxy or SOCKS links, socks5:// and http:// links. Web proxies are not supported. Credentials are never shown in status.")}</p><ErrorMessage>{t(error)}</ErrorMessage>{notice && <p className="privacy-notice" role="status">{t(notice)}</p>}<div className="privacy-actions"><button className="privacy-primary" type="submit" disabled={busy || !link.trim()}>{t("Enable / replace proxy")}</button><button type="button" disabled={busy || enabled !== true} onClick={() => void save(true)}>{t("Disable proxy")}</button><button type="button" disabled={busy} onClick={() => void load()}>{busy ? t('Working…') : t('Refresh')}</button></div></form></>;
}
function DiagnosticsView({ accountId }: { accountId: string }) {
  const active = useRef(false);
  const [value, setValue] = useState<Diagnostics | null>(null);
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState('');
  async function refresh() {
    setBusy(true); setError('');
    try { const result = await getConnectionDiagnostics(accountId); if (active.current) setValue(result); }
    catch { if (active.current) setError(t('Could not refresh connection diagnostics. Try again.')); }
    finally { if (active.current) setBusy(false); }
  }
  useEffect(() => { active.current = true; void refresh(); return () => { active.current = false; }; }, [accountId]);
  return <><h3>{t("Connection diagnostics")}</h3><p className="privacy-note">{t("Connection state for this account and safe proxy configuration. Proxy changes require a restart; configured status is not a connectivity test.")}</p>{value && <div aria-live="polite"><dl className="privacy-facts"><dt>{t("Connection")}</dt><dd>{value.connection}</dd></dl><SafeProxy status={value.proxy} /></div>}<ErrorMessage>{t(error)}</ErrorMessage><div className="privacy-actions"><button type="button" onClick={() => void refresh()} disabled={busy}>{busy ? t('Refreshing…') : t('Refresh diagnostics')}</button></div></>;
}

const tabs = ['Privacy', 'Ghost', 'Proxy', 'Diagnostics'] as const;
export function PrivacyPanel({ accountId, onClose }: { accountId: string; onClose: () => void }) {
  return <AccountPrivacyPanel key={accountId} accountId={accountId} onClose={onClose} />;
}
function AccountPrivacyPanel({ accountId, onClose }: { accountId: string; onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const prefix = useId();
  const [tab, setTab] = useState<typeof tabs[number]>('Privacy');
  useEffect(() => { const element = dialog.current; element?.showModal(); return () => element?.close(); }, []);
  function navigate(event: KeyboardEvent<HTMLButtonElement>, index: number) {
    const next = event.key === (getLocale() === 'ar' ? 'ArrowLeft' : 'ArrowRight') ? (index + 1) % tabs.length : event.key === (getLocale() === 'ar' ? 'ArrowRight' : 'ArrowLeft') ? (index + tabs.length - 1) % tabs.length : event.key === 'Home' ? 0 : event.key === 'End' ? tabs.length - 1 : -1;
    if (next < 0) return;
    event.preventDefault(); setTab(tabs[next]);
    dialog.current?.querySelector<HTMLButtonElement>(`[data-privacy-tab="${next}"]`)?.focus();
  }
  return <dialog ref={dialog} className="privacy-dialog" aria-labelledby={`${prefix}-title`} onCancel={event => { event.preventDefault(); onClose(); }}><header className="privacy-header"><h2 id={`${prefix}-title`}>{t("Privacy & security")}</h2><button type="button" onClick={onClose} autoFocus>{t("Close")}</button></header><div className="privacy-tabs" role="tablist" aria-label={t("Privacy controls")}>{tabs.map((name, index) => <button key={name} type="button" role="tab" id={`${prefix}-tab-${name}`} aria-controls={`${prefix}-panel`} aria-selected={tab === name} tabIndex={tab === name ? 0 : -1} data-privacy-tab={index} onKeyDown={event => navigate(event, index)} onClick={() => setTab(name)}>{t(name)}</button>)}</div><section className="privacy-tab-content" id={`${prefix}-panel`} role="tabpanel" aria-labelledby={`${prefix}-tab-${tab}`} tabIndex={0}>{tab === 'Privacy' ? <PrivacyEditor accountId={accountId} /> : tab === 'Ghost' ? <GhostEditor accountId={accountId} /> : tab === 'Proxy' ? <ProxyEditor /> : <DiagnosticsView accountId={accountId} />}</section></dialog>;
}
