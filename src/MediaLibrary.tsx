import { t, plural } from './i18n';
import { useEffect, useId, useMemo, useRef, useState } from 'react';
import type { FormEvent, ReactNode } from 'react';
import type { EmojiMartData } from '@emoji-mart/data';
import '@fontsource/noto-emoji/400.css';
import {
  assetBlob, cacheCatalogMedia, clearMediaCache, getChatWallpaper, getMediaGallery,
  getMediaSettings, listStickerPacks, mediaCacheUsage, searchMediaCatalog,
  setChatWallpaper, setMediaFavorite, setMediaSettings, stageCatalogMedia,
} from './mediaApi';
import type { MediaAsset, MediaCacheUsage, MediaCatalogItem, MediaGalleryPage, MediaSettings, StickerPack } from './mediaApi';
import { toApiError } from './api';
import { MediaAssetView, MessageMediaView, mediaKindLabel, mediaSize } from './MessageMedia';
import { emojiWithTone } from './media/emoji';
import './media-library.css';

type EmojiCatalog = {
  categories: EmojiMartData['categories'];
  emojis: EmojiMartData['emojis'][string][];
};
const categoryLabels: Record<string, string> = { people: 'Smileys & people', nature: 'Animals & nature', foods: 'Food & drink', activity: 'Activities', places: 'Travel & places', objects: 'Objects', symbols: 'Symbols', flags: 'Flags' };

function useAlive() {
  const alive = useRef(true);
  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  return alive;
}

function errorMessage(cause: unknown) { return toApiError(cause).message; }

export function MediaPicker(props: { accountId: string; onChoose: (asset: MediaAsset) => void; onInsertEmoji: (emoji: string) => void }) {
  return <Picker key={props.accountId} {...props} />;
}

