import { readableError } from './errors';
import type { PreviewStreamHandle, PreviewStreamRequest, VideoHost } from './host';

export const PREVIEW_PLAYBACK_ERROR_MESSAGE =
  '当前链接无法直接预览（可能受防盗链、编码格式或代理限制），请点击「下载视频」后观看';

function isDisallowedLocalHost(hostname: string): boolean {
  const lower = hostname.toLowerCase().replace(/^\[|\]$/g, '');
  return (
    lower === 'localhost'
    || lower.endsWith('.localhost')
    || lower.endsWith('.local')
    || lower === '127.0.0.1'
    || lower.startsWith('127.')
    || lower === '::1'
    || lower === '0.0.0.0'
  );
}

export function canInlinePreviewVideo(rawUrl?: string): boolean {
  if (typeof rawUrl !== 'string') return false;
  const trimmed = rawUrl.trim();
  if (!trimmed) return false;
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return false;
  }
  if (parsed.protocol !== 'https:' || parsed.username.length > 0 || parsed.password.length > 0) {
    return false;
  }
  if (!parsed.hostname || isDisallowedLocalHost(parsed.hostname)) {
    return false;
  }
  return true;
}

export function canUseInlinePreview(host: Pick<VideoHost, 'preview'>, rawUrl?: string): boolean {
  return Boolean(host.preview) && canInlinePreviewVideo(rawUrl);
}

export function formatPreviewError(error: unknown): string {
  const reason = readableError(error);
  if (!reason || reason === '未知错误') {
    return PREVIEW_PLAYBACK_ERROR_MESSAGE;
  }
  return `无法启动预览（${reason}），请点击「下载视频」后观看`;
}

export interface PreviewSessionController {
  open(entryId: string, request: PreviewStreamRequest): Promise<PreviewStreamHandle | null>;
  close(entryId: string): Promise<void>;
  releaseAll(): Promise<void>;
  hasActiveStream(entryId: string): boolean;
}

export function createPreviewSessionController(
  host: Pick<VideoHost, 'preview'>
): PreviewSessionController {
  const activeStreams = new Map<string, string>();
  const inFlight = new Map<string, { token: symbol; promise: Promise<PreviewStreamHandle | null> }>();
  const entryGenerations = new Map<string, number>();
  let globalGeneration = 0;

  async function safeRelease(streamId: string): Promise<void> {
    if (!host.preview) return;
    try {
      await host.preview.releaseStream(streamId);
    } catch {
      // Best-effort cleanup; expired or already-released streams must not break UI flows.
    }
  }

  return {
    open(entryId: string, request: PreviewStreamRequest): Promise<PreviewStreamHandle | null> {
      if (!host.preview) {
        return Promise.reject(new Error('当前宿主不支持应用内视频预览'));
      }
      if (!canInlinePreviewVideo(request.url)) {
        return Promise.reject(new Error('仅支持安全公网 HTTPS 视频地址预览'));
      }

      const existingInFlight = inFlight.get(entryId);
      if (existingInFlight) {
        return existingInFlight.promise;
      }

      const expectedGlobalGen = globalGeneration;
      const expectedEntryGen = (entryGenerations.get(entryId) ?? 0) + 1;
      entryGenerations.set(entryId, expectedEntryGen);
      const token = Symbol(entryId);

      const promise = (async (): Promise<PreviewStreamHandle | null> => {
        try {
          const handle = await host.preview!.createStream(request);
          const cancelled =
            globalGeneration !== expectedGlobalGen
            || entryGenerations.get(entryId) !== expectedEntryGen;
          if (cancelled) {
            await safeRelease(handle.streamId);
            return null;
          }
          const previous = activeStreams.get(entryId);
          if (previous && previous !== handle.streamId) {
            void safeRelease(previous);
          }
          activeStreams.set(entryId, handle.streamId);
          return handle;
        } catch (error) {
          const cancelled =
            globalGeneration !== expectedGlobalGen
            || entryGenerations.get(entryId) !== expectedEntryGen;
          if (cancelled) {
            return null;
          }
          throw error;
        } finally {
          if (inFlight.get(entryId)?.token === token) {
            inFlight.delete(entryId);
          }
        }
      })();

      inFlight.set(entryId, { token, promise });
      return promise;
    },

    async close(entryId: string): Promise<void> {
      entryGenerations.set(entryId, (entryGenerations.get(entryId) ?? 0) + 1);
      inFlight.delete(entryId);
      const streamId = activeStreams.get(entryId);
      if (!streamId) return;
      activeStreams.delete(entryId);
      await safeRelease(streamId);
    },

    async releaseAll(): Promise<void> {
      globalGeneration += 1;
      entryGenerations.clear();
      inFlight.clear();
      const ids = Array.from(activeStreams.values());
      activeStreams.clear();
      if (ids.length === 0) return;
      await Promise.allSettled(ids.map((id) => safeRelease(id)));
    },

    hasActiveStream(entryId: string): boolean {
      return activeStreams.has(entryId);
    }
  };
}
