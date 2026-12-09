import { useEffect, useRef, useState } from 'react';
import { open, save } from '@tauri-apps/plugin-dialog';
import { DEFAULT_APPEARANCE_SETTINGS, exportAppearanceSettings, exportThemeLink, importAppearanceSettings, importThemeLink, setAppearanceSettings, setAppIcon, updateAppShortcut } from './appearanceApi';
import type { AppearanceSettings } from './appearanceApi';
import { toApiError } from './api';
import { formatNumber, setLocale, t, useLocale } from './i18n';
import './appearance.css';

const TABS = ['All', 'Unread', 'Users', 'Groups', 'Channels', 'Bots', 'Favorites', 'Admin', 'Archive'];
const FONTS = { system: '"Segoe UI", Tahoma, sans-serif', segoe: '"Segoe UI Variable", "Segoe UI", Tahoma, sans-serif', serif: 'Georgia, "Times New Roman", serif', mono: 'Consolas, "Courier New", monospace' };

export function applyAppearance(settings: AppearanceSettings, onIconError?: (message: string) => void) {
  const root = document.documentElement;
  setLocale(settings.locale);
  root.dataset.appearanceTheme = settings.theme;
  root.dataset.appearanceAccent = settings.accent;
  root.dataset.appearanceBubbles = settings.bubbleStyle;
  root.dataset.appearanceSidebar = settings.sidebarDensity;
  root.dataset.appearanceMotion = settings.reducedMotion ? 'reduced' : 'full';
  root.dataset.appearanceContrast = settings.highContrast ? 'high' : 'normal';
  root.style.setProperty('--appearance-font-scale', String(settings.fontScale / 100));
  root.style.setProperty('--appearance-chat-font-size', `${settings.chatFontSize}px`);
  root.classList.toggle('appearance-hide-chat-counter', !settings.showChatCounter);
  root.dataset.appearanceCheck = settings.checkStyle;
  root.dataset.appearanceWallpaper = settings.globalWallpaper;
  root.dataset.appearanceFont = settings.uiFont;
  root.style.setProperty('--appearance-ui-font', FONTS[settings.uiFont]);
  root.style.setProperty('--appearance-chat-font', FONTS[settings.chatFont]);
  root.dataset.appearanceHiddenTabs = JSON.stringify(settings.hiddenTabs);
  for (const tab of TABS) root.classList.toggle(`appearance-hide-tab-${tab.toLowerCase()}`, settings.hiddenTabs.includes(tab));
  window.dispatchEvent(new Event('rustgram-appearance-change'));
  void setAppIcon(settings.iconPack).catch(() => onIconError?.('The saved app icon could not be applied.'));
}

