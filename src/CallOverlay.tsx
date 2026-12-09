import { useEffect, useMemo, useRef, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { answerCall, endCall, getCallState, setCallMuted } from './callsApi';
import type { CallSnapshot } from './callsApi';
import { toApiError } from './api';
import { formatDateTime, t, useLocale } from './i18n';
import './calls.css';

const ACTIVE: CallSnapshot['phase'][] = ['requesting', 'ringing', 'connecting', 'active'];
const PHASE_LABEL: Record<string, string> = {
  requesting: 'Calling…', ringing: 'Ringing…', connecting: 'Connecting call…', active: 'In call',
};

export function CallOverlay({ accountId, onOpenChat }: { accountId: string; onOpenChat?: (userId: number) => void }) {
  useLocale();
  const [call, setCall] = useState<CallSnapshot | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [elapsed, setElapsed] = useState(0);
  const dismissed = useRef(false);
  useEffect(() => {
    let active = true;
    let stop: (() => void) | undefined;
    const accept = (snapshot: CallSnapshot) => {
      if (!active || snapshot.accountId !== accountId) return;
      dismissed.current = false;
      setCall(snapshot);
      setError(snapshot.error ?? '');
      if (snapshot.phase === 'idle') setElapsed(0);
    };
    void getCallState(accountId).then((snapshot) => { if (active) accept(snapshot); }).catch(() => undefined);
    void listen<CallSnapshot>('telegram://call', ({ payload }) => accept(payload)).then((unlisten) => { if (active) stop = unlisten; else unlisten(); }).catch(() => undefined);
    return () => { active = false; stop?.(); };
  }, [accountId]);
  useEffect(() => {
    if (call?.phase !== 'active' || !call.startedAt) { setElapsed(0); return; }
    const tick = () => setElapsed(Math.max(0, Math.floor(Date.now() / 1000) - call.startedAt!));
    tick();
    const timer = window.setInterval(tick, 1000);
    return () => window.clearInterval(timer);
  }, [call?.phase, call?.startedAt]);
  useEffect(() => {
    if (!call || ACTIVE.includes(call.phase) || call.phase === 'idle') return;
    const timer = window.setTimeout(() => { dismissed.current = true; setCall(null); }, 4000);
    return () => window.clearTimeout(timer);
  }, [call?.phase]);
  const visible = useMemo(() => Boolean(call && call.phase !== 'idle' && !dismissed.current), [call]);
  if (!visible) return null;
  const run = async (action: () => Promise<CallSnapshot>) => {
    if (busy) return;
    setBusy(true); setError('');
    try { setCall(await action()); }
    catch (cause) { setError(toApiError(cause).message); }
    finally { setBusy(false); }
  };
  const incoming = call!.direction === 'incoming' && call!.phase === 'ringing';
  return <section className="call-overlay" aria-live="polite" aria-label={t(call!.video ? 'Video call' : 'Voice call')}>
    <div className="call-card">
      <header className="call-header">
        <h2>{t(call!.video ? 'Video call' : 'Voice call')}</h2>
        <span className="call-phase">{t(PHASE_LABEL[call!.phase] ?? 'Call ended')}</span>
      </header>
      <p className="call-peer">
        {call!.userId ? t('Account {id}', { id: call!.userId }) : t('Telegram contact')}
        {call!.phase === 'active' && <> · {formatCallDuration(elapsed)}</>}
      </p>
      {call!.startedAt && call!.phase === 'active' && <p className="call-started">{t('Started {time}', { time: formatDateTime(new Date(call!.startedAt * 1000), { timeStyle: 'short' }) })}</p>}
      {error && <p className="call-error" role="alert">{t(error)}</p>}
      <div className="call-actions">
        {incoming ? <>
          <button type="button" className="call-accept" disabled={busy} onClick={() => void run(() => answerCall(accountId, false))}>{t('Answer')}</button>
          {call!.video && <button type="button" className="secondary-button" disabled={busy} onClick={() => void run(() => answerCall(accountId, true))}>{t('Answer with video')}</button>}
          <button type="button" className="call-decline" disabled={busy} onClick={() => void run(() => endCall(accountId))}>{t('Decline')}</button>
        </> : ACTIVE.includes(call!.phase) ? <>
          {call!.phase === 'active' && <button type="button" className="secondary-button" disabled={busy} onClick={() => void run(() => setCallMuted(accountId, !call!.muted))}>{t(call!.muted ? 'Unmute' : 'Mute')}</button>}
          {call!.userId && onOpenChat && <button type="button" className="secondary-button" disabled={busy} onClick={() => onOpenChat(call!.userId!)}>{t('Open chat')}</button>}
          <button type="button" className="call-decline" disabled={busy} onClick={() => void run(() => endCall(accountId))}>{t('Hang up')}</button>
        </> : <button type="button" className="secondary-button" onClick={() => setCall(null)}>{t('Dismiss')}</button>}
      </div>
    </div>
  </section>;
}

function formatCallDuration(seconds: number): string {
  const minutes = Math.floor(seconds / 60);
  return `${minutes}:${String(seconds % 60).padStart(2, '0')}`;
}
