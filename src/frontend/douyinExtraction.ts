import { getHostErrorCode } from './errors';
import type { DouyinResult, VideoHost } from './host';
import type { WebviewSessionOpenResult } from './webview';

type RequestHost = Pick<VideoHost, 'request' | 'webview'>;

const DOUYIN_PARTITION = 'douyin' as const;
const DOUYIN_EXTRACT_PROFILE = 'douyin-video' as const;
const DOUYIN_LOGIN_URL = 'https://www.douyin.com/';
const DOUYIN_LOGIN_TITLE = '登录抖音（完成后关闭窗口自动重试）';
const DOUYIN_EXPECTED_COOKIES = ['sessionid', 'sessionid_ss'];
const PAGE_STRUCTURE_ERROR_CODE = 'VIDEO_SERVICE_PAGE_STRUCTURE_CHANGED';

export class DouyinAuthRequiredError extends Error {
  readonly code = 'WEBVIEW_AUTH_REQUIRED';

  constructor(message: string) {
    super(message);
    this.name = 'DouyinAuthRequiredError';
  }
}

export function isDouyinAuthRequiredError(error: unknown): error is DouyinAuthRequiredError {
  return error instanceof DouyinAuthRequiredError;
}

export function canUseDouyinWebview(host: Pick<VideoHost, 'webview'>): boolean {
  return Boolean(host.webview);
}

export async function openDouyinLoginSession(
  host: Pick<VideoHost, 'webview'>
): Promise<WebviewSessionOpenResult> {
  if (!host.webview) {
    throw new Error('当前环境不支持内置登录窗口');
  }
  return await host.webview.openSession({
    partition: DOUYIN_PARTITION,
    url: DOUYIN_LOGIN_URL,
    title: DOUYIN_LOGIN_TITLE,
    expectedCookies: [...DOUYIN_EXPECTED_COOKIES]
  });
}

export async function clearDouyinSession(host: Pick<VideoHost, 'webview'>): Promise<void> {
  if (!host.webview) {
    throw new Error('当前环境不支持清除内置登录态');
  }
  await host.webview.clearSession(DOUYIN_PARTITION);
}

export function extractDouyinVideoId(rawUrl: string): string | null {
  try {
    const parsed = new URL(rawUrl);
    const pathMatch = parsed.pathname.match(/\/video\/(\d+)/);
    if (pathMatch) return pathMatch[1];
    const modalId = parsed.searchParams.get('modal_id');
    if (modalId && /^\d+$/.test(modalId)) return modalId;
    return null;
  } catch {
    const fallbackMatch = rawUrl.match(/\/video\/(\d+)/);
    return fallbackMatch ? fallbackMatch[1] : null;
  }
}

function normalizeWebviewMediaUrl(rawUrl: string): { mp4Url: string; hasWatermark: boolean } {
  if (rawUrl.includes('playwm')) {
    return { mp4Url: rawUrl.replace('playwm', 'play'), hasWatermark: false };
  }
  if (rawUrl.includes('/play/') || rawUrl.includes('/play?') || rawUrl.includes('douyinvod.com')) {
    return { mp4Url: rawUrl, hasWatermark: false };
  }
  return { mp4Url: rawUrl, hasWatermark: true };
}

export async function extractDouyin(host: RequestHost, sourceUrl: string) {
  const resolvedUrl = new URL(sourceUrl).hostname === 'v.douyin.com'
    ? await host.request<string>('video.douyin.resolve', { url: sourceUrl })
    : sourceUrl;
  const videoId = extractDouyinVideoId(resolvedUrl);

  try {
    const result = await host.request<DouyinResult>('video.douyin.extract', { url: resolvedUrl });
    return { pageUrl: resolvedUrl, result };
  } catch (error) {
    if (
      !videoId
      || !host.webview
      || getHostErrorCode(error) !== PAGE_STRUCTURE_ERROR_CODE
    ) {
      throw error;
    }

    const canonicalUrl = `https://www.douyin.com/video/${videoId}`;
    const webviewResult = await host.webview.extractMedia({
      partition: DOUYIN_PARTITION,
      url: canonicalUrl,
      profile: DOUYIN_EXTRACT_PROFILE
    });

    if (webviewResult.status === 'auth_required') {
      throw new DouyinAuthRequiredError(webviewResult.message);
    }

    const { mp4Url, hasWatermark } = normalizeWebviewMediaUrl(webviewResult.mediaUrl);
    const title = webviewResult.title.trim() || `douyin_${videoId}`;
    return {
      pageUrl: canonicalUrl,
      result: {
        mp4Url,
        title,
        hasWatermark
      }
    };
  }
}
