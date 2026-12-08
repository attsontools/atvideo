import { describe, expect, it, vi } from 'vitest';

import { createStandaloneHost } from '../src/frontend/standaloneHost';

describe('standalone video host', () => {
  it('uses the local service and native desktop actions', async () => {
    const invoke = vi.fn(async (command: string, args?: unknown) => {
      if (command === 'connect_video_service') return null;
      expect(command).toBe('video_service_request');
      expect(args).toEqual({
        method: 'video.youtube.extract',
        params: { url: 'https://youtu.be/example', proxy: 'socks5://127.0.0.1:1080' }
      });
      return { title: 'Example', subtitleUrls: [] };
    });
    const copyText = vi.fn(async () => undefined);
    const openExternal = vi.fn(async () => undefined);
    const host = createStandaloneHost({
      invoke,
      storage: { getItem: () => 'light' },
      copyText,
      openExternal
    });
    const themes: string[] = [];

    await expect(host.initialize((theme) => themes.push(theme))).resolves.toBe('light');
    await expect(host.request('video.youtube.extract', {
      url: 'https://youtu.be/example',
      proxy: 'socks5://127.0.0.1:1080'
    })).resolves.toEqual({ title: 'Example', subtitleUrls: [] });
    await host.copyText('copied');
    await host.openExternal('https://example.com/watch');

    expect(host.canSendToAria2).toBe(false);
    expect(themes).toEqual(['light']);
    expect(copyText).toHaveBeenCalledWith('copied');
    expect(openExternal).toHaveBeenCalledWith('https://example.com/watch');
  });

  it('rejects Aria2 handoff without invoking a private standalone protocol', async () => {
    const invoke = vi.fn(async () => null);
    const host = createStandaloneHost({
      invoke,
      storage: { getItem: () => null },
      copyText: async () => undefined,
      openExternal: async () => undefined
    });

    await expect(host.sendToAria2(['https://example.com/video.mp4']))
      .rejects.toThrow('VIDEO_ARIA2_HOST_REQUIRED');
    expect(invoke).not.toHaveBeenCalled();
  });

  it('normalizes structured Tauri command and desktop errors into Error instances', async () => {
    const structuredError = {
      code: 'VIDEO_SERVICE_PAGE_STRUCTURE_CHANGED',
      message: 'URL 中未找到 video id',
      retryable: false
    };
    const host = createStandaloneHost({
      invoke: vi.fn(async () => {
        throw structuredError;
      }),
      storage: { getItem: () => null },
      copyText: vi.fn(async () => {
        throw '剪贴板写入失败';
      }),
      openExternal: vi.fn(async () => {
        throw '打开链接失败：权限不足';
      })
    });

    await expect(host.initialize(() => undefined))
      .rejects.toMatchObject({ message: 'URL 中未找到 video id' });
    await expect(host.initialize(() => undefined)).rejects.toBeInstanceOf(Error);

    await expect(host.request('video.douyin.extract', { url: 'https://www.douyin.com/user/xxx' }))
      .rejects.toBeInstanceOf(Error);
    await expect(host.request('video.douyin.extract', { url: 'https://www.douyin.com/user/xxx' }))
      .rejects.toThrow('URL 中未找到 video id');

    await expect(host.copyText('abc')).rejects.toBeInstanceOf(Error);
    await expect(host.copyText('abc')).rejects.toThrow('剪贴板写入失败');

    await expect(host.openExternal('https://example.com')).rejects.toBeInstanceOf(Error);
    await expect(host.openExternal('https://example.com')).rejects.toThrow('打开链接失败：权限不足');
  });

  it('exposes controlled external webview commands and normalizes webview errors', async () => {
    const invoke = vi.fn(async (command: string, args?: unknown) => {
      if (command === 'webview_open_session') {
        expect(args).toEqual({
          request: {
            partition: 'douyin',
            url: 'https://www.douyin.com/',
            title: '登录抖音',
            expectedCookies: ['sessionid']
          }
        });
        return { status: 'authenticated' };
      }
      if (command === 'webview_extract_media') {
        expect(args).toEqual({
          request: {
            partition: 'douyin',
            url: 'https://www.douyin.com/video/7710637619499093258',
            profile: 'douyin-video'
          }
        });
        return {
          status: 'ok',
          title: '测试视频',
          mediaUrl: 'https://v26-web.douyinvod.com/video.mp4'
        };
      }
      if (command === 'webview_clear_session') {
        expect(args).toEqual({ partition: 'douyin' });
        return null;
      }
      throw { code: 'WEBVIEW_HOST_NOT_ALLOWED', message: '目标主机不在允许的白名单范围内' };
    });

    const host = createStandaloneHost({
      invoke,
      storage: { getItem: () => null },
      copyText: async () => undefined,
      openExternal: async () => undefined
    });

    expect(host.webview).toBeDefined();
    await expect(host.webview!.openSession({
      partition: 'douyin',
      url: 'https://www.douyin.com/',
      title: '登录抖音',
      expectedCookies: ['sessionid']
    })).resolves.toEqual({ status: 'authenticated' });

    await expect(host.webview!.extractMedia({
      partition: 'douyin',
      url: 'https://www.douyin.com/video/7710637619499093258',
      profile: 'douyin-video'
    })).resolves.toEqual({
      status: 'ok',
      title: '测试视频',
      mediaUrl: 'https://v26-web.douyinvod.com/video.mp4'
    });

    await expect(host.webview!.clearSession('douyin')).resolves.toBeUndefined();

    const failingHost = createStandaloneHost({
      invoke: vi.fn(async () => {
        throw { code: 'WEBVIEW_HOST_NOT_ALLOWED', message: '目标主机不在允许的白名单范围内' };
      }),
      storage: { getItem: () => null },
      copyText: async () => undefined,
      openExternal: async () => undefined
    });

    await expect(failingHost.webview!.openSession({
      partition: 'douyin',
      url: 'https://example.com/'
    })).rejects.toMatchObject({
      message: '目标主机不在允许的白名单范围内',
      code: 'WEBVIEW_HOST_NOT_ALLOWED'
    });
  });
});
