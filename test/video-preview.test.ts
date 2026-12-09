import { describe, expect, it, vi } from 'vitest';

import tauriConfig from '../src-tauri/tauri.conf.json';
import type { PreviewStreamHandle, VideoHost } from '../src/frontend/host';
import {
  canInlinePreviewVideo,
  canUseInlinePreview,
  createPreviewSessionController,
  formatPreviewError,
  PREVIEW_PLAYBACK_ERROR_MESSAGE
} from '../src/frontend/videoPreview';

function createDeferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe('inline video preview', () => {
  it('allows only credential-free non-local https media urls', () => {
    expect(canInlinePreviewVideo('https://v26-web.douyinvod.com/video/clip.mp4')).toBe(true);
    expect(canInlinePreviewVideo('  https://cdn.example.com/a.mp4?token=1  ')).toBe(true);

    expect(canInlinePreviewVideo(undefined)).toBe(false);
    expect(canInlinePreviewVideo('')).toBe(false);
    expect(canInlinePreviewVideo('http://v26-web.douyinvod.com/video/clip.mp4')).toBe(false);
    expect(canInlinePreviewVideo('file:///tmp/demo.mp4')).toBe(false);
    expect(canInlinePreviewVideo('javascript:alert(1)')).toBe(false);
    expect(canInlinePreviewVideo('blob:https://www.douyin.com/123')).toBe(false);
    expect(canInlinePreviewVideo('data:video/mp4;base64,AAAA')).toBe(false);
    expect(canInlinePreviewVideo('https://user:pass@cdn.example.com/a.mp4')).toBe(false);
    expect(canInlinePreviewVideo('https://localhost/video.mp4')).toBe(false);
    expect(canInlinePreviewVideo('https://demo.local/video.mp4')).toBe(false);
    expect(canInlinePreviewVideo('https://127.0.0.1/video.mp4')).toBe(false);
    expect(canInlinePreviewVideo('https://[::1]/video.mp4')).toBe(false);
  });

  it('requires host preview capability for inline preview availability', () => {
    const withPreview: Pick<VideoHost, 'preview'> = {
      preview: {
        createStream: vi.fn(),
        releaseStream: vi.fn()
      }
    };
    const withoutPreview: Pick<VideoHost, 'preview'> = {};

    expect(canUseInlinePreview(withPreview, 'https://v95-aw-web.douyinvod.com/a.mp4')).toBe(true);
    expect(canUseInlinePreview(withoutPreview, 'https://v95-aw-web.douyinvod.com/a.mp4')).toBe(false);
    expect(canUseInlinePreview(withPreview, 'http://v95-aw-web.douyinvod.com/a.mp4')).toBe(false);
  });

  it('restricts standalone Tauri media-src CSP to self, blob, and loopback preview proxy', () => {
    const csp = tauriConfig.app.security.csp;
    const mediaDirective = csp
      .split(';')
      .map((part) => part.trim())
      .find((part) => part.startsWith('media-src '));

    expect(mediaDirective).toBe("media-src 'self' blob: http://127.0.0.1:*");
    expect(mediaDirective).not.toMatch(/\bhttps:/);
    expect(mediaDirective).not.toMatch(/\bhttp:(?!\/\/127\.0\.0\.1:\*)/);
    expect(mediaDirective).not.toMatch(/(?:^|\s)\*(?:\s|$)/);
  });

  it('dedupes in-flight open requests and releases handles on close and releaseAll', async () => {
    const deferred = createDeferred<PreviewStreamHandle>();
    const createStream = vi.fn(() => deferred.promise);
    const releaseStream = vi.fn(async () => undefined);
    const controller = createPreviewSessionController({
      preview: { createStream, releaseStream }
    });

    const first = controller.open('douyin:1', {
      url: 'https://v95-aw-web.douyinvod.com/clip.mp4',
      platform: 'douyin'
    });
    const duplicate = controller.open('douyin:1', {
      url: 'https://v95-aw-web.douyinvod.com/clip.mp4',
      platform: 'douyin'
    });

    expect(createStream).toHaveBeenCalledTimes(1);
    deferred.resolve({
      streamId: 'stream-1',
      streamUrl: 'http://127.0.0.1:41234/stream/stream-1'
    });

    const [h1, h2] = await Promise.all([first, duplicate]);
    expect(h1).toEqual(h2);
    expect(controller.hasActiveStream('douyin:1')).toBe(true);

    await controller.close('douyin:1');
    expect(controller.hasActiveStream('douyin:1')).toBe(false);
    expect(releaseStream).toHaveBeenCalledWith('stream-1');
  });

  it('releases orphaned handles if closed or reset while createStream is still in flight', async () => {
    const deferredClose = createDeferred<PreviewStreamHandle>();
    const deferredReset = createDeferred<PreviewStreamHandle>();
    const createStream = vi
      .fn<() => Promise<PreviewStreamHandle>>()
      .mockReturnValueOnce(deferredClose.promise)
      .mockReturnValueOnce(deferredReset.promise);
    const releaseStream = vi.fn(async () => undefined);
    const controller = createPreviewSessionController({
      preview: { createStream, releaseStream }
    });

    const openingOne = controller.open('douyin:1', {
      url: 'https://v95-aw-web.douyinvod.com/one.mp4',
      platform: 'douyin'
    });
    await controller.close('douyin:1');
    deferredClose.resolve({
      streamId: 'orphan-1',
      streamUrl: 'http://127.0.0.1:41234/stream/orphan-1'
    });

    await expect(openingOne).resolves.toBeNull();
    expect(releaseStream).toHaveBeenCalledWith('orphan-1');
    expect(controller.hasActiveStream('douyin:1')).toBe(false);

    const openingTwo = controller.open('bilibili:2', {
      url: 'https://upos-sz-mirrorcos.bilivideo.com/two.mp4',
      platform: 'bilibili'
    });
    await controller.releaseAll();
    deferredReset.resolve({
      streamId: 'orphan-2',
      streamUrl: 'http://127.0.0.1:41234/stream/orphan-2'
    });

    await expect(openingTwo).resolves.toBeNull();
    expect(releaseStream).toHaveBeenCalledWith('orphan-2');
    expect(controller.hasActiveStream('bilibili:2')).toBe(false);
  });

  it('releases all active handles in batch and formats preview errors cleanly', async () => {
    const createStream = vi
      .fn<() => Promise<PreviewStreamHandle>>()
      .mockResolvedValueOnce({
        streamId: 'id-a',
        streamUrl: 'http://127.0.0.1:41234/stream/id-a'
      })
      .mockResolvedValueOnce({
        streamId: 'id-b',
        streamUrl: 'http://127.0.0.1:41234/stream/id-b'
      });
    const releaseStream = vi.fn(async () => undefined);
    const controller = createPreviewSessionController({
      preview: { createStream, releaseStream }
    });

    await controller.open('e1', { url: 'https://cdn.example.com/1.mp4', platform: 'douyin' });
    await controller.open('e2', { url: 'https://cdn.example.com/2.mp4', platform: 'xhs' });
    await controller.releaseAll();

    expect(releaseStream).toHaveBeenCalledWith('id-a');
    expect(releaseStream).toHaveBeenCalledWith('id-b');
    expect(controller.hasActiveStream('e1')).toBe(false);
    expect(controller.hasActiveStream('e2')).toBe(false);

    expect(formatPreviewError(new Error('网络超时'))).toContain('网络超时');
    expect(formatPreviewError(undefined)).toBe(PREVIEW_PLAYBACK_ERROR_MESSAGE);
  });

  it('starts a fresh stream when reopened after close or releaseAll while first open is still pending', async () => {
    const firstDeferred = createDeferred<PreviewStreamHandle>();
    const secondDeferred = createDeferred<PreviewStreamHandle>();
    const thirdDeferred = createDeferred<PreviewStreamHandle>();
    const fourthDeferred = createDeferred<PreviewStreamHandle>();
    const createStream = vi
      .fn<() => Promise<PreviewStreamHandle>>()
      .mockReturnValueOnce(firstDeferred.promise)
      .mockReturnValueOnce(secondDeferred.promise)
      .mockReturnValueOnce(thirdDeferred.promise)
      .mockReturnValueOnce(fourthDeferred.promise);
    const releaseStream = vi.fn(async () => undefined);
    const controller = createPreviewSessionController({
      preview: { createStream, releaseStream }
    });

    // open -> close -> open before first settles
    const p1 = controller.open('douyin:1', {
      url: 'https://v95-aw-web.douyinvod.com/v1.mp4',
      platform: 'douyin'
    });
    await controller.close('douyin:1');
    const p2 = controller.open('douyin:1', {
      url: 'https://v95-aw-web.douyinvod.com/v2.mp4',
      platform: 'douyin'
    });

    expect(createStream).toHaveBeenCalledTimes(2);
    firstDeferred.resolve({
      streamId: 'stale-1',
      streamUrl: 'http://127.0.0.1:41234/stream/stale-1'
    });
    secondDeferred.resolve({
      streamId: 'fresh-2',
      streamUrl: 'http://127.0.0.1:41234/stream/fresh-2'
    });

    await expect(p1).resolves.toBeNull();
    await expect(p2).resolves.toEqual({
      streamId: 'fresh-2',
      streamUrl: 'http://127.0.0.1:41234/stream/fresh-2'
    });
    expect(releaseStream).toHaveBeenCalledWith('stale-1');
    expect(controller.hasActiveStream('douyin:1')).toBe(true);

    // open -> releaseAll -> open before third settles
    await controller.close('douyin:1');
    const p3 = controller.open('douyin:1', {
      url: 'https://v95-aw-web.douyinvod.com/v3.mp4',
      platform: 'douyin'
    });
    await controller.releaseAll();
    const p4 = controller.open('douyin:1', {
      url: 'https://v95-aw-web.douyinvod.com/v4.mp4',
      platform: 'douyin'
    });

    expect(createStream).toHaveBeenCalledTimes(4);
    thirdDeferred.resolve({
      streamId: 'stale-3',
      streamUrl: 'http://127.0.0.1:41234/stream/stale-3'
    });
    fourthDeferred.resolve({
      streamId: 'fresh-4',
      streamUrl: 'http://127.0.0.1:41234/stream/fresh-4'
    });

    await expect(p3).resolves.toBeNull();
    await expect(p4).resolves.toEqual({
      streamId: 'fresh-4',
      streamUrl: 'http://127.0.0.1:41234/stream/fresh-4'
    });
    expect(releaseStream).toHaveBeenCalledWith('stale-3');
    expect(controller.hasActiveStream('douyin:1')).toBe(true);
  });
});
