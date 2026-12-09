import { buildDownloadActivation } from './downloadActivation';
import { getHostErrorCode } from './errors';
import type { MediaDownloadItem, VideoHost } from './host';

type DownloadHost = Pick<
  VideoHost,
  'canSendToAria2' | 'sendToAria2' | 'openExternal' | 'downloadLocal'
>;

export type MediaDownloadResult =
  | { mode: 'aria2'; count: number }
  | { mode: 'local'; directory: string; files: string[] }
  | { mode: 'browser'; count: number };

export const VIDEO_LOCAL_DOWNLOAD_UNSUPPORTED = 'VIDEO_LOCAL_DOWNLOAD_UNSUPPORTED';

const ARIA2_FALLBACK_CODES = new Set([
  'HOST_APP_NOT_INSTALLED',
  'HOST_APP_DISABLED',
  'HOST_APP_UNAVAILABLE'
]);

const MAX_FILENAME_HINT_CHARS = 120;

function normalizeFilenameHint(hint?: string): string | undefined {
  if (typeof hint !== 'string') return undefined;
  const trimmed = hint.trim();
  if (!trimmed) return undefined;
  return Array.from(trimmed).slice(0, MAX_FILENAME_HINT_CHARS).join('');
}

function normalizeDownloadItems(items: MediaDownloadItem[]): MediaDownloadItem[] {
  const { urls } = buildDownloadActivation(items.map((item) => item.url));
  const itemByUrl = new Map<string, MediaDownloadItem>();
  for (const item of items) {
    const normalizedUrl = new URL(item.url.trim()).toString();
    if (!itemByUrl.has(normalizedUrl)) {
      const filenameHint = normalizeFilenameHint(item.filenameHint);
      itemByUrl.set(normalizedUrl, {
        ...item,
        url: normalizedUrl,
        ...(filenameHint ? { filenameHint } : { filenameHint: undefined })
      });
    }
  }
  return urls.map((url) => itemByUrl.get(url) ?? { url });
}

function shouldFallbackFromAria2(error: unknown): boolean {
  const code = getHostErrorCode(error);
  return code !== undefined && ARIA2_FALLBACK_CODES.has(code);
}

async function runDefaultDownload(
  host: DownloadHost,
  items: MediaDownloadItem[]
): Promise<MediaDownloadResult> {
  if (host.downloadLocal) {
    try {
      const saved = await host.downloadLocal({ items });
      return {
        mode: 'local',
        directory: saved.directory,
        files: saved.files
      };
    } catch (error) {
      if (getHostErrorCode(error) !== VIDEO_LOCAL_DOWNLOAD_UNSUPPORTED) {
        throw error;
      }
    }
  }
  for (const item of items) {
    await host.openExternal(item.url);
  }
  return { mode: 'browser', count: items.length };
}

export async function downloadMedia(
  host: DownloadHost,
  rawItems: MediaDownloadItem[]
): Promise<MediaDownloadResult> {
  const items = normalizeDownloadItems(rawItems);
  if (host.canSendToAria2) {
    try {
      await host.sendToAria2(items.map((item) => item.url));
      return { mode: 'aria2', count: items.length };
    } catch (error) {
      if (!shouldFallbackFromAria2(error)) {
        throw error;
      }
    }
  }
  return await runDefaultDownload(host, items);
}
