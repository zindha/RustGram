import { t, plural, formatNumber } from './i18n';
import { useEffect, useRef, useState } from 'react';
import { open } from '@tauri-apps/plugin-dialog';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { listen } from '@tauri-apps/api/event';
import { cancelOutbox, desktopAvailable, listOutbox, retryOutbox, toApiError } from './api';
import type { ApiError, ConversationEvent, MessageFormat, OutboxItem } from './api';
import { getMediaSettings, queueMedia, stageMedia, stageMediaBytes } from './mediaApi';
import type { MediaAsset, MediaKind, MediaQuality, UploadProgress } from './mediaApi';
import { MediaPicker } from './MediaLibrary';
import { startMediaCapture } from './mediaCapture';
import type { CaptureKind, CaptureResult, MediaCaptureSession } from './mediaCapture';
import './media-composer.css';
import { MediaAssetView, mediaKindLabel } from './MessageMedia';

interface ComposerProps {
  accountId: string; chatId: string; caption: string; format: MessageFormat;
  replyToId: number | null; silent: boolean;
  onQueued: (item: OutboxItem) => void; onError: (error: ApiError) => void;
  onInsertEmoji: (emoji: string) => void;
}
interface Intent {
  clientId: string; assets: MediaAsset[]; caption: string; format: MessageFormat;
  replyToId: number | null; silent: boolean;
}
// An uncertain IPC response must not create a second send, even after switching chats.
// Only immutable pending intents are kept in memory; never browser storage.
const pendingIntents = new Map<string, Intent>();
const maxPasteBytes = 64 * 1024 * 1024;

function sizeLabel(size: number) { return t('{size} MB', { size: formatNumber(size / (1024 * 1024), { maximumFractionDigits: 1 }) }); }
function durationLabel(seconds: number) { return `${formatNumber(Math.floor(seconds / 60), { useGrouping: false })}:${formatNumber(Math.floor(seconds % 60), { minimumIntegerDigits: 2, useGrouping: false })}`; }
function captureError(cause: unknown): ApiError {
  if (cause instanceof DOMException) {
    if (cause.name === 'NotAllowedError' || cause.name === 'SecurityError') return { code: 'media_permission', message: 'Microphone/camera access was denied. Allow access in Windows Privacy & security settings, then try again.' };
    if (cause.name === 'NotFoundError') return { code: 'media_device_missing', message: 'No microphone/camera was found. Connect a device, then try again.' };
    return { code: 'media_device', message: 'The microphone/camera could not start. Close other apps using the device and try again.' };
  }
  return { code: 'media_capture', message: cause instanceof Error ? cause.message : 'Recording failed. Check your microphone/camera and try again.' };
}
function inferKind(name: string, mime = ''): MediaKind {
  if (mime.startsWith('image/') || /\.(jpe?g|png|webp|heic|bmp)$/i.test(name)) return 'photo';
  if (mime.startsWith('video/') || /\.(mp4|mov|mkv|webm|avi)$/i.test(name)) return 'video';
  if (mime.startsWith('audio/') || /\.(mp3|m4a|wav|ogg|flac|opus)$/i.test(name)) return 'audio';
  return 'document';
}
function groupingError(assets: MediaAsset[]): string | null {
  if (assets.length > 10) return 'Choose at most 10 attachments per message.';
  if (assets.length <= 1) return null;
  if (assets.every((asset) => asset.kind === 'photo' || asset.kind === 'video')) return null;
  if (assets.every((asset) => asset.kind === 'document')) return null;
  if (assets.every((asset) => asset.kind === 'audio')) return null;
  return 'Albums may mix photos and videos, or contain only documents or only audio. Send voice, round video, stickers and GIFs individually.';
}

function AssetPreview({ accountId, asset }: { accountId: string; asset: MediaAsset }) {
  return <div className={`media-asset-preview media-asset-${asset.kind}`}>
    {asset.kind !== 'document' && <MediaAssetView accountId={accountId} asset={asset} compact />}
    <span className="media-asset-name"><bdi>{asset.name}</bdi></span>
    <small>{mediaKindLabel(asset.kind)} · {sizeLabel(asset.size)}{asset.duration > 0 ? ` · ${durationLabel(asset.duration)}` : ''}</small>
  </div>;
}

export function MediaComposer(props: ComposerProps) {
  return <ComposerSession key={`${props.accountId}:${props.chatId}`} {...props} />;
}