function Picker({ accountId, onChoose, onInsertEmoji }: { accountId: string; onChoose: (asset: MediaAsset) => void; onInsertEmoji: (emoji: string) => void }) {
  const alive = useAlive();
  const id = useId();
  const [tab, setTab] = useState<'emoji' | 'sticker' | 'gif'>('emoji');
  const [query, setQuery] = useState('');
  const [collection, setCollection] = useState('recent');
  const [category, setCategory] = useState('all');
  const [tone, setTone] = useState(0);
  const [limit, setLimit] = useState(96);
  const [emojiCatalog, setEmojiCatalog] = useState<EmojiCatalog | null>(null);
  const [emojiBusy, setEmojiBusy] = useState(true);
  const [emojiError, setEmojiError] = useState('');
  const [emojiRevision, setEmojiRevision] = useState(0);
  const [settings, setSettings] = useState<MediaSettings | null>(null);
  const [packs, setPacks] = useState<StickerPack[]>([]);
  const [items, setItems] = useState<MediaCatalogItem[]>([]);
  const [favorites, setFavorites] = useState<Set<string>>(new Set());
  const [busy, setBusy] = useState(false);
  const [choosing, setChoosing] = useState<string | null>(null);
  const [error, setError] = useState('');
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    if (tab !== 'emoji' || emojiCatalog) return;
    let active = true;
    setEmojiBusy(true); setEmojiError('');
    void import('@emoji-mart/data/sets/15/native.json').then((module) => {
      if (!active) return;
      const catalog: EmojiMartData = module.default;
      setEmojiCatalog({ categories: catalog.categories, emojis: Object.values(catalog.emojis) });
      setEmojiBusy(false);
    }).catch((cause: unknown) => {
      if (active) { setEmojiError(errorMessage(cause)); setEmojiBusy(false); }
    });
    return () => { active = false; };
  }, [tab, emojiCatalog, emojiRevision]);
  useEffect(() => {
    let active = true;
    const load = () => { void getMediaSettings(accountId).then((value) => { if (active) setSettings(value); }).catch((cause: unknown) => { if (active) setError(errorMessage(cause)); }); };
    load();
    const listener = (event: Event) => {
      const settingsEvent = event as CustomEvent<{ accountId: string }>;
      if (settingsEvent.detail.accountId === accountId) load();
    };
    window.addEventListener('rustgram:media-settings', listener);
    void listStickerPacks(accountId).then((value) => { if (active) setPacks(value); }).catch((cause: unknown) => { if (active) setError(errorMessage(cause)); });
    return () => { active = false; window.removeEventListener('rustgram:media-settings', listener); };
  }, [accountId]);
  useEffect(() => {
    setLimit(96);
    if (tab === 'emoji') return;
    let active = true;
    setBusy(true); setError(''); setItems([]);
    const timer = window.setTimeout(() => {
      void Promise.all([
        searchMediaCatalog(accountId, tab, query.trim(), tab === 'sticker' && collection.startsWith('pack:') ? collection.slice(5) : null, collection === 'favorites'),
        searchMediaCatalog(accountId, tab, '', null, true),
      ]).then(([result, saved]) => {
        if (!active) return;
        setItems(result); setFavorites(new Set(saved.map((item) => item.id)));
      }).catch((cause: unknown) => { if (active) setError(errorMessage(cause)); }).finally(() => { if (active) setBusy(false); });
    }, 250);
    return () => { active = false; window.clearTimeout(timer); };
  }, [accountId, tab, query, collection, revision]);
  const emojiResults = useMemo(() => {
    if (!emojiCatalog || tab !== 'emoji') return [];
    const categoryIds = category === 'all' ? null : new Set(emojiCatalog.categories.find((item) => item.id === category)?.emojis ?? []);
    const search = query.toLocaleLowerCase().trim();
    return emojiCatalog.emojis.filter((item) => (!categoryIds || categoryIds.has(item.id)) && (!search || `${item.name} ${item.keywords?.join(' ') ?? ''} ${item.skins[0]?.native ?? ''}`.toLocaleLowerCase().includes(search)));
  }, [emojiCatalog, tab, category, query]);
  async function choose(item: MediaCatalogItem) {
    if (choosing) return;
    setChoosing(item.id); setError('');
    try {
      const asset = await stageCatalogMedia(accountId, item);
      if (alive.current) { onChoose(asset); setRevision((value) => value + 1); }
    } catch (cause) { if (alive.current) setError(errorMessage(cause)); }
    finally { if (alive.current) setChoosing(null); }
  }
  async function favorite(item: MediaCatalogItem) {
    const next = !favorites.has(item.id);
    try {
      await setMediaFavorite(accountId, item, next);
      if (!alive.current) return;
      setFavorites((current) => { const updated = new Set(current); if (next) updated.add(item.id); else updated.delete(item.id); return updated; });
      if (!next && collection === 'favorites') setItems((current) => current.filter((candidate) => candidate.id !== item.id));
    } catch (cause) { if (alive.current) setError(errorMessage(cause)); }
  }
  return <section className="media-picker" aria-label={t("Emoji, stickers and GIFs")}>
    <div className="media-tabs" role="group" aria-label={t("Media type")}>{(['emoji', 'sticker', 'gif'] as const).map((value) => <button key={value} type="button" className="secondary-button" aria-pressed={tab === value} onClick={() => { setTab(value); setQuery(''); setCollection('recent'); setLimit(96); setError(''); }}>{value === 'emoji' ? t("Emoji") : value === 'sticker' ? t("Stickers") : t("GIFs")}</button>)}</div>
    <label className="media-search" htmlFor={`${id}-search`}>{t(tab === 'emoji' ? 'Search emoji' : tab === 'sticker' ? 'Search stickers' : 'Search GIFs')}<input id={`${id}-search`} type="search" value={query} onChange={(event) => { setQuery(event.target.value); setLimit(96); }} placeholder={tab === 'emoji' ? t("Name or keyword") : t("Search Telegram catalog")} /></label>
    {tab === 'emoji' ? <>
      {emojiBusy && !emojiCatalog && <p className="media-status" role="status">{t("Loading emoji catalog…")}</p>}
      {emojiError && <div className="media-error" dir="auto" role="alert"><p>{t(emojiError)}</p><button type="button" className="text-button" onClick={() => setEmojiRevision((value) => value + 1)}>{t("Retry emoji catalog")}</button></div>}
      <div className="media-picker-options"><label>{t("Category")}<select value={category} disabled={!emojiCatalog} onChange={(event) => { setCategory(event.target.value); setLimit(96); }}><option value="all">{t("All emoji")}</option>{emojiCatalog?.categories.map((item) => <option key={item.id} value={item.id}>{t(categoryLabels[item.id] ?? item.id)}</option>)}</select></label>
        <label>{t("Skin tone")}<select value={tone} onChange={(event) => setTone(Number(event.target.value))}>{[t("Default"), t("Light"), t("Medium-light"), t("Medium"), t("Medium-dark"), t("Dark")].map((label, index) => <option key={label} value={index}>{t(label)}</option>)}</select></label></div>
      <div className={`media-emoji-grid media-emoji-${settings?.emojiStyle ?? 'system'} media-emoji-${settings?.emojiSize ?? 'medium'}`}>
        {emojiResults.slice(0, limit).map((item) => { const native = emojiWithTone(item.skins, tone); return native ? <button key={item.id} type="button" title={native} aria-label={t("Insert emoji {emoji}", { emoji: native })} onClick={() => onInsertEmoji(native)}>{native}</button> : null; })}
      </div>
      {emojiCatalog && !emojiResults.length && <p className="media-status">{t("No emoji match this search.")}</p>}
      {emojiResults.length > limit && <button type="button" className="text-button" onClick={() => setLimit((value) => value + 96)}>{t("Show more emoji")}</button>}
    </> : <>
      <label className="media-collection">{t("Collection")}<select value={collection} onChange={(event) => setCollection(event.target.value)}><option value="recent">{tab === 'gif' ? t("Recent & saved GIFs") : t("Recent stickers")}</option><option value="favorites">{t("Favorites")}</option>{tab === 'sticker' && packs.map((pack) => <option key={pack.id} value={`pack:${pack.id}`}>{pack.title}</option>)}</select></label>
      {busy && <p role="status" className="media-status">{t(tab === 'sticker' ? 'Searching stickers…' : 'Searching GIFs…')}</p>}
      {!busy && !items.length && !error && <p className="media-status">{collection === 'favorites' ? t("No favorites yet. Save a sticker or GIF to find it here.") : t("Nothing here yet. Search the catalog or choose a sticker pack.")}</p>}
      <div className="media-catalog-grid">{items.slice(0, limit).map((item) => <CatalogTile key={item.id} accountId={accountId} item={item} favorite={favorites.has(item.id)} choosing={choosing !== null} onChoose={() => void choose(item)} onFavorite={() => void favorite(item)} />)}</div>
      {items.length > limit && <button type="button" className="text-button" onClick={() => setLimit((value) => value + 96)}>{t("Show more results")}</button>}
      {choosing && <p role="status" className="media-status">{t("Preparing attachment…")}</p>}
    </>}
    {error && <div className="media-error" dir="auto" role="alert"><p dir="auto">{t(error)}</p>{tab !== 'emoji' && <button type="button" className="text-button" onClick={() => setRevision((value) => value + 1)}>{t("Retry catalog")}</button>}</div>}
  </section>;
}

