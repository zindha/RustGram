import { t, plural, formatNumber } from './i18n';
import { useEffect, useRef, useState } from 'react';
import type { RefObject } from 'react';
import type { AnimationItem } from 'lottie-web';
import { open } from '@tauri-apps/plugin-dialog';
import { assetBlob, cacheMessageMedia, getMessageMedia, setChatWallpaper } from './mediaApi';
import type { MediaAsset, MessageMedia } from './mediaApi';
import { startDocumentDownload, toApiError, transcribeAudio } from './api';
import './media-library.css';

export function mediaSize(bytes: number) {
  return bytes < 1024 * 1024 ? t('{size} KB', { size: formatNumber(Math.ceil(bytes / 1024)) }) : t('{size} MB', { size: formatNumber(bytes / (1024 * 1024), { minimumFractionDigits: 1, maximumFractionDigits: 1 }) });
}

const MEDIA_KIND_LABELS: Record<string, string> = { photo: 'Photo', video: 'Video', document: 'Document', audio: 'Audio', voice: 'Voice message', round: 'Round video', sticker: 'Sticker', animation: 'GIF' };
export function mediaKindLabel(kind: string): string { return t(MEDIA_KIND_LABELS[kind] ?? kind); }

const INLINE_MEDIA_LIMIT = 32 * 1024 * 1024;

function useMediaVisible<T extends HTMLElement>(ref: RefObject<T | null>) {
  const [visible, setVisible] = useState(false);
  useEffect(() => {
    const node = ref.current;
    if (!node) return;
    if (!('IntersectionObserver' in window)) { setVisible(true); return; }
    const observer = new IntersectionObserver(([entry]) => {
      if (entry.isIntersecting) { setVisible(true); observer.disconnect(); }
    }, { rootMargin: '120px' });
    observer.observe(node);
    return () => observer.disconnect();
  }, [ref]);
  return visible;
}

function useAssetSource(accountId: string, asset: MediaAsset) {
  const [source, setSource] = useState<{ url: string; blob: Blob } | null>(null);
  const [error, setError] = useState('');
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    let url: string | undefined;
    setSource(null); setError('');
    void assetBlob(accountId, asset, controller.signal).then((blob) => {
      if (controller.signal.aborted) return;
      url = URL.createObjectURL(blob);
      setSource({ url, blob });
    }).catch((cause: unknown) => {
      if (!controller.signal.aborted) setError(toApiError(cause).message);
    });
    return () => { controller.abort(); if (url) URL.revokeObjectURL(url); };
  }, [accountId, asset, revision]);
  return { source, error, retry: () => setRevision((value) => value + 1) };
}

async function stickerData(blob: Blob, signal: AbortSignal) {
  if (typeof DecompressionStream === 'undefined') throw new Error('Animated stickers need an updated WebView2 runtime.');
  const reader = blob.stream().pipeThrough(new DecompressionStream('gzip')).getReader();
  const chunks: Uint8Array[] = [];
  let size = 0;
  try {
    while (true) {
      if (signal.aborted) throw new DOMException('Aborted', 'AbortError');
      const { value, done } = await reader.read();
      if (done) break;
      size += value.byteLength;
      if (size > 4 * 1024 * 1024) throw new Error('Animated sticker exceeds the safe rendering size.');
      chunks.push(value);
    }
  } finally { await reader.cancel(); reader.releaseLock(); }
  const text = await new Blob(chunks as BlobPart[]).text();
  const data = JSON.parse(text) as Record<string, unknown>;
  // TGS is vector-only. Never hand external images, fonts, or expressions to a renderer.
  const pending: unknown[] = [data];
  while (pending.length) {
    const value = pending.pop();
    if (!value || typeof value !== 'object') continue;
    for (const [key, child] of Object.entries(value)) {
      if ((key === 'p' || key === 'u') && typeof child === 'string' && child) throw new Error('Sticker contains an unsupported external resource.');
      if (key === 'fonts' || (key === 'x' && typeof child === 'string')) throw new Error('Sticker contains unsupported fonts or expressions.');
      if (child && typeof child === 'object') pending.push(child);
    }
  }
  const { w, h, fr, ip, op, layers } = data;
  if (typeof w !== 'number' || typeof h !== 'number' || w < 1 || h < 1 || w > 4096 || h > 4096 ||
      typeof fr !== 'number' || fr < 1 || fr > 120 || typeof ip !== 'number' || typeof op !== 'number' ||
      !Number.isFinite(op - ip) || op <= ip || (op - ip) / fr > 60 || !Array.isArray(layers) || layers.length > 1000) {
    throw new Error('Animated sticker has invalid dimensions or timing.');
  }
  return data;
}

