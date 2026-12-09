import { invoke, isTauri } from '@tauri-apps/api/core';
import type { ApiError } from './api';
import { toApiError } from './api';

export type CallPhase = 'idle' | 'requesting' | 'ringing' | 'connecting' | 'active' | 'ended' | 'error';

export interface CallSnapshot {
  accountId: string;
  callId: number | null;
  userId: number | null;
  video: boolean;
  direction: 'incoming' | 'outgoing' | '';
  phase: CallPhase;
  muted: boolean;
  connection: 'closed' | 'connecting' | 'connected';
  error: string | null;
  startedAt: number | null;
}

async function callInvoke<T>(command: string, args: Record<string, unknown> = {}): Promise<T> {
  if (!isTauri()) throw { code: 'desktop_required', message: 'Open RustGram desktop to make calls.' } satisfies ApiError;
  try { return await invoke<T>(command, args); }
  catch (cause: unknown) {
    throw typeof cause === 'string' ? { code: 'call_error', message: cause } satisfies ApiError : toApiError(cause);
  }
}

export const getCallState = (accountId: string) => callInvoke<CallSnapshot>('get_call_state', { accountId });
export const startCall = (accountId: string, userId: number, video: boolean) =>
  callInvoke<CallSnapshot>('start_call', { accountId, userId, video });
export const answerCall = (accountId: string, video: boolean) =>
  callInvoke<CallSnapshot>('answer_call', { accountId, video });
export const endCall = (accountId: string) => callInvoke<CallSnapshot>('end_call', { accountId });
export const setCallMuted = (accountId: string, muted: boolean) =>
  callInvoke<CallSnapshot>('set_call_muted', { accountId, muted });
