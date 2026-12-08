import { describe, expect, it, vi } from 'vitest';

import {
  canUseDouyinWebview,
  clearDouyinSession,
  DouyinAuthRequiredError,
  extractDouyin,
  isDouyinAuthRequiredError,
  openDouyinLoginSession
} from '../src/frontend/douyinExtraction';
import { normalizeHostError } from '../src/frontend/errors';
import type { VideoHost } from '../src/frontend/host';
import type { ExternalWebviewHost } from '../src/frontend/webview';

function hostWithRequest(
  request: VideoHost['request'],
  webview?: ExternalWebviewHost
): Pick<VideoHost, 'request' | 'webview'> {
  return { request, webview };
}

describe('extractDouyin', () => {
  it('extracts a canonical Douyin page without sending it through short-link resolution', async () => {
    const request = vi.fn(async () => ({
      mp4Url: 'https://cdn.example/video.mp4',
      title: 'Direct page',
      hasWatermark: false
    })) as VideoHost['request'];

    const result = await extractDouyin(
      hostWithRequest(request),
      'https://www.douyin.com/video/7650383172730932515'
    );

    expect(request).toHaveBeenCalledTimes(1);
    expect(request).toHaveBeenCalledWith('video.douyin.extract', {
      url: 'https://www.douyin.com/video/7650383172730932515'
    });
    expect(result.pageUrl).toBe('https://www.douyin.com/video/7650383172730932515');
  });

  it('resolves a Douyin short link before extracting its canonical page', async () => {
    const request = vi.fn(async (method: string) => {
      if (method === 'video.douyin.resolve') {
        return 'https://www.douyin.com/video/7650383172730932515';
      }
      return {
        mp4Url: 'https://cdn.example/video.mp4',
        title: 'Short link',
        hasWatermark: false
      };
    }) as VideoHost['request'];

    const result = await extractDouyin(hostWithRequest(request), 'https://v.douyin.com/abc/');

    expect(request).toHaveBeenNthCalledWith(1, 'video.douyin.resolve', {
      url: 'https://v.douyin.com/abc/'
    });
    expect(request).toHaveBeenNthCalledWith(2, 'video.douyin.extract', {
      url: 'https://www.douyin.com/video/7650383172730932515'
    });
    expect(result.pageUrl).toBe('https://www.douyin.com/video/7650383172730932515');
  });

  it('falls back to controlled webview with canonical single-video url and removes playwm watermark', async () => {
    const request = vi.fn(async () => {
      throw normalizeHostError({
        code: 'VIDEO_SERVICE_PAGE_STRUCTURE_CHANGED',
        message: '未在页面数据中找到视频 URL',
        retryable: false
      });
    }) as VideoHost['request'];
    const extractMedia = vi.fn(async () => ({
      status: 'ok' as const,
      title: '测试视频标题',
      mediaUrl: 'https://aweme.snssdk.com/aweme/v1/playwm/?video_id=abc'
    }));
    const webview: ExternalWebviewHost = {
      openSession: vi.fn(),
      extractMedia,
      clearSession: vi.fn()
    };

    const extracted = await extractDouyin(
      hostWithRequest(request, webview),
      'https://www.douyin.com/jingxuan?modal_id=7710637619499093258'
    );

    expect(extractMedia).toHaveBeenCalledWith({
      partition: 'douyin',
      url: 'https://www.douyin.com/video/7710637619499093258',
      profile: 'douyin-video'
    });
    expect(extracted.pageUrl).toBe('https://www.douyin.com/video/7710637619499093258');
    expect(extracted.result).toEqual({
      title: '测试视频标题',
      mp4Url: 'https://aweme.snssdk.com/aweme/v1/play/?video_id=abc',
      hasWatermark: false
    });
  });

  it('does not invoke webview when the url lacks a video id or fails with invalid params', async () => {
    const extractMedia = vi.fn();
    const webview: ExternalWebviewHost = {
      openSession: vi.fn(),
      extractMedia,
      clearSession: vi.fn()
    };

    const missingIdRequest = vi.fn(async () => {
      throw normalizeHostError({
        code: 'VIDEO_SERVICE_PAGE_STRUCTURE_CHANGED',
        message: 'URL 中未找到 video id',
        retryable: false
      });
    }) as VideoHost['request'];

    await expect(
      extractDouyin(hostWithRequest(missingIdRequest, webview), 'https://www.douyin.com/user/xxx')
    ).rejects.toThrow('URL 中未找到 video id');
    expect(extractMedia).not.toHaveBeenCalled();

    const invalidParamsRequest = vi.fn(async () => {
      throw normalizeHostError({
        code: 'VIDEO_SERVICE_INVALID_PARAMS',
        message: 'video service parameters are invalid',
        retryable: false
      });
    }) as VideoHost['request'];

    await expect(
      extractDouyin(
        hostWithRequest(invalidParamsRequest, webview),
        'https://www.douyin.com/video/7710637619499093258'
      )
    ).rejects.toThrow('video service parameters are invalid');
    expect(extractMedia).not.toHaveBeenCalled();
  });

  it('throws DouyinAuthRequiredError when webview requires login or verification', async () => {
    const request = vi.fn(async () => {
      throw normalizeHostError({
        code: 'VIDEO_SERVICE_PAGE_STRUCTURE_CHANGED',
        message: '未在页面数据中找到视频 URL',
        retryable: false
      });
    }) as VideoHost['request'];
    const webview: ExternalWebviewHost = {
      openSession: vi.fn(),
      extractMedia: vi.fn(async () => ({
        status: 'auth_required' as const,
        message: '抖音页面需要登录或完成验证'
      })),
      clearSession: vi.fn()
    };

    let caught: unknown;
    try {
      await extractDouyin(
        hostWithRequest(request, webview),
        'https://www.douyin.com/jingxuan?modal_id=7710637619499093258'
      );
    } catch (error) {
      caught = error;
    }

    expect(caught).toBeInstanceOf(DouyinAuthRequiredError);
    expect(isDouyinAuthRequiredError(caught)).toBe(true);
    expect((caught as Error).message).toBe('抖音页面需要登录或完成验证');
  });

  it('encapsulates douyin webview login and session clearing away from UI components', async () => {
    const openSession = vi.fn(async () => ({ status: 'authenticated' as const }));
    const clearSession = vi.fn(async () => undefined);
    const webview: ExternalWebviewHost = {
      openSession,
      extractMedia: vi.fn(),
      clearSession
    };
    const host = hostWithRequest(vi.fn() as VideoHost['request'], webview);

    expect(canUseDouyinWebview(host)).toBe(true);
    expect(canUseDouyinWebview(hostWithRequest(vi.fn() as VideoHost['request']))).toBe(false);

    await expect(openDouyinLoginSession(host)).resolves.toEqual({ status: 'authenticated' });
    expect(openSession).toHaveBeenCalledWith({
      partition: 'douyin',
      url: 'https://www.douyin.com/',
      title: '登录抖音（完成后关闭窗口自动重试）',
      expectedCookies: ['sessionid', 'sessionid_ss']
    });

    await expect(clearDouyinSession(host)).resolves.toBeUndefined();
    expect(clearSession).toHaveBeenCalledWith('douyin');
  });
});