function AnimatedSticker({ blob, name }: { blob: Blob; name: string }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const [error, setError] = useState('');
  const [playing, setPlaying] = useState(() => document.documentElement.dataset.appearanceMotion !== 'reduced' && !window.matchMedia('(prefers-reduced-motion: reduce)').matches);
  const animation = useRef<AnimationItem | null>(null);
  const playingIntent = useRef(playing);
  const inView = useRef(true);
  const motionPaused = useRef(false);
  playingIntent.current = playing;
  useEffect(() => {
    const media = window.matchMedia('(prefers-reduced-motion: reduce)');
    const sync = () => {
      if (media.matches || document.documentElement.dataset.appearanceMotion === 'reduced') {
        if (playingIntent.current) motionPaused.current = true;
        playingIntent.current = false;
        animation.current?.pause();
        setPlaying(false);
      } else if (motionPaused.current) {
        motionPaused.current = false;
        playingIntent.current = true;
        setPlaying(true);
        if (inView.current) animation.current?.play();
      }
    };
    window.addEventListener('rustgram-appearance-change', sync);
    media.addEventListener('change', sync);
    return () => {
      window.removeEventListener('rustgram-appearance-change', sync);
      media.removeEventListener('change', sync);
    };
  }, []);
  useEffect(() => {
    const node = canvas.current;
    if (!node || !('IntersectionObserver' in window)) return;
    const observer = new IntersectionObserver(([entry]) => {
      inView.current = entry.isIntersecting;
      if (entry.isIntersecting && playingIntent.current) animation.current?.play(); else animation.current?.pause();
    });
    observer.observe(node);
    return () => observer.disconnect();
  }, []);
  useEffect(() => {
    const controller = new AbortController();
    setError('');
    void Promise.all([stickerData(blob, controller.signal), import('lottie-web/build/player/lottie_light_canvas')]).then(([data, renderer]) => {
      if (controller.signal.aborted || !canvas.current) return;
      const context = canvas.current.getContext('2d');
      if (!context) throw new Error('Canvas rendering is unavailable.');
      animation.current = renderer.default.loadAnimation({
        renderer: 'canvas', loop: true, autoplay: false,
        animationData: data, rendererSettings: { context, clearCanvas: true },
      });
      animation.current.addEventListener('data_failed', () => setError('This animated sticker cannot be rendered.'));
      if (inView.current && playingIntent.current) animation.current.play();
    }).catch(() => { if (!controller.signal.aborted) setError('This animated sticker is invalid or contains unsupported resources. Choose another sticker.'); });
    return () => { controller.abort(); animation.current?.destroy(); animation.current = null; };
  }, [blob]);
  return <div className="media-sticker-animation">
    {error ? <p dir="auto" role="alert" className="media-error">{t(error)}</p> : <canvas ref={canvas} width={384} height={384} role="img" aria-label={name || t("Animated sticker")} />}
    {!error && <button type="button" className="text-button" onClick={() => {
      if (playing) animation.current?.pause(); else animation.current?.play();
      setPlaying(!playing);
    }}>{playing ? t("Pause sticker") : t("Play sticker")}</button>}
  </div>;
}

