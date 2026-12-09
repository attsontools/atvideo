import { describe, expect, it, vi } from 'vitest';

import { normalizeHostError } from '../src/frontend/errors';
import type { VideoHost } from '../src/frontend/host';
import { downloadMedia } from '../src/frontend/mediaDownload';

type DownloadHost = Pick<VideoHost, 'canSendToAria2' | 'sendToAria2' | 'openExternal' | 'downloadLocal'>;

describe('downloadMedia', () => {
  it('uses local download directly in standalone mode with deduplicated normalized items', async () => {
    const sendToAria2 = vi.fn();
    const openExternal = vi.fn();
    const downloadLocal = vi.fn(async () => ({
      directory: '/home/attson/Downloads',
      files: ['/home/attson/Downloads/demo.mp4']
    }));
    const host: DownloadHost = {
      canSendToAria2: false,
      sendToAria2,
      openExternal,
      downloadLocal
    };

    const result = await downloadMedia(host, [
      {
        url: 'https://v26-web.douyinvod.com/demo.mp4',
        filenameHint: 'demo',
        platform: 'douyin',
        kind: 'video'
      },
      {
        url: 'https://v26-web.douyinvod.com/demo.mp4',
        filenameHint: 'duplicate',
        platform: 'douyin',
        kind: 'video'
      }
    ]);

    expect(sendToAria2).not.toHaveBeenCalled();
    expect(openExternal).not.toHaveBeenCalled();
    expect(downloadLocal).toHaveBeenCalledWith({
      items: [
        {
          url: 'https://v26-web.douyinvod.com/demo.mp4',
          filenameHint: 'demo',
          platform: 'douyin',
          kind: 'video'
        }
      ]
    });
    expect(result).toEqual({
      mode: 'local',
      directory: '/home/attson/Downloads',
      files: ['/home/attson/Downloads/demo.mp4']
    });
  });

  it('prefers Aria2 in plugin mode when available', async () => {
    const sendToAria2 = vi.fn(async () => ({ activationId: 'act-1' }));
    const openExternal = vi.fn();
    const host: DownloadHost = {
      canSendToAria2: true,
      sendToAria2,
      openExternal
    };

    const result = await downloadMedia(host, [
      { url: 'https://cdn.example.com/1.jpg', kind: 'image' },
      { url: 'https://cdn.example.com/2.jpg', kind: 'image' }
    ]);

    expect(sendToAria2).toHaveBeenCalledWith([
      'https://cdn.example.com/1.jpg',
      'https://cdn.example.com/2.jpg'
    ]);
    expect(openExternal).not.toHaveBeenCalled();
    expect(result).toEqual({ mode: 'aria2', count: 2 });
  });

  it.each([
    'HOST_APP_NOT_INSTALLED',
    'HOST_APP_DISABLED',
    'HOST_APP_UNAVAILABLE'
  ])('falls back to browser download when Aria2 fails with %s', async (code) => {
    const sendToAria2 = vi.fn(async () => {
      throw normalizeHostError({ code, message: 'Target application is unavailable' });
    });
    const openExternal = vi.fn(async () => undefined);
    const host: DownloadHost = {
      canSendToAria2: true,
      sendToAria2,
      openExternal
    };

    const result = await downloadMedia(host, [
      { url: 'https://cdn.example.com/a.mp4', kind: 'video' },
      { url: 'https://cdn.example.com/a.mp4', kind: 'video' },
      { url: 'https://cdn.example.com/b.mp4', kind: 'video' }
    ]);

    expect(openExternal).toHaveBeenCalledTimes(2);
    expect(openExternal).toHaveBeenNthCalledWith(1, 'https://cdn.example.com/a.mp4');
    expect(openExternal).toHaveBeenNthCalledWith(2, 'https://cdn.example.com/b.mp4');
    expect(result).toEqual({ mode: 'browser', count: 2 });
  });

  it('does not silently fall back on permission or unexpected Aria2 errors', async () => {
    const sendToAria2 = vi.fn(async () => {
      throw normalizeHostError({
        code: 'HOST_PERMISSION_DENIED',
        message: 'Permission denied'
      });
    });
    const openExternal = vi.fn();
    const host: DownloadHost = {
      canSendToAria2: true,
      sendToAria2,
      openExternal
    };

    await expect(
      downloadMedia(host, [{ url: 'https://cdn.example.com/a.mp4', kind: 'video' }])
    ).rejects.toThrow('Permission denied');
    expect(openExternal).not.toHaveBeenCalled();
  });

  it('rejects empty or invalid urls before calling any download transport', async () => {
    const downloadLocal = vi.fn();
    const openExternal = vi.fn();
    const host: DownloadHost = {
      canSendToAria2: false,
      sendToAria2: vi.fn(),
      openExternal,
      downloadLocal
    };

    await expect(downloadMedia(host, [])).rejects.toThrow('VIDEO_ACTIVATION_INVALID');
    await expect(
      downloadMedia(host, [{ url: 'file:///etc/passwd' }])
    ).rejects.toThrow('VIDEO_ACTIVATION_INVALID');
    expect(downloadLocal).not.toHaveBeenCalled();
    expect(openExternal).not.toHaveBeenCalled();
  });

  it('falls back to browser download only when downloadLocal signals legacy host unsupported', async () => {
    const openExternal = vi.fn(async () => undefined);
    const unsupportedHost: DownloadHost = {
      canSendToAria2: false,
      sendToAria2: vi.fn(),
      openExternal,
      downloadLocal: vi.fn(async () => {
        throw normalizeHostError({
          code: 'VIDEO_LOCAL_DOWNLOAD_UNSUPPORTED',
          message: '当前宿主版本暂不支持内置本地下载'
        });
      })
    };

    const result = await downloadMedia(unsupportedHost, [
      { url: 'https://cdn.example.com/clip.mp4', kind: 'video' }
    ]);
    expect(openExternal).toHaveBeenCalledWith('https://cdn.example.com/clip.mp4');
    expect(result).toEqual({ mode: 'browser', count: 1 });

    const failedHost: DownloadHost = {
      canSendToAria2: false,
      sendToAria2: vi.fn(),
      openExternal: vi.fn(),
      downloadLocal: vi.fn(async () => {
        throw normalizeHostError({
          code: 'DOWNLOAD_HTTP_FAILED',
          message: '下载失败：HTTP 403'
        });
      })
    };
    await expect(
      downloadMedia(failedHost, [{ url: 'https://cdn.example.com/clip.mp4', kind: 'video' }])
    ).rejects.toMatchObject({ code: 'DOWNLOAD_HTTP_FAILED' });
    expect(failedHost.openExternal).not.toHaveBeenCalled();
  });

  it('truncates oversized titles into safe filename hints within host limits', async () => {
    const receivedHints: Array<string | undefined> = [];
    const downloadLocal = vi.fn(async (request: { items: Array<{ filenameHint?: string }> }) => {
      receivedHints.push(request.items[0]?.filenameHint);
      return {
        directory: '/home/attson/Downloads',
        files: ['/home/attson/Downloads/long.mp4']
      };
    });
    const host: DownloadHost = {
      canSendToAria2: false,
      sendToAria2: vi.fn(),
      openExternal: vi.fn(),
      downloadLocal
    };
    const longTitle = '抖音超长文案标题'.repeat(50);

    await downloadMedia(host, [
      {
        url: 'https://v95-aw-web.douyinvod.com/clip.mp4',
        filenameHint: longTitle,
        platform: 'douyin',
        kind: 'video'
      }
    ]);

    const passedHint = receivedHints[0];
    expect(typeof passedHint).toBe('string');
    expect(Array.from(passedHint!).length).toBeLessThanOrEqual(120);
    expect(passedHint!.length).toBeLessThanOrEqual(256);
  });
});
