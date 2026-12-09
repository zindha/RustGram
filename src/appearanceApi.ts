import { invoke, isTauri } from '@tauri-apps/api/core';
import type { ApiError } from './api';
import { toApiError } from './api';

export type ThemeMode = 'light' | 'dark' | 'system';
export type Accent = 'blue' | 'teal' | 'rose' | 'amber';
export type BubbleStyle = 'rounded' | 'square';
export type SidebarDensity = 'comfortable' | 'compact';
export interface AppearanceSettings {
  theme: ThemeMode;
  accent: Accent;
  fontScale: number;
  chatFontSize: number;
  bubbleStyle: BubbleStyle;
  sidebarDensity: SidebarDensity;
  showChatCounter: boolean;
  reducedMotion: boolean;
  highContrast: boolean;
  locale: 'en' | 'ar';
  uiFont: 'system' | 'segoe' | 'serif' | 'mono';
  chatFont: 'system' | 'segoe' | 'serif' | 'mono';
  checkStyle: 'text' | 'symbols';
  iconPack: 'classic' | 'emerald' | 'amber';
  globalWallpaper: 'none' | 'aurora' | 'dusk' | 'paper' | 'dots' | 'grid';
  hiddenTabs: string[];
}

export const DEFAULT_APPEARANCE_SETTINGS: AppearanceSettings = {
  theme: 'light', accent: 'blue', fontScale: 100, chatFontSize: 14,
  bubbleStyle: 'rounded', sidebarDensity: 'comfortable', showChatCounter: true,
  reducedMotion: false, highContrast: false, locale: 'en', uiFont: 'system',
  chatFont: 'system', checkStyle: 'text', iconPack: 'classic', globalWallpaper: 'none', hiddenTabs: [],
};

async function appearanceInvoke<T>(command: string, args: Record<string, unknown> = {}): Promise<T> {
  if (!isTauri()) throw { code: 'desktop_required', message: 'Open RustGram desktop to change appearance.' } satisfies ApiError;
  try { return await invoke<T>(command, args); }
  catch (cause: unknown) {
    throw typeof cause === 'string' ? { code: 'appearance_error', message: cause } : toApiError(cause);
  }
}

export const getAppearanceSettings = () => appearanceInvoke<AppearanceSettings>('get_appearance_settings');
export const setAppearanceSettings = (settings: AppearanceSettings) =>
  appearanceInvoke<AppearanceSettings>('set_appearance_settings', { settings });
export const exportAppearanceSettings = (path: string) => appearanceInvoke<void>('export_appearance_settings', { path });
export const importAppearanceSettings = (path: string) => appearanceInvoke<AppearanceSettings>('import_appearance_settings', { path });
export const exportThemeLink = () => appearanceInvoke<string>('export_theme_link');
export const importThemeLink = (link: string) => appearanceInvoke<AppearanceSettings>('import_theme_link', { link });
export const setAppIcon = (pack: string) => appearanceInvoke<void>('set_app_icon', { pack });
export const updateAppShortcut = (pack: string) => appearanceInvoke<void>('update_app_shortcut', { pack });