function CatalogTile({ accountId, item, favorite, choosing, onChoose, onFavorite }: { accountId: string; item: MediaCatalogItem; favorite: boolean; choosing: boolean; onChoose: () => void; onFavorite: () => void }) {
  const alive = useAlive();
  const [asset, setAsset] = useState<MediaAsset | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  return <article className="media-catalog-item">
    {asset ? <MediaAssetView accountId={accountId} asset={asset} compact /> : <button type="button" className="media-catalog-preview" disabled={busy} onClick={() => {
      setBusy(true); setError('');
      void cacheCatalogMedia(accountId, item).then((result) => { if (alive.current) setAsset(result); }).catch((cause: unknown) => { if (alive.current) setError(errorMessage(cause)); }).finally(() => { if (alive.current) setBusy(false); });
    }}><span className="media-catalog-emoji" aria-hidden="true">{item.emoji}</span>{busy ? t("Loading preview…") : t("Preview")}</button>}
    <p className="media-catalog-name"><bdi>{item.name || item.emoji || (item.kind === 'sticker' ? t("Sticker") : t("GIF"))}</bdi></p>
    <div className="media-catalog-actions"><button type="button" className="secondary-button" disabled={choosing} onClick={onChoose}>{t("Choose")}</button><button type="button" className="text-button" aria-pressed={favorite} onClick={onFavorite}>{favorite ? t("Unfavorite") : t("Favorite")}</button></div>
    {error && <p dir="auto" role="alert" className="media-error">{t(error)}</p>}
  </article>;
}