function ComposerSession({ accountId, chatId, caption: seedCaption, format: seedFormat, replyToId, silent, onQueued, onError, onInsertEmoji }: ComposerProps) {
  const intentKey = JSON.stringify([accountId, chatId]);
  const initialIntent = pendingIntents.get(intentKey);
  const [assets, setAssets] = useState<MediaAsset[]>(initialIntent?.assets ?? []);
  const [caption, setCaption] = useState(initialIntent?.caption ?? seedCaption);
  const [format, setFormat] = useState<MessageFormat>(initialIntent?.format ?? seedFormat);
  const [intent, setIntent] = useState<Intent | undefined>(initialIntent);
  const [quality, setQuality] = useState<MediaQuality>('balanced');
  const [photoQuality, setPhotoQuality] = useState<MediaQuality>('balanced');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [picker, setPicker] = useState(false);
  const [items, setItems] = useState<OutboxItem[]>([]);
  const [progress, setProgress] = useState<Record<string, Record<string, UploadProgress>>>({});
  const [actionIds, setActionIds] = useState<Set<string>>(new Set());
  const [captureKind, setCaptureKind] = useState<CaptureKind | null>(null);
  const [recording, setRecording] = useState(false);
  const [capturePending, setCapturePending] = useState(false);
  const [capture, setCapture] = useState<CaptureResult | null>(null);
  const [captureUrl, setCaptureUrl] = useState('');
  const [duration, setDuration] = useState(0);
  const root = useRef<HTMLDivElement>(null);
  const video = useRef<HTMLVideoElement>(null);
  const waveform = useRef<HTMLCanvasElement>(null);
  const session = useRef<MediaCaptureSession | null>(null);
  const captureController = useRef<AbortController | null>(null);
  const alive = useRef(true);
  const operation = useRef(false);
  const current = useRef({ assets, intent, captureKind });
  current.current = { assets, intent, captureKind };
  const callbacks = useRef({ onError, onQueued }); callbacks.current = { onError, onQueued };
  const locked = busy || !!intent || !!captureKind;
  const illegal = groupingError(assets);

  function fail(cause: unknown) {
    if (!alive.current) return;
    const failure = toApiError(cause);
    setError(failure.message); callbacks.current.onError(failure);
  }
  function merge(next: OutboxItem[]) {
    setItems((old) => {
      const map = new Map(old.map((item) => [item.clientId, item]));
      for (const item of next) {
        if (item.accountId !== accountId || item.chatId !== chatId) continue;
        if ((map.get(item.clientId)?.revision ?? -1) <= item.revision) map.set(item.clientId, item);
      }
      return [...map.values()].sort((a, b) => b.sequence - a.sequence);
    });
  }
  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; captureController.current?.abort(); session.current?.discard(); session.current = null; };
  }, []);
  useEffect(() => {
    if (assets.length === 0 && !intent) { setCaption(seedCaption); setFormat(seedFormat); }
  }, [seedCaption, seedFormat, assets.length, intent]);
  useEffect(() => {
    let active = true;
    void getMediaSettings(accountId).then((settings) => {
      if (!active) return;
      setQuality(settings.videoQuality as MediaQuality); setPhotoQuality(settings.photoQuality as MediaQuality);
    }).catch((cause) => { if (active) fail(cause); });
    return () => { active = false; };
  }, [accountId]);
  useEffect(() => {
    if (!capture) { setCaptureUrl(''); return; }
    const url = URL.createObjectURL(capture.blob); setCaptureUrl(url);
    return () => URL.revokeObjectURL(url);
  }, [capture]);
  useEffect(() => {
    if (video.current) video.current.srcObject = recording ? session.current?.stream ?? null : null;
    return () => { if (video.current) video.current.srcObject = null; };
  }, [recording, captureKind]);
  useEffect(() => {
    if (!recording) return;
    const start = performance.now();
    const timer = window.setInterval(() => {
      const elapsed = (performance.now() - start) / 1000;
      setDuration(elapsed);
      if (captureKind === 'round' && elapsed >= 60) void stopCapture();
    }, 200);
    return () => clearInterval(timer);
  }, [recording, captureKind]);
  useEffect(() => {
    if (!desktopAvailable) return;
    let active = true;
    const stops: (() => void)[] = [];
    const attach = async () => {
      try {
        const stop = await listen<ConversationEvent>('telegram://conversation', ({ payload }) => {
          if (active && payload.accountId === accountId && payload.change.kind === 'outbox') merge(payload.change.items);
        });
        if (!active) { stop(); return; } stops.push(stop);
        const uploadStop = await listen<UploadProgress>('telegram://upload', ({ payload }) => {
          if (!active || payload.accountId !== accountId) return;
          setProgress((old) => ({ ...old, [payload.clientId]: { ...old[payload.clientId], [payload.assetId]: payload } }));
        });
        if (!active) { uploadStop(); return; } stops.push(uploadStop);
        const snapshot = await listOutbox(accountId);
        if (active) merge(snapshot);
      } catch (cause) { if (active) fail(cause); }
    };
    void attach();
    return () => { active = false; stops.forEach((stop) => stop()); };
  }, [accountId, chatId]);

  async function importAttachments(sources: (string | File)[], forceKind?: MediaKind) {
    if (!alive.current || operation.current || current.current.intent || current.current.captureKind) return;
    if (sources.length + current.current.assets.length > 10) { setError('Choose at most 10 attachments per message.'); return; }
    operation.current = true; setBusy(true); setError(''); setNotice('Preparing encrypted attachments…');
    try {
      for (const source of sources) {
        const name = typeof source === 'string' ? source.split(/[\\/]/).pop() ?? 'attachment' : source.name;
        const kind = forceKind ?? inferKind(name, typeof source === 'string' ? '' : source.type);
        const selectedQuality = kind === 'photo' ? photoQuality : kind === 'video' ? quality : 'original';
        let asset: MediaAsset;
        if (typeof source === 'string') asset = await stageMedia(accountId, source, kind, selectedQuality);
        else {
          if (source.size > maxPasteBytes) throw { code: 'media_too_large', message: t('{name} exceeds the 64 MB clipboard limit. Use Attach to select it from disk instead.', { name: `⁨${name}⁩` }) } satisfies ApiError;
          const bytes = new Uint8Array(await source.arrayBuffer());
          if (!alive.current) return;
          asset = await stageMediaBytes(accountId, name, source.type || 'application/octet-stream', kind, selectedQuality, bytes);
        }
        if (!alive.current) return;
        setAssets((old) => [...old, asset]);
      }
      if (alive.current) setNotice('Attachments prepared. Review the caption, then send.');
    } catch (cause) { fail(cause); }
    finally { operation.current = false; if (alive.current) setBusy(false); }
  }
  const importRef = useRef(importAttachments); importRef.current = importAttachments;
  useEffect(() => {
    const pasted = (event: ClipboardEvent) => {
      const target = event.target;
      if (!(target instanceof Element) || !target.closest('.composer, .media-composer')) return;
      const files = Array.from(event.clipboardData?.files ?? []);
      if (!files.length || operation.current || current.current.intent || current.current.captureKind) return;
      event.preventDefault(); void importRef.current(files);
    };
    document.addEventListener('paste', pasted);
    let active = true;
    let unlisten: (() => void) | undefined;
    if (desktopAvailable) void getCurrentWindow().onDragDropEvent(({ payload }) => {
      if (!active || payload.type !== 'drop' || document.querySelector('dialog[open]')) return;
      void getCurrentWindow().scaleFactor().then((scale) => {
        if (!active) return;
        const bounds = root.current?.closest('.message-panel')?.getBoundingClientRect() ?? root.current?.getBoundingClientRect();
        const x = payload.position.x / scale;
        const y = payload.position.y / scale;
        if (bounds && x >= bounds.left && x <= bounds.right && y >= bounds.top && y <= bounds.bottom) void importRef.current(payload.paths);
      }).catch(fail);
    }).then((stop) => { if (active) unlisten = stop; else stop(); }).catch(fail);
    return () => { active = false; document.removeEventListener('paste', pasted); unlisten?.(); };
  }, []);

  async function pick(kind: 'photo' | 'video' | 'document' | 'audio') {
    if (locked || operation.current) return;
    try {
      const filters = kind === 'photo' ? [{ name: t("Photos"), extensions: ['jpg', 'jpeg', 'png', 'webp', 'heic', 'bmp'] }] : kind === 'video' ? [{ name: t("Videos"), extensions: ['mp4', 'mov', 'webm', 'mkv', 'avi'] }] : kind === 'audio' ? [{ name: t("Audio"), extensions: ['mp3', 'm4a', 'ogg', 'wav', 'flac', 'opus'] }] : undefined;
      const paths = await open({ multiple: true, directory: false, title: t(({ photo: 'Attach photo', video: 'Attach video', document: 'Attach document', audio: 'Attach audio' })[kind]), filters });
      if (paths && alive.current) await importAttachments(typeof paths === 'string' ? [paths] : paths, kind);
    } catch (cause) { fail(cause); }
  }
  function discardCapture() {
    captureController.current?.abort(); captureController.current = null;
    session.current?.discard(); session.current = null;
    setCapture(null); setCaptureKind(null); setRecording(false); setCapturePending(false); setDuration(0);
  }
  async function startCapture() {
    if (!captureKind || capturePending || recording) return;
    const controller = new AbortController(); captureController.current = controller;
    setCapturePending(true); setError(''); setCapture(null);
    try {
      const next = await startMediaCapture(captureKind, controller.signal, waveform.current);
      if (!alive.current || controller.signal.aborted) { next.discard(); return; }
      session.current = next; setDuration(0); setRecording(true);
      void next.finished.then((result) => {
        if (!alive.current || controller.signal.aborted || controller !== captureController.current) return;
        session.current = null; setRecording(false); setCapture(result); setDuration(result.duration);
      }).catch((cause) => {
        if (!alive.current || controller.signal.aborted || controller !== captureController.current) return;
        session.current = null; setRecording(false); setCapturePending(false); fail(captureError(cause));
      });
    } catch (cause) {
      if (!controller.signal.aborted) fail(captureError(cause));
    } finally { if (alive.current && !controller.signal.aborted) setCapturePending(false); }
  }
  async function stopCapture() {
    const active = session.current;
    if (!active) return;
    const controller = captureController.current;
    session.current = null; setRecording(false); setCapturePending(true);
    try {
      const result = await active.stop();
      if (alive.current && controller === captureController.current && !controller?.signal.aborted) { setCapture(result); setDuration(result.duration); }
    } catch { /* The session.finished handler reports recording failures once. */ }
    finally { if (alive.current && controller === captureController.current && !controller?.signal.aborted) setCapturePending(false); }
  }
  async function prepareCapture() {
    if (!capture || operation.current) return;
    operation.current = true; setBusy(true); setError('');
    try {
      const extension = capture.blob.type.includes('mp4') ? 'mp4' : capture.blob.type.includes('ogg') ? 'ogg' : 'webm';
      const bytes = new Uint8Array(await capture.blob.arrayBuffer());
      if (!alive.current) return;
      const asset = await stageMediaBytes(accountId, `${capture.kind}-${Date.now()}.${extension}`, capture.blob.type, capture.kind, 'original', bytes);
      if (!alive.current) return;
      setAssets([asset]); discardCapture(); setNotice('Recording prepared. Review the caption, then send.');
    } catch (cause) { fail(cause); }
    finally { operation.current = false; if (alive.current) setBusy(false); }
  }
  async function submit() {
    if (operation.current || !assets.length || illegal || captureKind) return;
    const saved = intent ?? { clientId: crypto.randomUUID(), assets: [...assets], caption, format, replyToId, silent };
    pendingIntents.set(intentKey, saved); setIntent(saved);
    operation.current = true; setBusy(true); setError('');
    try {
      const item = await queueMedia(accountId, chatId, saved.clientId, saved.assets.map((asset) => asset.id), saved.caption, saved.format, saved.replyToId, saved.silent);
      pendingIntents.delete(intentKey);
      if (!alive.current) return;
      merge([item]); callbacks.current.onQueued(item); setIntent(undefined);
      if (item.state !== 'cancelled') { setAssets([]); setCaption(''); setPicker(false); }
      setNotice(item.state === 'sent' ? 'Delivery confirmed.' : item.state === 'cancelled' ? 'This saved send was cancelled. Attachments are unchanged.' : 'Saved to outbox. Delivery is not yet confirmed.');
    } catch (cause) {
      const failure = toApiError(cause);
      const rejectedBeforeEnqueue = ['invalid_media', 'invalid_message', 'invalid_format', 'invalid_queue_identity', 'invalid_chat_id'].includes(failure.code);
      if (rejectedBeforeEnqueue) pendingIntents.delete(intentKey);
      fail(failure);
      if (alive.current) {
        if (rejectedBeforeEnqueue) setIntent(undefined);
        setNotice(rejectedBeforeEnqueue ? 'Nothing was queued. Correct the caption or attachments, then send again.' : 'Queue confirmation is uncertain. Retry confirmation with the same immutable send, or cancel it.');
      }
    }
    finally { operation.current = false; if (alive.current) setBusy(false); }
  }
  async function updateOutbox(clientId: string, action: 'retry' | 'cancel') {
    if (actionIds.has(clientId)) return;
    setActionIds((old) => new Set(old).add(clientId)); setError('');
    try {
      const item = await (action === 'retry' ? retryOutbox(accountId, clientId) : cancelOutbox(accountId, clientId));
      if (!alive.current) return;
      merge([item]); callbacks.current.onQueued(item);
      if (intent?.clientId === clientId && (item.state === 'cancelled' || item.state === 'sent')) {
        pendingIntents.delete(intentKey); setIntent(undefined);
        if (item.state === 'sent') setAssets([]);
      }
    } catch (cause) { fail(cause); }
    finally { if (alive.current) setActionIds((old) => { const next = new Set(old); next.delete(clientId); return next; }); }
  }

  return <div className="media-composer" role="region" ref={root} aria-label={t("Media attachments")}>
    <div className="media-toolbar" role="group" aria-label={t("Attach media")}>
      <button type="button" disabled={locked} onClick={() => void pick('photo')}>{t("Photo")}</button>
      <button type="button" disabled={locked} onClick={() => void pick('video')}>{t("Video")}</button>
      <button type="button" disabled={locked} onClick={() => void pick('document')}>{t("Document")}</button>
      <button type="button" disabled={locked} onClick={() => void pick('audio')}>{t("Audio")}</button>
      <button type="button" disabled={locked || assets.length > 0} onClick={() => { setCaptureKind('voice'); setError(''); }}>{t("Record voice")}</button>
      <button type="button" disabled={locked || assets.length > 0} onClick={() => { setCaptureKind('round'); setError(''); }}>{t("Round video")}</button>
      <button type="button" disabled={locked} aria-expanded={picker} onClick={() => setPicker(!picker)}>{t("Emoji, stickers & GIFs")}</button>
    </div>
    <div className="media-quality">
      <label>{t("Photo quality")} <select value={photoQuality} disabled={locked} onChange={(event) => setPhotoQuality(event.target.value as MediaQuality)}>{['original', 'high', 'balanced', 'small'].map((value) => <option key={value} value={value}>{t(({ original: 'Original', high: 'High', balanced: 'Balanced', small: 'Small' } as Record<string, string>)[value])}</option>)}</select></label>
      <label>{t("Video quality")} <select value={quality} disabled={locked} onChange={(event) => setQuality(event.target.value as MediaQuality)}>{['original', 'high', 'balanced', 'small'].map((value) => <option key={value} value={value}>{t(({ original: 'Original', high: 'High', balanced: 'Balanced', small: 'Small' } as Record<string, string>)[value])}</option>)}</select></label>
      <small>{t("Applied to newly attached files. Paste files or drop them into this chat.")}</small>
    </div>
    {picker && <MediaPicker accountId={accountId} onInsertEmoji={onInsertEmoji} onChoose={(asset) => {
      if (locked || assets.length >= 10) return;
      setAssets((old) => [...old, asset]); setPicker(false);
    }} />}
    {captureKind && <section className="media-capture" aria-label={captureKind === 'voice' ? t("Voice recording") : t("Round video recording")}>
      <h3>{captureKind === 'voice' ? t("Voice message") : t("Round video message")}</h3>
      {captureKind === 'round' && !capture && <video className="media-round-live" ref={video} autoPlay muted playsInline aria-label={t("Live camera preview")} />}
      <canvas ref={waveform} width={440} height={64} aria-label={t("Live microphone waveform")} />
      <output aria-live="off">{durationLabel(duration)}{` · ${t(recording ? 'Recording' : capturePending ? 'Preparing…' : capture ? 'Ready to review' : 'Not recording')}`}{captureKind === 'round' ? ` · ${t('60 second maximum')}` : ''}</output>
      {captureUrl && (captureKind === 'round' ? <video className="media-round-playback" src={captureUrl} controls playsInline aria-label={t("Round video message")} /> : <audio src={captureUrl} controls aria-label={t("Voice message playback and seeking")} />)}
      <div className="media-actions">
        {!recording && !capture && <button type="button" disabled={capturePending} onClick={() => void startCapture()}>{t("Start recording")}</button>}
        {recording && <button type="button" onClick={() => void stopCapture()}>{t("Stop recording")}</button>}
        {capture && <button type="button" disabled={busy} onClick={() => void prepareCapture()}>{t("Use recording")}</button>}
        <button type="button" disabled={busy} onClick={discardCapture}>{t("Discard recording")}</button>
      </div>
      <small>{t("Nothing is sent until you choose Send attachments.")}</small>
    </section>}
    {assets.length > 0 && <section className="media-draft" aria-label={t("Review attachments")} aria-busy={busy}>
      <h3>{assets.length === 1 ? t("Review attachment") : plural('Review album · {count} file', 'Review album · {count} files', assets.length)}</h3>
      <ol className="media-preview-list">{assets.map((asset, index) => <li key={`${asset.id}:${index}`}><AssetPreview accountId={accountId} asset={asset} /><button type="button" disabled={locked} aria-label={t("Remove {name}", { name: `⁨${asset.name}⁩` })} onClick={() => setAssets((old) => old.filter((_, position) => position !== index))}>{t("Remove")}</button></li>)}</ol>
      {illegal && <p dir="auto" role="alert" className="media-error">{t(illegal)}</p>}
      <label className="media-caption">{t("Caption")}<textarea dir="auto" value={caption} disabled={busy || !!intent} rows={3} maxLength={1024} onChange={(event) => setCaption(event.target.value)} /></label>
      <label>{t("Caption format")} <select value={format} disabled={busy || !!intent} onChange={(event) => setFormat(event.target.value as MessageFormat)}><option value="plain">{t("Plain text")}</option><option value="markdown">{t("Markdown")}</option></select></label>
      <div className="media-actions">
        <button type="button" className="primary-button" disabled={busy || !!illegal || !!captureKind} onClick={() => void submit()}>{busy ? t("Preparing…") : intent ? t("Retry queue confirmation") : assets.length > 1 ? t("Send album") : t("Send attachment")}</button>
        {intent ? <button type="button" disabled={busy || actionIds.has(intent.clientId)} onClick={() => void updateOutbox(intent.clientId, 'cancel')}>{t("Cancel saved send")}</button> : <button type="button" disabled={busy} onClick={() => { setAssets([]); setError(''); setNotice('Attachments discarded.'); }}>{t("Discard attachments")}</button>}
      </div>
      {intent && <small>{t("This send is locked until confirmed or cancelled, so retry cannot create a duplicate.")}</small>}
    </section>}
    {error && <p className="media-error" dir="auto" role="alert">{t(error)}</p>}
    {notice && <p className="media-notice" role="status">{t(notice)}</p>}
    {items.filter((item) => (item.media?.length ?? 0) > 0).length > 0 && <details className="media-outbox"><summary>{t("Media outbox")}</summary><ul>{items.filter((item) => (item.media?.length ?? 0) > 0).map((item) => {
      const parts = Object.values(progress[item.clientId] ?? {});
      const uploaded = parts.reduce((sum, part) => sum + part.uploadedBytes, 0);
      const total = parts.reduce((sum, part) => sum + part.totalBytes, 0);
      return <li key={item.clientId}><div><strong><bdi>{item.text || t("Media message")}</bdi></strong><span>{item.state === 'sent' ? t("Delivery confirmed") : item.state === 'uncertain' ? t("Delivery uncertain — do not resend as a new message") : t(({ queued: 'Queued', sending: 'Sending', failed: 'Failed', cancelled: 'Cancelled', sent: 'Delivery confirmed', uncertain: 'Delivery uncertain' })[item.state])}</span>
        {total > 0 && ['queued', 'sending', 'uncertain'].includes(item.state) && <><progress value={uploaded} max={total} aria-label={t("Bytes uploaded")} /><small>{t('{uploaded} / {total} uploaded', { uploaded: sizeLabel(uploaded), total: sizeLabel(total) })} · {t(item.state === 'sending' ? 'Awaiting delivery confirmation' : item.state === 'uncertain' ? 'Delivery uncertain' : 'Preparing media')}</small></>}
        {item.errorMessage && <small dir="auto">{t(item.errorMessage)}</small>}</div>
        {item.canRetry && <button type="button" disabled={actionIds.has(item.clientId)} onClick={() => void updateOutbox(item.clientId, 'retry')}>{t("Retry")}</button>}
        {item.canCancel && <button type="button" disabled={actionIds.has(item.clientId)} onClick={() => void updateOutbox(item.clientId, 'cancel')}>{t("Cancel")}</button>}
      </li>;
    })}</ul></details>}
  </div>;
}
