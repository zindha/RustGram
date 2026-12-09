import { useSyncExternalStore } from 'react';
import { messages, plurals } from './locales/ar';

export type Locale = 'en' | 'ar';
type Values = Record<string, string | number>;
let locale: Locale = 'en';
let numbers = new Intl.NumberFormat(locale);
let rules = new Intl.PluralRules(locale);
const listeners = new Set<() => void>();

export function getLocale(): Locale { return locale; }
export function setLocale(next: Locale) {
  document.documentElement.lang = next;
  document.documentElement.dir = next === 'ar' ? 'rtl' : 'ltr';
  if (locale === next) return;
  locale = next;
  numbers = new Intl.NumberFormat(next);
  rules = new Intl.PluralRules(next);
  for (const listener of listeners) listener();
}
function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}
export function useLocale(): Locale { return useSyncExternalStore(subscribe, getLocale); }

function interpolate(message: string, values?: Values): string {
  if (!values) return message;
  return message.replace(/\{(\w+)\}/g, (token, name: string) => {
    const value = values[name];
    return value === undefined ? token : typeof value === 'number' ? numbers.format(value) : `\u2068${value}\u2069`;
  });
}
export function t(source: string, values?: Values): string {
  return interpolate(locale === 'ar' ? messages[source] ?? source : source, values);
}
export function plural(one: string, other: string, count: number, values?: Values): string {
  const category = rules.select(count);
  const message = locale === 'ar' ? plurals[other]?.[category] ?? messages[other] ?? other : category === 'one' ? one : other;
  return interpolate(message, { ...values, count });
}
export function formatNumber(value: number, options?: Intl.NumberFormatOptions): string {
  return options ? new Intl.NumberFormat(locale, options).format(value) : numbers.format(value);
}
export function formatDateTime(value: Date, options?: Intl.DateTimeFormatOptions): string {
  return new Intl.DateTimeFormat(locale, options ?? { dateStyle: 'medium', timeStyle: 'short' }).format(value);
}
