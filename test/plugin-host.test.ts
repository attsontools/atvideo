import { describe, expect, expectTypeOf, it, vi } from 'vitest';

import { createPluginHost } from '../src/frontend/pluginHost';
import type { BilibiliResult, YoutubeResult } from '../src/frontend/host';

const capabilities = [
  'host.theme.read',
  'host.video.extract',
  'host.clipboard.write',
  'host.external.open',
  'host.app.activate'
];

describe('plugin video host', () => {
  it('keeps service duration fields numeric', () => {
    expectTypeOf<BilibiliResult['duration']>().toEqualTypeOf<number | undefined>();
    expectTypeOf<YoutubeResult['duration']>().toEqualTypeOf<number | undefined>();
  });

  it('maps video and desktop actions to the approved Host API methods', async () => {
    const call = vi.fn(async (method: string) => {
      if (method === 'host.video.extract') return { title: 'Example', imageUrls: [] };
      if (method === 'host.app.activate') return { accepted: true, activationId: 'activation-1' };
      if (method === 'host.clipboard.writeText') return { copied: true };
      if (method === 'host.external.open') return { opened: true };
      throw new Error(`unexpected method: ${method}`);
    });
    const removeThemeListener = vi.fn();
    const close = vi.fn();
    const host = createPluginHost(async (appId) => {
      expect(appId).toBe('com.attson.video');
      return {
        handshake: async () => ({ theme: 'dark' as const, capabilities }),
        call,
        onThemeChange: () => removeThemeListener,
        close
      };
    });

    await expect(host.initialize(() => undefined)).resolves.toBe('dark');
    await expect(host.request('video.xhs.extract', { url: 'https://xhslink.com/a' }))
      .resolves.toEqual({ title: 'Example', imageUrls: [] });
    await expect(host.copyText('https://example.com/video.mp4')).resolves.toBeUndefined();
    await expect(host.openExternal('https://example.com/watch')).resolves.toBeUndefined();
    await expect(host.sendToAria2(['https://example.com/video.mp4']))
      .resolves.toEqual({ activationId: 'activation-1' });
    expect(host.canSendToAria2).toBe(false);

    expect(call).toHaveBeenNthCalledWith(1, 'host.video.extract', {
      method: 'video.xhs.extract',
      params: { url: 'https://xhslink.com/a' }
    });
    expect(call).toHaveBeenNthCalledWith(2, 'host.clipboard.writeText', {
      text: 'https://example.com/video.mp4'
    });
    expect(call).toHaveBeenNthCalledWith(3, 'host.external.open', {
      url: 'https://example.com/watch'
    });
    expect(call).toHaveBeenNthCalledWith(4, 'host.app.activate', {
      appId: 'com.attson.aria2',
      payload: {
        version: 1,
        kind: 'download.urls',
        urls: ['https://example.com/video.mp4']
      }
    });

    host.dispose();
    expect(removeThemeListener).toHaveBeenCalledOnce();
    expect(close).toHaveBeenCalledOnce();
  });

  it('rejects initialization when any required capability is missing', async () => {
    const close = vi.fn();
    const host = createPluginHost(async () => ({
      handshake: async () => ({
        theme: 'dark' as const,
        capabilities: capabilities.filter((value) => value !== 'host.app.activate')
      }),
      call: async () => ({}),
      onThemeChange: () => () => undefined,
      close
    }));

    await expect(host.initialize(() => undefined))
      .rejects.toThrow('HOST_PERMISSION_DENIED: host.app.activate');
    expect(close).toHaveBeenCalledOnce();
  });

  it('normalizes non-Error rejections from plugin connection into Error instances', async () => {
    const failingConnectHost = createPluginHost(async () => {
      throw { code: 'HOST_UNAVAILABLE', message: '宿主连接失败' };
    });
    await expect(failingConnectHost.initialize(() => undefined)).rejects.toBeInstanceOf(Error);
    await expect(failingConnectHost.initialize(() => undefined)).rejects.toThrow('宿主连接失败');

    const host = createPluginHost(async () => ({
      handshake: async () => ({ theme: 'dark' as const, capabilities }),
      call: async () => {
        throw { code: 'VIDEO_SERVICE_PAGE_STRUCTURE_CHANGED', message: 'URL 中未找到 video id' };
      },
      onThemeChange: () => () => undefined,
      close: () => undefined
    }));

    await host.initialize(() => undefined);
    await expect(host.request('video.douyin.extract', { url: 'https://www.douyin.com/user/xxx' }))
      .rejects.toBeInstanceOf(Error);
    await expect(host.request('video.douyin.extract', { url: 'https://www.douyin.com/user/xxx' }))
      .rejects.toThrow('URL 中未找到 video id');
    await expect(host.copyText('abc')).rejects.toBeInstanceOf(Error);
    await expect(host.openExternal('https://example.com')).rejects.toBeInstanceOf(Error);
    await expect(host.sendToAria2(['https://example.com/video.mp4'])).rejects.toBeInstanceOf(Error);
  });

  it('forwards local media download, open, and reveal to host.video APIs and normalizes legacy host errors', async () => {
    const call = vi.fn(async (method: string, params?: unknown) => {
      if (method === 'host.video.extract') {
        expect(params).toEqual({
          method: 'video.media.download',
          params: {
            items: [
              {
                url: 'https://v95-aw-web.douyinvod.com/clip.mp4',
                filenameHint: 'demo',
                platform: 'douyin',
                kind: 'video'
              }
            ]
          }
        });
        return {
          directory: '/home/attson/Downloads',
          files: ['/home/attson/Downloads/demo.mp4']
        };
      }
      if (method === 'host.video.openDownloadedFile') {
        expect(params).toEqual({ path: '/home/attson/Downloads/demo.mp4' });
        return { opened: true };
      }
      if (method === 'host.video.revealDownloadedFile') {
        expect(params).toEqual({ path: '/home/attson/Downloads/demo.mp4' });
        return { revealed: true };
      }
      throw new Error(`unexpected method: ${method}`);
    });
    const host = createPluginHost(async () => ({
      handshake: async () => ({ theme: 'dark' as const, capabilities }),
      call,
      onThemeChange: () => () => undefined,
      close: () => undefined
    }));
    await host.initialize(() => undefined);

    await expect(host.downloadLocal!({
      items: [
        {
          url: 'https://v95-aw-web.douyinvod.com/clip.mp4',
          filenameHint: 'demo',
          platform: 'douyin',
          kind: 'video'
        }
      ]
    })).resolves.toEqual({
      directory: '/home/attson/Downloads',
      files: ['/home/attson/Downloads/demo.mp4']
    });
    await expect(host.openLocalFile!('/home/attson/Downloads/demo.mp4')).resolves.toBeUndefined();
    await expect(host.revealLocalFile!('/home/attson/Downloads/demo.mp4')).resolves.toBeUndefined();

    for (const legacyCode of [
      'HOST_VIDEO_METHOD_DENIED',
      'NATIVE_SERVICE_METHOD_NOT_FOUND',
      'HOST_METHOD_NOT_FOUND',
      'VIDEO_SERVICE_METHOD_NOT_FOUND'
    ]) {
      const legacyHost = createPluginHost(async () => ({
        handshake: async () => ({ theme: 'dark' as const, capabilities }),
        call: async () => {
          throw { code: legacyCode, message: 'not supported' };
        },
        onThemeChange: () => () => undefined,
        close: () => undefined
      }));
      await legacyHost.initialize(() => undefined);
      await expect(legacyHost.downloadLocal!({
        items: [{ url: 'https://v95-aw-web.douyinvod.com/clip.mp4' }]
      })).rejects.toMatchObject({ code: 'VIDEO_LOCAL_DOWNLOAD_UNSUPPORTED' });
    }
  });

  it('forwards preview stream create/release to host.video APIs and normalizes legacy host errors', async () => {
    const call = vi.fn(async (method: string, params?: unknown) => {
      if (method === 'host.video.createPreviewStream') {
        expect(params).toEqual({
          url: 'https://v95-aw-web.douyinvod.com/clip.mp4',
          platform: 'douyin'
        });
        return {
          streamId: 'stream-1',
          streamUrl: 'http://127.0.0.1:1234/s/t/__host_streams/stream-1'
        };
      }
      if (method === 'host.video.releasePreviewStream') {
        expect(params).toEqual({ streamId: 'stream-1' });
        return { released: true };
      }
      throw new Error(`unexpected method: ${method}`);
    });
    const host = createPluginHost(async () => ({
      handshake: async () => ({ theme: 'dark' as const, capabilities }),
      call,
      onThemeChange: () => () => undefined,
      close: () => undefined
    }));
    await host.initialize(() => undefined);

    expect(host.preview).toBeDefined();
    await expect(host.preview!.createStream({
      url: 'https://v95-aw-web.douyinvod.com/clip.mp4',
      platform: 'douyin'
    })).resolves.toEqual({
      streamId: 'stream-1',
      streamUrl: 'http://127.0.0.1:1234/s/t/__host_streams/stream-1'
    });
    await expect(host.preview!.releaseStream('stream-1')).resolves.toBeUndefined();

    const legacyHost = createPluginHost(async () => ({
      handshake: async () => ({ theme: 'dark' as const, capabilities }),
      call: async () => {
        throw { code: 'HOST_METHOD_NOT_FOUND', message: 'Host API method was not found' };
      },
      onThemeChange: () => () => undefined,
      close: () => undefined
    }));
    await legacyHost.initialize(() => undefined);
    await expect(legacyHost.preview!.createStream({
      url: 'https://v95-aw-web.douyinvod.com/clip.mp4'
    })).rejects.toMatchObject({
      code: 'VIDEO_PREVIEW_UNSUPPORTED',
      message: '当前宿主版本暂不支持应用内视频预览'
    });
    await expect(legacyHost.preview!.releaseStream('stream-1')).resolves.toBeUndefined();
  });

  it('forwards controlled external webview calls to host.video APIs and normalizes legacy host errors', async () => {
    const call = vi.fn(async (method: string, params?: unknown) => {
      if (method === 'host.video.webviewOpenSession') {
        expect(params).toEqual({
          partition: 'douyin',
          url: 'https://www.douyin.com/',
          title: '登录抖音',
          expectedCookies: ['sessionid', 'sessionid_ss']
        });
        return { status: 'authenticated' };
      }
      if (method === 'host.video.webviewExtractMedia') {
        expect(params).toEqual({
          partition: 'douyin',
          url: 'https://www.douyin.com/video/7710637619499093258',
          profile: 'douyin-video',
          timeoutMs: 15000
        });
        return {
          status: 'ok',
          title: '测试标题',
          mediaUrl: 'https://v26-web.douyinvod.com/video/test.mp4'
        };
      }
      if (method === 'host.video.webviewClearSession') {
        expect(params).toEqual({ partition: 'douyin' });
        return { cleared: true };
      }
      throw new Error(`unexpected method: ${method}`);
    });
    const host = createPluginHost(async () => ({
      handshake: async () => ({ theme: 'dark' as const, capabilities }),
      call,
      onThemeChange: () => () => undefined,
      close: () => undefined
    }));
    await host.initialize(() => undefined);

    expect(host.webview).toBeDefined();
    await expect(host.webview!.openSession({
      partition: 'douyin',
      url: 'https://www.douyin.com/',
      title: '登录抖音',
      expectedCookies: ['sessionid', 'sessionid_ss']
    })).resolves.toEqual({ status: 'authenticated' });
    await expect(host.webview!.extractMedia({
      partition: 'douyin',
      url: 'https://www.douyin.com/video/7710637619499093258',
      profile: 'douyin-video',
      timeoutMs: 15000
    })).resolves.toEqual({
      status: 'ok',
      title: '测试标题',
      mediaUrl: 'https://v26-web.douyinvod.com/video/test.mp4'
    });
    await expect(host.webview!.clearSession('douyin')).resolves.toBeUndefined();

    const legacyHost = createPluginHost(async () => ({
      handshake: async () => ({ theme: 'dark' as const, capabilities }),
      call: async () => {
        throw { code: 'HOST_METHOD_NOT_FOUND', message: 'Host API method was not found' };
      },
      onThemeChange: () => () => undefined,
      close: () => undefined
    }));
    await legacyHost.initialize(() => undefined);
    for (const action of [
      () => legacyHost.webview!.openSession({ partition: 'douyin', url: 'https://www.douyin.com/' }),
      () => legacyHost.webview!.extractMedia({
        partition: 'douyin',
        url: 'https://www.douyin.com/video/1',
        profile: 'douyin-video'
      }),
      () => legacyHost.webview!.clearSession('douyin')
    ]) {
      await expect(action()).rejects.toMatchObject({
        code: 'WEBVIEW_UNSUPPORTED',
        message: '当前宿主版本暂不支持内置抖音登录，请升级 AT Tool'
      });
    }
  });
});