export function AppearancePanel({ settings, onSaved, onClose }: {
  settings: AppearanceSettings;
  onSaved: (settings: AppearanceSettings) => void;
  onClose: () => void;
}) {
  useLocale();
  const dialog = useRef<HTMLDialogElement>(null);
  const pending = useRef(false);
  const [draft, setDraft] = useState(settings);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [themeLink, setThemeLink] = useState('');
  useEffect(() => { setDraft(settings); }, [settings]);
  useEffect(() => {
    const element = dialog.current;
    const opener = document.activeElement;
    element?.showModal();
    return () => {
      element?.close();
      if (opener instanceof HTMLElement && opener.isConnected) opener.focus();
    };
  }, []);
  function update<K extends keyof AppearanceSettings>(key: K, value: AppearanceSettings[K]) {
    setDraft((current) => ({ ...current, [key]: value }));
    setError(''); setNotice('');
  }
  function savedAppearance(saved: AppearanceSettings, message: string) {
    applyAppearance(saved, setError);
    onSaved(saved);
    setDraft(saved);
    setNotice(message);
  }
  async function run(action: () => Promise<void>) {
    if (pending.current) return;
    pending.current = true;
    setBusy(true); setError(''); setNotice('');
    try { await action(); }
    catch (cause) { setError(toApiError(cause).message); }
    finally { pending.current = false; setBusy(false); }
  }
  function exportBackup() {
    return run(async () => {
      const path = await save({ defaultPath: 'rustgram-appearance.rustgram', filters: [{ name: t('RustGram appearance backup'), extensions: ['rustgram'] }] });
      if (typeof path !== 'string') return;
      await exportAppearanceSettings(path);
      setNotice('Encrypted appearance backup saved. It can be imported only by this Windows user.');
    });
  }
  function importBackup() {
    return run(async () => {
      const path = await open({ multiple: false, directory: false, filters: [{ name: t('RustGram appearance backup'), extensions: ['rustgram'] }] });
      if (typeof path !== 'string') return;
      savedAppearance(await importAppearanceSettings(path), 'Encrypted appearance backup imported.');
    });
  }
  function copyTheme() {
    return run(async () => {
      const link = await exportThemeLink();
      try { await navigator.clipboard.writeText(link); setNotice('Theme link copied.'); }
      catch { setError('Could not copy the theme link.'); }
    });
  }
  function importTheme() {
    if (!themeLink.trim()) { setError('Paste a RustGram theme link.'); return; }
    return run(async () => {
      try { savedAppearance(await importThemeLink(themeLink.trim()), 'Theme imported.'); }
      catch { setError('The theme link is invalid.'); }
    });
  }
  return <dialog ref={dialog} className="appearance-dialog" aria-labelledby="appearance-title" aria-describedby="appearance-description" aria-busy={busy}
    onCancel={(event) => { event.preventDefault(); if (!pending.current) onClose(); }}>
    <header className="appearance-header"><h2 id="appearance-title">{t('Appearance')}</h2><button type="button" className="secondary-button" disabled={busy} onClick={onClose}>{t('Close')}</button></header>
    <p id="appearance-description" className="field-hint">{t('Changes are applied locally and stored in the encrypted database.')}</p>
    <fieldset className="appearance-fields" disabled={busy}>
      <legend className="visually-hidden">{t('Appearance')}</legend>
      <div className="appearance-grid">
        <label>{t('Theme')}<select value={draft.theme} onChange={(event) => update('theme', event.target.value as AppearanceSettings['theme'])}>{['light', 'dark', 'system'].map((value) => <option key={value} value={value}>{t({ light: 'Light', dark: 'Dark', system: 'System' }[value]!)}</option>)}</select></label>
        <label>{t('Accent')}<select value={draft.accent} onChange={(event) => update('accent', event.target.value as AppearanceSettings['accent'])}>{Object.entries({ blue: 'Blue', teal: 'Teal', rose: 'Rose', amber: 'Amber' }).map(([value, label]) => <option key={value} value={value}>{t(label)}</option>)}</select></label>
        <label>{t('Interface scale')}<input type="range" min="80" max="140" step="5" value={draft.fontScale} aria-valuetext={formatNumber(draft.fontScale, { style: 'unit', unit: 'percent' })} onChange={(event) => update('fontScale', event.target.valueAsNumber)} /><output>{formatNumber(draft.fontScale, { style: 'unit', unit: 'percent' })}</output></label>
        <label>{t('Chat text size')}<input type="range" min="11" max="24" step="1" value={draft.chatFontSize} aria-valuetext={`${formatNumber(draft.chatFontSize)}px`} onChange={(event) => update('chatFontSize', event.target.valueAsNumber)} /><output>{formatNumber(draft.chatFontSize)}px</output></label>
        <label>{t('Bubbles')}<select value={draft.bubbleStyle} onChange={(event) => update('bubbleStyle', event.target.value as AppearanceSettings['bubbleStyle'])}><option value="rounded">{t('Rounded')}</option><option value="square">{t('Square')}</option></select></label>
        <label>{t('Sidebar density')}<select value={draft.sidebarDensity} onChange={(event) => update('sidebarDensity', event.target.value as AppearanceSettings['sidebarDensity'])}><option value="comfortable">{t('Comfortable')}</option><option value="compact">{t('Compact')}</option></select></label>
        {(['uiFont', 'chatFont'] as const).map((key) => <label key={key}>{t(key === 'uiFont' ? 'Interface font' : 'Chat font')}<select value={draft[key]} onChange={(event) => update(key, event.target.value as AppearanceSettings['uiFont'])}><option value="system">Segoe UI</option><option value="segoe">Segoe UI Variable</option><option value="serif">{t('Serif')}</option><option value="mono">{t('Monospace')}</option></select></label>)}
        <label>{t('Read checks')}<select value={draft.checkStyle} onChange={(event) => update('checkStyle', event.target.value as AppearanceSettings['checkStyle'])}><option value="text">{t('Text')}</option><option value="symbols">{t('Checkmarks')}</option></select></label>
        <label>{t('App icon')}<select value={draft.iconPack} onChange={(event) => update('iconPack', event.target.value as AppearanceSettings['iconPack'])}>{Object.entries({ classic: 'Classic', emerald: 'Emerald', amber: 'Amber' }).map(([value, label]) => <option key={value} value={value}>{t(label)}</option>)}</select></label>
        <label>{t('Global wallpaper')}<select value={draft.globalWallpaper} onChange={(event) => update('globalWallpaper', event.target.value as AppearanceSettings['globalWallpaper'])}>{Object.entries({ none: 'None', aurora: 'Aurora', dusk: 'Dusk', paper: 'Paper', dots: 'Dots', grid: 'Grid' }).map(([value, label]) => <option key={value} value={value}>{t(label)}</option>)}</select></label>
        <label>{t('Language')}<select value={draft.locale} onChange={(event) => update('locale', event.target.value as AppearanceSettings['locale'])}><option value="en" lang="en">English</option><option value="ar" lang="ar">العربية</option></select></label>
      </div>
      <div className="appearance-checks">
        <label className="check-label"><input type="checkbox" checked={draft.showChatCounter} onChange={(event) => update('showChatCounter', event.target.checked)} />{t('Show chat counters')}</label>
        <label className="check-label"><input type="checkbox" checked={draft.reducedMotion} onChange={(event) => update('reducedMotion', event.target.checked)} />{t('Reduce motion')}</label>
        <label className="check-label"><input type="checkbox" checked={draft.highContrast} onChange={(event) => update('highContrast', event.target.checked)} />{t('Higher contrast')}</label>
      </div>
      <fieldset className="appearance-navigation"><legend>{t('Navigation')}</legend><div className="appearance-checks">
        {TABS.map((tab) => <label key={tab} className="check-label"><input type="checkbox" checked={!draft.hiddenTabs.includes(tab)} onChange={(event) => {
          if (!event.target.checked && TABS.every((item) => item === tab || draft.hiddenTabs.includes(item))) { setError('At least one navigation tab must remain visible.'); return; }
          update('hiddenTabs', event.target.checked ? draft.hiddenTabs.filter((item) => item !== tab) : [...draft.hiddenTabs, tab]);
        }} />{t('Show {tab}', { tab: t(tab) })}</label>)}
      </div></fieldset>
    </fieldset>
    {error && <p className="appearance-error" role="alert" dir="auto">{t(error)}</p>}
    {notice && <p className="appearance-notice" role="status">{t(notice)}</p>}
    <div className="appearance-actions">
      <button type="button" className="primary-button" disabled={busy} onClick={() => void run(async () => savedAppearance(await setAppearanceSettings(draft), 'Appearance saved.'))}>{t(busy ? 'Saving…' : 'Apply')}</button>
      <button type="button" className="secondary-button" disabled={busy} onClick={() => void run(async () => savedAppearance(await setAppearanceSettings(DEFAULT_APPEARANCE_SETTINGS), 'Defaults restored.'))}>{t('Restore defaults')}</button>
      <button type="button" className="secondary-button" disabled={busy} onClick={() => void copyTheme()}>{t('Copy theme link')}</button>
      <button type="button" className="secondary-button" disabled={busy} onClick={() => void exportBackup()}>{t('Export encrypted backup…')}</button>
      <button type="button" className="secondary-button" disabled={busy} onClick={() => void run(async () => { await updateAppShortcut(draft.iconPack); setNotice('Start menu shortcut updated.'); })}>{t('Update Start menu shortcut')}</button>
      <button type="button" className="secondary-button" disabled={busy} onClick={() => void importBackup()}>{t('Import encrypted backup…')}</button>
    </div>
    <form className="appearance-theme-import" onSubmit={(event) => { event.preventDefault(); void importTheme(); }}>
      <label htmlFor="appearance-theme-link">{t('Theme link')}</label>
      <input id="appearance-theme-link" dir="ltr" value={themeLink} disabled={busy} maxLength={16401} placeholder="rustgram://theme/…" onChange={(event) => setThemeLink(event.target.value)} />
      <button type="submit" className="secondary-button" disabled={busy}>{t('Import theme link')}</button>
    </form>
    <p className="field-hint">{t('Backups are DPAPI-protected for the current Windows user, not portable across users or devices. Import replaces appearance settings only after full validation.')}</p>
  </dialog>;
}