function VoiceWaveform({ blob }: { blob: Blob }) {
  const [path, setPath] = useState('');
  useEffect(() => {
    let active = true;
    const context = new AudioContext();
    void blob.arrayBuffer().then((bytes) => {
      if (!active) throw new DOMException('Aborted', 'AbortError');
      return context.decodeAudioData(bytes);
    }).then((buffer) => {
      if (!active) return;
      const samples = buffer.getChannelData(0);
      const bins = 48;
      const peaks: number[] = [];
      for (let bin = 0; bin < bins; bin++) {
        let peak = 0;
        const end = Math.floor((bin + 1) * samples.length / bins);
        for (let i = Math.floor(bin * samples.length / bins); i < end; i++) peak = Math.max(peak, Math.abs(samples[i]));
        peaks.push(peak);
      }
      const maximum = Math.max(...peaks, 0.01);
      setPath(peaks.map((peak, i) => `M${i * 5 + 2} ${20 - Math.max(1, peak / maximum * 18)}V${20 + Math.max(1, peak / maximum * 18)}`).join(' '));
    }).catch(() => { /* Native audio controls remain usable when decoding is unsupported. */ }).finally(() => {
      if (context.state !== 'closed') void context.close().catch(() => { /* Cleanup may already have closed the context. */ });
    });
    return () => { active = false; if (context.state !== 'closed') void context.close().catch(() => { /* Already closing. */ }); };
  }, [blob]);
  return path ? <svg className="media-waveform" viewBox="0 0 240 40" role="img" aria-label={t("Voice message waveform; use the audio player below to play or seek")}><path d={path} /></svg> : null;
}

export function MediaAssetView({ accountId, asset, protectedContent = false, compact = false }: {
  accountId: string; asset: MediaAsset; protectedContent?: boolean; compact?: boolean;
}) {
  if (asset.size > INLINE_MEDIA_LIMIT) {
    return <p className="media-status"><bdi>{asset.name}</bdi> · {mediaSize(asset.size)} · <bdi>{asset.mimeType}</bdi> · {t('Too large to preview inline. Save it to disk or send it as an attachment.')}</p>;
  }
  const renderable = asset.mimeType === 'application/x-tgsticker' || asset.name.toLowerCase().endsWith('.tgs') ||
    (asset.mimeType.startsWith('image/') && asset.mimeType !== 'image/svg+xml') || asset.mimeType.startsWith('video/') ||
    asset.mimeType.startsWith('audio/') || ['video', 'round', 'voice', 'audio'].includes(asset.kind);
  if (!renderable) return <p className="media-status"><bdi>{asset.name}</bdi> · {mediaSize(asset.size)} · {asset.mimeType}</p>;
  const isProtected = protectedContent || ('protected' in asset && asset.protected === true);
  return <AssetView key={`${accountId}:${asset.id}:${isProtected}`} accountId={accountId} asset={asset} protectedContent={isProtected} compact={compact} />;
}

