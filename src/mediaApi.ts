import { invoke, isTauri } from '@tauri-apps/api/core';
import type { ApiError, OutboxItem, MessageFormat } from './api';
import { toApiError } from './api';

export type MediaKind = 'photo' | 'video' | 'document' | 'audio' | 'voice' | 'round' | 'sticker' | 'animation';
export type MediaQuality = 'original' | 'high' | 'balanced' | 'small';
export interface MediaAsset {
  id: string;
  accountId: string;
  name: string;
  mimeType: string;
  kind: string;
  size: number;
  duration: number;
  width: number;
  height: number;
  protected?: boolean;
}
export interface MediaSettings {
  photoQuality: string;
  videoQuality: string;
  autoDownload: boolean;
  photos: boolean;
  videos: boolean;
  audio: boolean;
  documents: boolean;
  maxAutoDownloadBytes: number;
  allowMetered: boolean;
  emojiStyle: 'system' | 'bundled';
  emojiSize: 'small' | 'medium' | 'large';
}
export interface MediaCacheUsage { bytes: number; files: number; pinnedBytes: number }
export interface MediaCacheClear { bytes: number; files: number }
export interface MessageMedia {
  accountId: string;
  chatId: string;
  messageId: number;
  kind: string;
  name: string;
  mimeType: string;
  size: number;
  duration: number;
  width: number;
  height: number;
  groupedId: string | null;
  protected: boolean;
  assetId: string | null;
}
export interface MediaGalleryPage { items: MessageMedia[]; nextBeforeId: number | null; hasMore: boolean }
export interface MediaCatalogItem {
  id: string;
  name: string;
  emoji: string;
  kind: string;
  mimeType: string;
  fileId: string;
  assetId: string | null;
  setId: string | null;
}
export interface StickerPack { id: string; title: string; shortName: string }
export interface UploadProgress { accountId: string; clientId: string; assetId: string; uploadedBytes: number; totalBytes: number }

async function mediaInvoke<T>(command: string, args: Record<string, unknown>): Promise<T> {
  if (!isTauri()) throw { code: 'desktop_required', message: 'Open RustGram desktop to use Telegram media.' };
  try { return await invoke<T>(command, args); }
  catch (cause: unknown) {
    throw typeof cause === 'string' ? { code: 'media_error', message: cause } : toApiError(cause);
  }
}
export function stageMedia(accountId: string, path: string, kind: string, quality: string): Promise<MediaAsset> {
  return mediaInvoke('stage_media', { accountId, path, kind, quality });
}
export async function stageMediaBytes(accountId: string, name: string, mimeType: string, kind: string, quality: string, data: Uint8Array): Promise<MediaAsset> {
  if (data.byteLength === 0 || data.byteLength > 64 * 1024 * 1024) {
    throw { code: 'media_too_large', message: 'Browser media must be between 1 byte and 64 MiB. Select larger files from disk.' } satisfies ApiError;
  }
  const token = await mediaInvoke<string>('begin_media_stage', { accountId, name, mimeType, kind, quality });
  try {
    for (let offset = 0; offset < data.byteLength; offset += 512 * 1024) {
      const chunk = data.subarray(offset, Math.min(data.byteLength, offset + 512 * 1024));
      await mediaInvoke('append_media_stage_chunk', { accountId, token, bytes: Array.from(chunk) });
    }
    return await mediaInvoke<MediaAsset>('finish_media_stage', { accountId, token });
  } catch (cause) {
    await mediaInvoke('cancel_media_stage', { accountId, token }).catch(() => undefined);
    throw cause;
  }
}
export function readMediaChunk(accountId: string, assetId: string, offset: number, length: number): Promise<number[]> {
  return mediaInvoke('read_media_chunk', { accountId, assetId, offset, length });
}
export async function assetBlob(accountId: string, asset: MediaAsset, signal?: AbortSignal): Promise<Blob> {
  if (asset.accountId !== accountId || !Number.isSafeInteger(asset.size) || asset.size < 0) throw new Error('Invalid media asset.');
  if (asset.size > 64 * 1024 * 1024) throw new Error('This media is too large to open in memory. Save it to disk instead.');
  const chunks: BlobPart[] = [];
  for (let offset = 0; offset < asset.size;) {
    signal?.throwIfAborted();
    const length = Math.min(512 * 1024, asset.size - offset);
    const bytes = await readMediaChunk(accountId, asset.id, offset, length);
    signal?.throwIfAborted();
    if (bytes.length !== length) throw new Error('The saved media file is incomplete. Download it again.');
    chunks.push(new Uint8Array(bytes));
    offset += length;
  }
  return new Blob(chunks, { type: asset.mimeType });
}
export function getMediaSettings(accountId: string): Promise<MediaSettings> { return mediaInvoke('get_media_settings', { accountId }); }
export function setMediaSettings(accountId: string, settings: MediaSettings): Promise<MediaSettings> { return mediaInvoke('set_media_settings', { accountId, settings }); }
export function mediaCacheUsage(accountId: string): Promise<MediaCacheUsage> { return mediaInvoke('media_cache_usage', { accountId }); }
export function clearMediaCache(accountId: string): Promise<MediaCacheClear> { return mediaInvoke('clear_media_cache', { accountId }); }
export function setChatWallpaper(accountId: string, chatId: string, assetId: string | null): Promise<void> { return mediaInvoke('set_chat_wallpaper', { accountId, chatId, assetId }); }
export function getChatWallpaper(accountId: string, chatId: string): Promise<MediaAsset | null> { return mediaInvoke('get_chat_wallpaper', { accountId, chatId }); }
export function queueMedia(accountId: string, chatId: string, clientId: string, assetIds: string[], caption: string, format: MessageFormat, replyToId: number | null, silent: boolean): Promise<OutboxItem> {
  return mediaInvoke('queue_media', { accountId, chatId, clientId, assetIds, caption, format, replyToId, silent });
}
export function getMessageMedia(accountId: string, chatId: string, messageId: number): Promise<MessageMedia | null> { return mediaInvoke('get_message_media', { accountId, chatId, messageId }); }
export function cacheMessageMedia(accountId: string, chatId: string, messageId: number, automatic = false): Promise<MediaAsset> { return mediaInvoke('cache_message_media', { accountId, chatId, messageId, automatic }); }
export function getMediaGallery(accountId: string, chatId: string, filter: string, beforeId: number | null = null): Promise<MediaGalleryPage> { return mediaInvoke('get_media_gallery', { accountId, chatId, filter, beforeId }); }
export function listStickerPacks(accountId: string): Promise<StickerPack[]> { return mediaInvoke('list_sticker_packs', { accountId }); }
export function searchMediaCatalog(accountId: string, kind: 'sticker' | 'gif', query: string, setId: string | null = null, favorites = false): Promise<MediaCatalogItem[]> { return mediaInvoke('search_media_catalog', { accountId, kind, query, setId, favorites }); }
export function cacheCatalogMedia(accountId: string, item: MediaCatalogItem): Promise<MediaAsset> { return mediaInvoke('cache_catalog_media', { accountId, item }); }
export function stageCatalogMedia(accountId: string, item: MediaCatalogItem): Promise<MediaAsset> { return mediaInvoke('stage_catalog_media', { accountId, item }); }
export function setMediaFavorite(accountId: string, item: MediaCatalogItem, favorite: boolean): Promise<void> { return mediaInvoke('set_media_favorite', { accountId, item, favorite }); }