function MediaDialog({ title, children, onClose }: { title: string; children: ReactNode; onClose: () => void }) {
  const ref = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  useEffect(() => {
    const opener = document.activeElement;
    ref.current?.showModal();
    return () => { ref.current?.close(); if (opener instanceof HTMLElement && opener.isConnected) opener.focus(); };
  }, []);
  return <dialog ref={ref} className="media-dialog" aria-labelledby={titleId} onCancel={(event) => { event.preventDefault(); onClose(); }}>
    <header className="media-panel-header"><h2 id={titleId}>{title}</h2><button type="button" className="secondary-button" onClick={onClose}>{t("Close")}</button></header>{children}
  </dialog>;
}

export function MediaGallery(props: { accountId: string; chatId: string; onJump: (messageId: number) => void; onClose: () => void }) {
  return <Gallery key={`${props.accountId}:${props.chatId}`} {...props} />;
}
function Gallery({ accountId, chatId, onJump, onClose }: { accountId: string; chatId: string; onJump: (messageId: number) => void; onClose: () => void }) {
  const alive = useAlive();
  const [filter, setFilter] = useState('all');
  const [page, setPage] = useState<MediaGalleryPage>({ items: [], nextBeforeId: null, hasMore: false });
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState('');
  const [revision, setRevision] = useState(0);
  const generation = useRef(0);
  useEffect(() => {
    const token = ++generation.current;
    let active = true;
    setBusy(true); setError(''); setPage({ items: [], nextBeforeId: null, hasMore: false });
    void getMediaGallery(accountId, chatId, filter, null).then((result) => { if (active && token === generation.current) setPage(result); }).catch((cause: unknown) => { if (active) setError(errorMessage(cause)); }).finally(() => { if (active) setBusy(false); });
    return () => { active = false; };
  }, [accountId, chatId, filter, revision]);
  async function more() {
    if (busy || !page.hasMore || page.nextBeforeId === null) return;
    const token = generation.current;
    setBusy(true); setError('');
    try {
      const result = await getMediaGallery(accountId, chatId, filter, page.nextBeforeId);
      if (!alive.current || token !== generation.current) return;
      setPage((current) => {
        const ids = new Set(current.items.map((item) => item.messageId));
        return { ...result, items: [...current.items, ...result.items.filter((item) => !ids.has(item.messageId))] };
      });
    } catch (cause) { if (alive.current && token === generation.current) setError(errorMessage(cause)); }
    finally { if (alive.current && token === generation.current) setBusy(false); }
  }
  return <MediaDialog title={t("Shared media")} onClose={onClose}>
    <div className="media-gallery-toolbar"><label>{t("Show")}<select value={filter} onChange={(event) => setFilter(event.target.value)}>{(['all', 'photo', 'video', 'document', 'audio'] as const).map((value) => <option key={value} value={value}>{({ all: t("All media"), photo: t("Photos"), video: t("Videos"), document: t("Files"), audio: t("Audio") })[value]}</option>)}</select></label><button type="button" className="text-button" onClick={() => {
      void setChatWallpaper(accountId, chatId, null).then(() => { if (alive.current) window.dispatchEvent(new CustomEvent('rustgram:wallpaper', { detail: { accountId, chatId } })); }).catch((cause: unknown) => { if (alive.current) setError(errorMessage(cause)); });
    }}>{t("Remove chat wallpaper")}</button></div>
    {!busy && !page.items.length && !error && <p className="media-status">{t("No shared media in this category.")}</p>}
    <div className="media-gallery-grid">{page.items.map((item) => <article key={item.messageId} className="media-gallery-item">
      <MessageMediaView accountId={accountId} chatId={chatId} messageId={item.messageId} />
      <p><bdi>{item.name || mediaKindLabel(item.kind)}</bdi> · {mediaSize(item.size)}</p>
      <button type="button" className="text-button" onClick={() => onJump(item.messageId)}>{t("Go to message")}</button>
    </article>)}</div>
    {busy && <p role="status" className="media-status">{t("Loading shared media…")}</p>}
    {error && <div dir="auto" role="alert" className="media-error"><p dir="auto">{t(error)}</p><button type="button" className="text-button" onClick={() => page.items.length ? void more() : setRevision((value) => value + 1)}>{t("Retry")}</button></div>}
    {page.hasMore && <button type="button" className="secondary-button" disabled={busy} onClick={() => void more()}>{t("Load older media")}</button>}
  </MediaDialog>;
}