function AssetView({ accountId, asset, protectedContent, compact }: {
  accountId: string; asset: MediaAsset; protectedContent: boolean; compact: boolean;
}) {
  const { source, error, retry } = useAssetSource(accountId, asset);
  const video = useRef<HTMLVideoElement>(null);
  const audio = useRef<HTMLAudioElement>(null);
  const [position, setPosition] = useState(0);
  const [videoPlaying, setVideoPlaying] = useState(false);
  const [duration, setDuration] = useState(asset.duration);
  useEffect(() => {
    const player = video.current ?? audio.current;
    if (player) player.disableRemotePlayback = true;
    return () => {
      if (!player) return;
      player.pause();
      if (document.pictureInPictureElement === player) void document.exitPictureInPicture().catch(() => { /* The window may already be closing. */ });
      player.removeAttribute('src');
      player.load();
    };
  }, [source]);
  const [playbackError, setPlaybackError] = useState('');
  const tgs = asset.mimeType === 'application/x-tgsticker' || asset.name.toLowerCase().endsWith('.tgs');
  const isVideo = asset.mimeType.startsWith('video/') || (['video', 'round', 'animation'].includes(asset.kind) && !asset.mimeType.startsWith('image/'));
  const isAudio = ['voice', 'audio'].includes(asset.kind) || asset.mimeType.startsWith('audio/');
  return <div className={`media-asset${compact ? ' media-asset-compact' : ''}${asset.kind === 'round' ? ' media-round' : ''}`}
    onContextMenu={protectedContent ? (event) => event.preventDefault() : undefined}
    onDragStart={protectedContent ? (event) => event.preventDefault() : undefined}>
    {error ? <div dir="auto" role="alert" className="media-error"><p dir="auto">{t(error)}</p><button type="button" className="text-button" onClick={retry}>{t("Retry opening media")}</button></div> : !source ? <p role="status" className="media-status">{t("Opening encrypted media…")}</p> :
      tgs ? <AnimatedSticker blob={source.blob} name={asset.name} /> :
      isVideo ? <><video ref={video} src={source.url} controls playsInline preload="metadata" loop={asset.kind === 'animation' || asset.kind === 'sticker'}
        controlsList={protectedContent ? 'nodownload noremoteplayback nofullscreen' : 'nodownload noremoteplayback'}
        disablePictureInPicture={protectedContent} disableRemotePlayback aria-label={asset.name || t('Video message')}
        onTimeUpdate={(event) => setPosition(event.currentTarget.currentTime)}
        onPlay={() => setVideoPlaying(true)} onPause={() => setVideoPlaying(false)}
        onLoadedMetadata={(event) => { if (Number.isFinite(event.currentTarget.duration)) setDuration(event.currentTarget.duration); }}
        onError={() => setPlaybackError('This video format is not supported by WebView2.')} />
        {asset.kind === 'round' && !compact && <button type="button" className="text-button" onClick={() => {
          if (!video.current) return;
          if (video.current.paused) void video.current.play().catch((cause: unknown) => setPlaybackError(toApiError(cause).message)); else video.current.pause();
        }}>{videoPlaying ? t("Pause round video") : t("Play round video")}</button>}
        {asset.kind === 'round' && !compact && <label className="media-round-seek">{t('Seek round video ({position} / {duration} seconds)', { position: formatNumber(Math.floor(position)), duration: formatNumber(Math.floor(duration)) })}
          <input type="range" min="0" max={Math.max(0, duration)} step="0.1" value={position} aria-label={t("Seek round video")} onChange={(event) => { if (video.current) video.current.currentTime = event.target.valueAsNumber; setPosition(event.target.valueAsNumber); }} />
        </label>}
        {!protectedContent && !compact && document.pictureInPictureEnabled && <button type="button" className="text-button" onClick={() => {
          if (video.current) void video.current.requestPictureInPicture().catch((cause: unknown) => setPlaybackError(toApiError(cause).message));
        }}>{t("Picture in picture")}</button>}</> :
      isAudio ? <>{asset.kind === 'voice' && <VoiceWaveform blob={source.blob} />}<audio ref={audio} src={source.url} controls preload="metadata"
        controlsList="nodownload noremoteplayback" aria-label={asset.kind === 'voice' ? t('Voice message playback and seeking') : asset.name || t('Audio playback and seeking')}
        onError={() => setPlaybackError(t("This audio format is not supported by WebView2."))} /></> :
      asset.mimeType.startsWith('image/') && asset.mimeType !== 'image/svg+xml' ? <img src={source.url} alt={asset.kind === 'sticker' ? asset.name || t("Sticker") : asset.name || t("Photo")} draggable={false} loading="lazy" onError={() => setPlaybackError(t("This image cannot be displayed."))} /> :
      <p className="media-status"><bdi>{asset.name}</bdi> · {mediaSize(asset.size)} · {asset.mimeType}</p>}
    {playbackError && <p dir="auto" role="alert" className="media-error">{t(playbackError)}</p>}
  </div>;
}

export function MessageMediaView(props: { accountId: string; chatId: string; messageId: number }) {
  return <MessageMediaContent key={`${props.accountId}:${props.chatId}:${props.messageId}`} {...props} />;
}

