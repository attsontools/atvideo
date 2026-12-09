import { invoke } from '@tauri-apps/api/core';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';

import { normalizeHostError } from './errors';
import type {
  LocalDownloadRequest,
  LocalDownloadResult,
  PreviewStreamHandle,
  PreviewStreamRequest,
  ThemeName,
  VideoHost,
  VideoServiceMethod
} from './host';
import type {
  WebviewExtractRequest,
  WebviewExtractResult,
  WebviewPartition,
  WebviewSessionOpenRequest,
  WebviewSessionOpenResult
} from './webview';

const STORAGE_KEY = 'atvideo.standalone.theme';

export interface StandaloneDependencies {
  invoke(command: string, args?: unknown): Promise<unknown>;
  storage: Pick<Storage, 'getItem'>;
  copyText(text: string): Promise<void>;
  openExternal(url: string): Promise<void>;
}

export function createStandaloneHost(
  dependencies: StandaloneDependencies = browserDependencies()
): VideoHost {
  return {
    mode: 'standalone',
    canSendToAria2: false,
    preview: {
      async createStream(request: PreviewStreamRequest): Promise<PreviewStreamHandle> {
        return await runHostCall(
          () => dependencies.invoke('create_preview_stream', { request })
        ) as PreviewStreamHandle;
      },
      async releaseStream(streamId: string): Promise<void> {
        await runHostCall(() => dependencies.invoke('release_preview_stream', { streamId }));
      }
    },
    webview: {
      async openSession(request: WebviewSessionOpenRequest): Promise<WebviewSessionOpenResult> {
        return await runHostCall(
          () => dependencies.invoke('webview_open_session', { request })
        ) as WebviewSessionOpenResult;
      },
      async extractMedia(request: WebviewExtractRequest): Promise<WebviewExtractResult> {
        return await runHostCall(
          () => dependencies.invoke('webview_extract_media', { request })
        ) as WebviewExtractResult;
      },
      async clearSession(partition: WebviewPartition): Promise<void> {
        await runHostCall(() => dependencies.invoke('webview_clear_session', { partition }));
      }
    },
    async initialize(onTheme) {
      await runHostCall(() => dependencies.invoke('connect_video_service'));
      const theme: ThemeName = dependencies.storage.getItem(STORAGE_KEY) === 'light'
        ? 'light'
        : 'dark';
      onTheme(theme);
      return theme;
    },
    async request<T>(method: VideoServiceMethod, params: Record<string, unknown>): Promise<T> {
      return await runHostCall(() => dependencies.invoke('video_service_request', { method, params })) as T;
    },
    async copyText(text) {
      await runHostCall(() => dependencies.copyText(text));
    },
    async openExternal(url) {
      await runHostCall(() => dependencies.openExternal(url));
    },
    async sendToAria2() {
      throw new Error('VIDEO_ARIA2_HOST_REQUIRED');
    },
    async downloadLocal(request: LocalDownloadRequest): Promise<LocalDownloadResult> {
      return await runHostCall(
        () => dependencies.invoke('download_media_files', { request })
      ) as LocalDownloadResult;
    },
    async openLocalFile(path: string): Promise<void> {
      await runHostCall(() => dependencies.invoke('open_downloaded_file', { path }));
    },
    async revealLocalFile(path: string): Promise<void> {
      await runHostCall(() => dependencies.invoke('reveal_downloaded_file', { path }));
    },
    dispose() {}
  };
}

async function runHostCall<T>(action: () => Promise<T>): Promise<T> {
  try {
    return await action();
  } catch (error) {
    throw normalizeHostError(error);
  }
}

function browserDependencies(): StandaloneDependencies {
  return {
    invoke,
    storage: localStorage,
    async copyText(text) {
      await writeText(text);
    },
    async openExternal(url) {
      await invoke('open_external_url', { url });
    }
  };
}