export function ChatWallpaper(props: { accountId: string; chatId: string }) {
  return <Wallpaper key={`${props.accountId}:${props.chatId}`} {...props} />;
}
function Wallpaper({ accountId, chatId }: { accountId: string; chatId: string }) {
  const [url, setUrl] = useState<string | null>(null);
  const [error, setError] = useState('');
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    const listener = (event: Event) => {
      const wallpaperEvent = event as CustomEvent<{ accountId: string; chatId: string }>;
      const detail = wallpaperEvent.detail;
      if (detail.accountId === accountId && detail.chatId === chatId) setRevision((value) => value + 1);
    };
    window.addEventListener('rustgram:wallpaper', listener);
    return () => window.removeEventListener('rustgram:wallpaper', listener);
  }, [accountId, chatId]);
  useEffect(() => {
    const controller = new AbortController();
    let objectUrl: string | undefined;
    setUrl(null); setError('');
    void getChatWallpaper(accountId, chatId).then(async (asset) => {
      if (!asset || controller.signal.aborted) return;
      const blob = await assetBlob(accountId, asset, controller.signal);
      if (controller.signal.aborted) return;
      objectUrl = URL.createObjectURL(blob); setUrl(objectUrl);
    }).catch((cause: unknown) => { if (!controller.signal.aborted) setError(errorMessage(cause)); });
    return () => { controller.abort(); if (objectUrl) URL.revokeObjectURL(objectUrl); };
  }, [accountId, chatId, revision]);
  return <>{url && <img className="chat-media-wallpaper" src={url} alt="" aria-hidden="true" draggable={false} />}{error && <p className="media-wallpaper-error" role="status">{t("Wallpaper unavailable: {error}", { error: t(error) })}</p>}</>;
}

