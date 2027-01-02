import { text as _tr, getLanguage } from "../i18n/runtime";
import type { Subscription } from '../api/contracts';
import type { SubscriptionView } from '../model';
import { ru } from '../i18n/ru';
import { appText as t } from '../i18n/app';

// The API uses the scale in payment::scale, including for non-ISO units.
function scale(currency: string) {
  return currency === 'XTR' ? 0 : ['BHD', 'KWD', 'OMR', 'JOD'].includes(currency) ? 3 : 2;
}
export function money(minor: number | null | undefined, currency: string): string {
  if (minor == null || !Number.isFinite(minor) || !currency) return t.unknown;
  return paymentMoney(String(minor / 10 ** scale(currency)), currency);
}
/** Display the provider's amount without converting currencies. */
export function paymentMoney(amount: string, currency: string): string {
  if (!amount?.trim() || !Number.isFinite(Number(amount)) || !currency) return t.unknown;
  const digits = Math.max(scale(currency), Math.min(20, amount.split('.')[1]?.length ?? 0));
  const options = { maximumFractionDigits: digits, minimumFractionDigits: 0 };
  if (currency === 'XTR' || currency === 'USDT') {
    return new Intl.NumberFormat(getLanguage(), options).format(Number(amount)) + (currency === 'XTR' ? ' ★' : ' USDT');
  }
  try { return new Intl.NumberFormat(getLanguage(), { ...options, style: 'currency', currency }).format(Number(amount)); }
  catch { return `${amount} ${currency}`; }
}
export function date(value: string | number | null | undefined): string {
  if (value == null) return t.unknown;
  const instant = utcDate(value);
  return Number.isNaN(instant.getTime()) ? t.unknown : instant.toLocaleDateString(getLanguage(), { day: 'numeric', month: 'short', year: 'numeric' });
}
function utcDate(value: string | number) {
  // Account history uses Unix seconds, device panels can return milliseconds.
  if (typeof value === 'number' || /^\d{10,13}$/.test(value)) {
    const timestamp = Number(value);
    return new Date(timestamp < 1e12 ? timestamp * 1000 : timestamp);
  }
  const normalized = value.replace(' ', 'T');
  return new Date(/T\d{2}:\d{2}:\d{2}(\.\d+)?$/.test(normalized) ? normalized + 'Z' : normalized);
}
function count(value: number) {
  return new Intl.NumberFormat(getLanguage(), { maximumFractionDigits: 2 }).format(value);
}
export function deviceLimit(value?: number | null) {
  return value == null || value < 0 ? t.unknown : value === 0 ? t.unlimited : count(value);
}
export function trafficLimit(gb?: number | null) {
  return gb == null || gb < 0 ? t.unknown : gb === 0 ? t.unlimited : bytes(gb * 1024 ** 3);
}
export function bytes(value: number | null): string {
  if (value == null || !Number.isFinite(value) || value < 0) return t.unknown;
  if (value === 0 || value >= 1024 ** 3) return count(value / 1024 ** 3) + _tr('format.1');
  const power = value >= 1024 ** 2 ? 2 : value >= 1024 ? 1 : 0;
  return new Intl.NumberFormat(getLanguage(), {
    style: 'unit', unit: ['byte', 'kilobyte', 'megabyte'][power], maximumFractionDigits: 2,
  }).format(value / 1024 ** power);
}
export function duration(value: number, unit: 'hour' | 'day' | 'month' = 'day') {
  if (!value && unit === 'day') return t.unlimited;
  const count = new Intl.NumberFormat(getLanguage()).format(value);
  if (unit === 'hour') return _tr('app.hourShort', { count });
  if (unit === 'month') return _tr('app.monthShort', { count });
  return _tr('Checkout.1', { p0: count, count: value });
}
export function subscriptionView(item: Subscription): SubscriptionView {
  const end = item.expires_at ? utcDate(item.expires_at) : null;
  const remainingMs = end && Number.isFinite(end.getTime()) ? end.getTime() - Date.now() : null;
  const days = remainingMs == null ? null : Math.ceil(remainingMs / 86400000);
  const special = item.state === 'awaiting_first_use' || item.state === 'state_unavailable' ? item.state : null;
  const state = special ?? (item.access_status === 'pending' ? 'pending' : item.state === 'unconfigured' ? 'unconfigured' : item.state === 'disabled' ? 'disabled' : item.state === 'exhausted' ? 'traffic' : item.state === 'expired' ? 'expired' : item.state !== 'active' ? 'unknown' : days != null && days > 0 && days <= 3 && !item.first_use_duration_ms ? 'expiring' : 'active');
  const used = item.traffic?.known ? item.traffic.used_bytes : null;
  const limit = item.traffic?.limit_bytes;
  const unlimited = !item.awaiting_activation && item.expires_at === null && !item.first_use_duration_ms && ['active', 'unconfigured', 'exhausted'].includes(item.state);
  const timedExpiry = item.first_use_duration_ms && end && days != null
    ? end.toLocaleString(getLanguage(), { dateStyle: 'medium', timeStyle: 'short' }) : null;
  const purchased = item.first_use_duration_ms ? duration(item.first_use_duration_ms / 3600000, 'hour') : null;
  return { id: String(item.id), name: item.name || `${t.subscription} ${item.id}`, plan: item.tariff_name ?? t.unknown,
    state, expiryLabel: unlimited || state === 'awaiting_first_use' ? ru.period : ru.expires,
    expires: item.awaiting_activation ? ru.status[state] : unlimited ? t.unlimited : state === 'awaiting_first_use' && purchased ? purchased : timedExpiry ?? date(item.expires_at),
    remaining: unlimited ? t.unlimited : state === 'awaiting_first_use' && purchased ? purchased : days == null || remainingMs == null ? t.unknown :
      item.first_use_duration_ms ? duration(Math.max(0, Math.ceil(remainingMs / 3600000)), 'hour') :
        _tr("Checkout.1", {p0: Math.max(0, days), count: Math.max(0, days)}),
    traffic: used == null && limit == null ? null : `${used == null ? '—' : bytes(used)} / ${limit == null ? '—' : limit === 0 ? '∞' : bytes(limit)}`,
    trafficPercent: used != null && used >= 0 && limit != null && limit > 0 ? Math.min(100, used / limit * 100) : null,
    devices: item.device_limit == null ? null : item.device_limit === 0 && item.devices_available ? '∞' : deviceLimit(item.device_limit) };
}