function MessageMediaContent({ accountId, chatId, messageId }: { accountId: string; chatId: string; messageId: number }) {
  const root = useRef<HTMLDivElement>(null);
  const visible = useMediaVisible(root);
  const [media, setMedia] = useState<MessageMedia | null>(null);
  const [asset, setAsset] = useState<MediaAsset | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [revision, setRevision] = useState(0);
  const [saving, setSaving] = useState(false);
  const [transcription, setTranscription] = useState('');
  const [transcribing, setTranscribing] = useState(false);
  const savePending = useRef(false);
  const alive = useRef(true);
  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  useEffect(() => {
    if (!visible) return;
    let active = true;
    setError('');
    void getMessageMedia(accountId, chatId, messageId).then(async (metadata) => {
      if (!active || !metadata) return;
      setMedia(metadata);
      setBusy(true);
      try {
        // Native enforcement checks network type, settings and actual transferred bytes.
        const cached = await cacheMessageMedia(accountId, chatId, messageId, true);
        if (active) setAsset(cached);
      } catch (cause) {
        const message = toApiError(cause).message;
        if (active && !message.startsWith('Automatic download') && !message.startsWith('Actual download')) setError(message);
      } finally { if (active) setBusy(false); }
    }).catch((cause: unknown) => { if (active) setError(toApiError(cause).message); });
    return () => { active = false; };
  }, [accountId, chatId, messageId, visible, revision]);
  async function load() {
    setBusy(true); setError('');
    try {
      const loaded = await cacheMessageMedia(accountId, chatId, messageId, false);
      if (alive.current) setAsset(loaded);
    } catch (cause) { if (alive.current) setError(toApiError(cause).message); }
    finally { if (alive.current) setBusy(false); }
  }
  async function save() {
    if (!media || media.protected || savePending.current) return;
    savePending.current = true;
    setSaving(true); setError('');
    try {
      const directory = await open({ directory: true, multiple: false, title: t("Choose a folder for this media") });
      if (typeof directory !== 'string' || !alive.current) return;
      await startDocumentDownload(accountId, chatId, messageId, directory);
      if (alive.current) setNotice('Download started. Open Downloads to pause, resume, or cancel. Existing files are never overwritten.');
    } catch (cause) { if (alive.current) setError(toApiError(cause).message); }
    finally { savePending.current = false; if (alive.current) setSaving(false); }
  }
  async function transcribe() {
    setTranscribing(true); setError('');
    try {
      const text = await transcribeAudio(accountId, chatId, messageId);
      if (alive.current) setTranscription(text);
    } catch (cause) { if (alive.current) setError(toApiError(cause).message); }
    finally { if (alive.current) setTranscribing(false); }
  }
  return <div ref={root} className="message-media">
    {asset ? <MediaAssetView accountId={accountId} asset={asset} protectedContent={media?.protected ?? true} /> : media && <div className="media-load-row">
      <span><bdi>{media.name || mediaKindLabel(media.kind)}</bdi> · {mediaSize(media.size)}{media.duration > 0 ? ` · ${plural('{count} second', '{count} seconds', Math.round(media.duration))}` : ''}</span>
      <button type="button" className="secondary-button" disabled={busy} onClick={() => void load()}>{busy ? t("Loading…") : t("Load media")}</button>
    </div>}
    {asset && media?.kind === 'voice' && !media.protected && <button type="button" className="text-button" disabled={transcribing} onClick={() => void transcribe()}>{transcribing ? t("Transcribing…") : t("Transcribe voice message")}</button>}
    {transcription && <div className="media-transcription" dir="auto">{transcription}<small>{t('Transcribed by Telegram.')}</small></div>}
    {media && !media.protected && <button type="button" className="text-button" disabled={saving} onClick={() => void save()}>{saving ? t("Starting download…") : t("Save media…")}</button>}
    {media?.protected && <p className="media-protected">{t("Protected content · viewing only")}</p>}
    {asset && media?.kind === 'photo' && !media.protected && <button type="button" className="text-button" onClick={() => {
      void setChatWallpaper(accountId, chatId, asset.id).then(() => {
        if (!alive.current) return;
        setNotice('Chat wallpaper updated.');
        window.dispatchEvent(new CustomEvent('rustgram:wallpaper', { detail: { accountId, chatId } }));
      }).catch((cause: unknown) => { if (alive.current) setError(toApiError(cause).message); });
    }}>{t("Use as chat wallpaper")}</button>}
    {notice && <p role="status" className="media-status">{t(notice)}</p>}
    {error && <div dir="auto" role="alert" className="media-error"><p dir="auto">{t(error)}</p>{!media && <button type="button" className="text-button" onClick={() => setRevision((value) => value + 1)}>{t("Retry media details")}</button>}</div>}
  </div>;
}
