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
    expect(host.preview).toBeDefined();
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

  it('forwards local downloads to download_media_files and normalizes download errors', async () => {
    const invoke = vi.fn(async (command: string, args?: unknown) => {
      expect(command).toBe('download_media_files');
      expect(args).toEqual({
        request: {
          items: [
            {
              url: 'https://v26-web.douyinvod.com/demo.mp4',
              filenameHint: '第387集',
              platform: 'douyin',
              kind: 'video'
            }
          ]
        }
      });
      return {
        directory: '/home/attson/Downloads',
        files: ['/home/attson/Downloads/第387集.mp4']
      };
    });
    const host = createStandaloneHost({
      invoke,
      storage: { getItem: () => null },
      copyText: async () => undefined,
      openExternal: async () => undefined
    });

    expect(host.downloadLocal).toBeDefined();
    await expect(host.downloadLocal!({
      items: [
        {
          url: 'https://v26-web.douyinvod.com/demo.mp4',
          filenameHint: '第387集',
          platform: 'douyin',
          kind: 'video'
        }
      ]
    })).resolves.toEqual({
      directory: '/home/attson/Downloads',
      files: ['/home/attson/Downloads/第387集.mp4']
    });

    const failingHost = createStandaloneHost({
      invoke: vi.fn(async () => {
        throw { code: 'DOWNLOAD_HTTP_FAILED', message: '下载失败：HTTP 403', retryable: false };
      }),
      storage: { getItem: () => null },
      copyText: async () => undefined,
      openExternal: async () => undefined
    });
    await expect(failingHost.downloadLocal!({
      items: [{ url: 'https://v26-web.douyinvod.com/demo.mp4' }]
    })).rejects.toMatchObject({
      code: 'DOWNLOAD_HTTP_FAILED',
      message: '下载失败：HTTP 403'
    });
  });

  it('forwards local file open and file manager reveal commands and normalizes errors', async () => {
    const invoke = vi.fn(async (command: string, args?: unknown) => {
      if (command === 'open_downloaded_file') {
        expect(args).toEqual({ path: '/home/attson/Downloads/demo.mp4' });
        return null;
      }
      if (command === 'reveal_downloaded_file') {
        expect(args).toEqual({ path: '/home/attson/Downloads/demo.mp4' });
        return null;
      }
      throw { code: 'DOWNLOAD_PATH_OUTSIDE_DIR', message: '仅允许打开下载目录内的文件' };
    });
    const host = createStandaloneHost({
      invoke,
      storage: { getItem: () => null },
      copyText: async () => undefined,
      openExternal: async () => undefined
    });

    await expect(host.openLocalFile!('/home/attson/Downloads/demo.mp4')).resolves.toBeUndefined();
    await expect(host.revealLocalFile!('/home/attson/Downloads/demo.mp4')).resolves.toBeUndefined();

    const failingHost = createStandaloneHost({
      invoke: vi.fn(async () => {
        throw { code: 'DOWNLOAD_PATH_OUTSIDE_DIR', message: '仅允许打开下载目录内的文件' };
      }),
      storage: { getItem: () => null },
      copyText: async () => undefined,
      openExternal: async () => undefined
    });
    await expect(failingHost.openLocalFile!('/etc/passwd')).rejects.toMatchObject({
      code: 'DOWNLOAD_PATH_OUTSIDE_DIR',
      message: '仅允许打开下载目录内的文件'
    });
  });

  it('forwards preview stream create and release commands and normalizes errors', async () => {
    const invoke = vi.fn(async (command: string, args?: unknown) => {
      if (command === 'create_preview_stream') {
        expect(args).toEqual({
          request: {
            url: 'https://v95-aw-web.douyinvod.com/demo.mp4',
            platform: 'douyin'
          }
        });
        return {
          streamId: '11111111-1111-4111-8111-111111111111',
          streamUrl: 'http://127.0.0.1:45678/stream/11111111-1111-4111-8111-111111111111'
        };
      }
      if (command === 'release_preview_stream') {
        expect(args).toEqual({ streamId: '11111111-1111-4111-8111-111111111111' });
        return null;
      }
      throw new Error(`unexpected command: ${command}`);
    });

    const host = createStandaloneHost({
      invoke,
      storage: { getItem: () => null },
      copyText: async () => undefined,
      openExternal: async () => undefined
    });

    const handle = await host.preview!.createStream({
      url: 'https://v95-aw-web.douyinvod.com/demo.mp4',
      platform: 'douyin'
    });
    expect(handle.streamUrl).toBe(
      'http://127.0.0.1:45678/stream/11111111-1111-4111-8111-111111111111'
    );
    await expect(host.preview!.releaseStream(handle.streamId)).resolves.toBeUndefined();

    const failingHost = createStandaloneHost({
      invoke: vi.fn(async () => {
        throw {
          code: 'PREVIEW_TARGET_DENIED',
          message: '不允许访问私有、环回或元数据 IP 地址',
          retryable: false
        };
      }),
      storage: { getItem: () => null },
      copyText: async () => undefined,
      openExternal: async () => undefined
    });

    await expect(failingHost.preview!.createStream({
      url: 'https://127.0.0.1/secret.mp4',
      platform: 'douyin'
    })).rejects.toMatchObject({
      code: 'PREVIEW_TARGET_DENIED',
      message: '不允许访问私有、环回或元数据 IP 地址'
    });
  });
});