export function MediaSettingsPanel(props: { accountId: string; onClose: () => void }) {
  return <Settings key={props.accountId} {...props} />;
}
function Settings({ accountId, onClose }: { accountId: string; onClose: () => void }) {
  const alive = useAlive();
  const [settings, setSettings] = useState<MediaSettings | null>(null);
  const [usage, setUsage] = useState<MediaCacheUsage | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState<string | (() => string)>('');
  const [confirmClear, setConfirmClear] = useState(false);
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    let active = true;
    setError('');
    void Promise.all([getMediaSettings(accountId), mediaCacheUsage(accountId)]).then(([value, cache]) => { if (active) { setSettings(value); setUsage(cache); } }).catch((cause: unknown) => { if (active) setError(errorMessage(cause)); });
    return () => { active = false; };
  }, [accountId, revision]);
  function update<K extends keyof MediaSettings>(key: K, value: MediaSettings[K]) { setNotice(''); setSettings((current) => current ? { ...current, [key]: value } : current); }
  async function save(event: FormEvent) {
    event.preventDefault();
    if (!settings || busy) return;
    setBusy(true); setError(''); setNotice('');
    try {
      const saved = await setMediaSettings(accountId, settings);
      if (alive.current) { setSettings(saved); setNotice('Media settings saved.'); window.dispatchEvent(new CustomEvent('rustgram:media-settings', { detail: { accountId } })); }
    } catch (cause) { if (alive.current) setError(errorMessage(cause)); }
    finally { if (alive.current) setBusy(false); }
  }
  async function clear() {
    setBusy(true); setError('');
    try {
      const cleared = await clearMediaCache(accountId);
      const cache = await mediaCacheUsage(accountId);
      if (alive.current) { setUsage(cache); setConfirmClear(false); setNotice(() => () => plural('Cleared {count} file ({size}).', 'Cleared {count} files ({size}).', cleared.files, { size: mediaSize(cleared.bytes) })); }
    } catch (cause) { if (alive.current) setError(errorMessage(cause)); }
    finally { if (alive.current) setBusy(false); }
  }
  return <MediaDialog title={t("Media & emoji settings")} onClose={onClose}>
    {!settings && !error && <p role="status" className="media-status">{t("Loading settings…")}</p>}
    {settings && <form className="media-settings" onSubmit={(event) => void save(event)}>
      <fieldset disabled={busy}><legend>{t("Attachment quality")}</legend><div className="media-settings-columns">{(['photoQuality', 'videoQuality'] as const).map((key) => <label key={key}>{key === 'photoQuality' ? t("Photos") : t("Videos")}<select value={settings[key]} onChange={(event) => update(key, event.target.value as MediaSettings[typeof key])}>{(['original', 'high', 'balanced', 'small'] as const).map((quality) => <option key={quality} value={quality}>{t(quality[0].toUpperCase() + quality.slice(1))}</option>)}</select></label>)}</div><p className="media-status">{t("Applies to new attachments. Original preserves the selected file.")}</p></fieldset>
      <fieldset disabled={busy}><legend>{t("Automatic downloads")}</legend>
        <label className="media-check"><input type="checkbox" checked={settings.autoDownload} onChange={(event) => update('autoDownload', event.target.checked)} />{t("Enable automatic downloads")}</label>
        <div className="media-settings-checks">{(['photos', 'videos', 'audio', 'documents'] as const).map((key) => <label key={key} className="media-check"><input type="checkbox" checked={settings[key]} disabled={!settings.autoDownload} onChange={(event) => update(key, event.target.checked)} />{t(key[0].toUpperCase() + key.slice(1))}</label>)}</div>
        <label>{t("Maximum file size (MiB)")}<input type="number" min="0" max="2048" step="1" required disabled={!settings.autoDownload} value={settings.maxAutoDownloadBytes / (1024 * 1024)} onChange={(event) => update('maxAutoDownloadBytes', event.target.valueAsNumber * 1024 * 1024)} /></label>
        <label className="media-check"><input type="checkbox" checked={settings.allowMetered} disabled={!settings.autoDownload} onChange={(event) => update('allowMetered', event.target.checked)} />{t("Allow on metered networks")}</label>
        <p className="media-status">{t("Network status is checked by Windows. Unknown network cost never permits automatic downloads. You can always load a message manually.")}</p>
      </fieldset>
      <fieldset disabled={busy}><legend>{t("Emoji appearance")}</legend><div className="media-settings-columns"><label>{t("Font")}<select value={settings.emojiStyle} onChange={(event) => update('emojiStyle', event.target.value as MediaSettings['emojiStyle'])}><option value="system">{t("System emoji")}</option><option value="bundled">{t("Bundled Noto Emoji")}</option></select></label><label>{t("Picker size")}<select value={settings.emojiSize} onChange={(event) => update('emojiSize', event.target.value as MediaSettings['emojiSize'])}><option value="small">{t("Small")}</option><option value="medium">{t("Medium")}</option><option value="large">{t("Large")}</option></select></label></div><p className={`media-emoji-sample media-emoji-${settings.emojiStyle} media-emoji-${settings.emojiSize}`} aria-label={t("Emoji appearance preview")}>😀 👍🏽 🐈 🌻 🎉</p></fieldset>
      <button type="submit" className="primary-button" disabled={busy}>{busy ? t("Working…") : t("Save settings")}</button>
    </form>}
    <section className="media-cache-section" aria-label={t("Encrypted media cache")}><h3>{t("Encrypted media cache")}</h3>{usage && <p>{plural('{count} file', '{count} files', usage.files)} · {t('{size} used · {reserved} reserved for queued attachments', { size: mediaSize(usage.bytes), reserved: mediaSize(usage.pinnedBytes) })}</p>}<p className="media-status">{t("Clearing removes cached media, not Telegram messages. Queued attachments and your chat wallpapers are kept.")}</p>
      {confirmClear ? <div className="media-clear-confirm"><p>{t("Clear downloaded media on this device?")}</p><button type="button" className="secondary-button" disabled={busy} onClick={() => void clear()}>{t("Clear cache")}</button><button type="button" className="text-button" disabled={busy} onClick={() => setConfirmClear(false)}>{t("Keep cache")}</button></div> : <button type="button" className="secondary-button" disabled={busy || !usage} onClick={() => setConfirmClear(true)}>{t("Clear cache…")}</button>}
    </section>
    {notice && <p role="status" className="media-status">{typeof notice === 'function' ? notice() : t(notice)}</p>}
    {error && <div dir="auto" role="alert" className="media-error"><p dir="auto">{t(error)}</p>{!settings && <button type="button" className="text-button" onClick={() => setRevision((value) => value + 1)}>{t("Retry settings")}</button>}</div>}
  </MediaDialog>;
}
