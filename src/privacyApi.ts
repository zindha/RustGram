import { invoke, isTauri } from '@tauri-apps/api/core';
import type { ApiError } from './api';
import { toApiError } from './api';

export type PrivacyKey =
  | 'lastSeen' | 'profilePhoto' | 'phoneNumber' | 'addedByPhone' | 'forwards'
  | 'phoneCall' | 'phoneP2P' | 'chatInvite' | 'voiceMessages' | 'bio'
  | 'birthday' | 'gifts' | 'noPaidMessages' | 'savedMusic';
export type PrivacyRuleKind =
  | 'allowAll' | 'allowContacts' | 'allowCloseFriends' | 'allowPremium' | 'allowBots'
  | 'allowUsers' | 'allowChatMembers' | 'disallowAll' | 'disallowContacts'
  | 'disallowBots' | 'disallowUsers' | 'disallowChatMembers';
export interface PrivacyRuleDto { kind: PrivacyRuleKind; users?: string[]; chats?: string[] }
export interface PrivacySetting { key: PrivacyKey; rules: PrivacyRuleDto[] }
export interface GhostSettings { hideReadReceipts: boolean; hideTyping: boolean; hideOnline: boolean }
export interface ProxySettings { enabled: boolean; link: string }
export interface ProxyStatus { enabled: boolean; scheme: string; host: string; port: number }
export interface Diagnostics { accountId: string; connection: string; proxy: ProxyStatus | null }
export interface AppLockStatus { enabled: boolean; locked: boolean; autoLockSeconds: number; lockOnMinimize: boolean }

async function privacyInvoke<T>(command: string, args: Record<string, unknown> = {}): Promise<T> {
  if (!isTauri()) throw { code: 'desktop_required', message: 'Open RustGram desktop to use privacy controls.' } satisfies ApiError;
  try { return await invoke<T>(command, args); }
  catch (cause: unknown) {
    throw typeof cause === 'string' ? { code: 'privacy_error', message: cause } : toApiError(cause);
  }
}

export const getPrivacySetting = (accountId: string, key: PrivacyKey) => privacyInvoke<PrivacySetting>('get_account_privacy_setting', { accountId, key });
export const getAllPrivacySettings = (accountId: string) => privacyInvoke<PrivacySetting[]>('get_all_account_privacy_settings', { accountId });
export const setPrivacySetting = (accountId: string, key: PrivacyKey, rules: PrivacyRuleDto[]) =>
  privacyInvoke<PrivacySetting>('set_account_privacy_setting', { accountId, key, rules });
export const getGhostSettings = (accountId: string) => privacyInvoke<GhostSettings>('get_ghost_settings', { accountId });
export const setGhostSettings = (accountId: string, settings: GhostSettings) =>
  privacyInvoke<GhostSettings>('set_ghost_settings', { accountId, settings });
export const getProxySettings = () => privacyInvoke<ProxySettings>('get_proxy_settings');
export const setProxySettings = (link: string | null) => privacyInvoke<ProxySettings>('set_proxy_settings', { link });
export const getProxyStatus = () => privacyInvoke<ProxyStatus | null>('get_proxy_status');
export const getConnectionDiagnostics = (accountId: string) => privacyInvoke<Diagnostics>('get_connection_diagnostics', { accountId });
export const getAppLockStatus = () => privacyInvoke<AppLockStatus>('get_app_lock_status');
export const setAppLock = (passcode: string, autoLockSeconds: number, lockOnMinimize: boolean) =>
  privacyInvoke<AppLockStatus>('set_app_lock', { passcode, autoLockSeconds, lockOnMinimize });
export const disableAppLock = (passcode: string) => privacyInvoke<AppLockStatus>('disable_app_lock', { passcode });
export const unlockApp = (passcode: string) => privacyInvoke<boolean>('unlock_app', { passcode });
export const lockApp = () => privacyInvoke<AppLockStatus>('lock_app');
