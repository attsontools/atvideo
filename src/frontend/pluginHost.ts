import type {
  ActivationResult,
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
import { buildDownloadActivation } from './downloadActivation';
import { getHostErrorCode, normalizeHostError } from './errors';
import { VIDEO_LOCAL_DOWNLOAD_UNSUPPORTED } from './mediaDownload';

const APP_ID = 'com.attson.video';
const ARIA2_APP_ID = 'com.attson.aria2';
const REQUIRED_CAPABILITIES = [
  'host.theme.read',
  'host.video.extract',
  'host.clipboard.write',
  'host.external.open',
  'host.app.activate'
] as const;

const LEGACY_LOCAL_DOWNLOAD_UNSUPPORTED_CODES = new Set([
  'HOST_VIDEO_METHOD_DENIED',
  'NATIVE_SERVICE_METHOD_NOT_FOUND',
  'HOST_METHOD_NOT_FOUND',
  'VIDEO_SERVICE_METHOD_NOT_FOUND'
]);

const LEGACY_PREVIEW_UNSUPPORTED_CODES = new Set([
  'HOST_METHOD_NOT_FOUND',
  'HOST_VIDEO_PREVIEW_UNAVAILABLE'
]);

const LEGACY_WEBVIEW_UNSUPPORTED_CODES = new Set([
  'HOST_METHOD_NOT_FOUND',
  'HOST_VIDEO_WEBVIEW_UNAVAILABLE'
]);

function normalizeLegacyWebviewError(error: unknown): never {
  const code = getHostErrorCode(error);
  if (code && LEGACY_WEBVIEW_UNSUPPORTED_CODES.has(code)) {
    throw normalizeHostError({
      code: 'WEBVIEW_UNSUPPORTED',
      message: '当前宿主版本暂不支持内置抖音登录，请升级 AT Tool'
    });
  }
  throw error;
}

interface PluginHandshake {
  theme: ThemeName;
  capabilities: string[];
}

interface PluginConnection {
  handshake(): Promise<PluginHandshake>;
  call(method: string, params?: unknown): Promise<unknown>;
  onThemeChange(listener: (theme: ThemeName) => void): () => void;
  close(): void;
}

type ConnectPlugin = (appId: string) => Promise<PluginConnection>;

export function createPluginHost(connect: ConnectPlugin): VideoHost {
  let connection: PluginConnection | null = null;
  let removeThemeListener: (() => void) | null = null;

  function requireConnection(): PluginConnection {
    if (!connection) throw new Error('VIDEO_SERVICE_NOT_CONNECTED');
    return connection;
  }

  return {
    mode: 'plugin',
    canSendToAria2: false,
    preview: {
      async createStream(request: PreviewStreamRequest): Promise<PreviewStreamHandle> {
        try {
          const raw = asRecord(await runPluginCall(() => requireConnection().call(
            'host.video.createPreviewStream',
            request.platform ? { url: request.url, platform: request.platform } : { url: request.url }
          )));
          if (typeof raw.streamId !== 'string' || typeof raw.streamUrl !== 'string') {
            throw invalidResponse();
          }
          return {
            streamId: raw.streamId,
            streamUrl: raw.streamUrl
          };
        } catch (error) {
          const code = getHostErrorCode(error);
          if (code && LEGACY_PREVIEW_UNSUPPORTED_CODES.has(code)) {
            throw normalizeHostError({
              code: 'VIDEO_PREVIEW_UNSUPPORTED',
              message: '当前宿主版本暂不支持应用内视频预览'
            });
          }
          throw error;
        }
      },
      async releaseStream(streamId: string): Promise<void> {
        try {
          const raw = asRecord(await runPluginCall(() => requireConnection().call(
            'host.video.releasePreviewStream',
            { streamId }
          )));
          if (raw.released !== true) throw invalidResponse();
        } catch (error) {
          const code = getHostErrorCode(error);
          if (code && LEGACY_PREVIEW_UNSUPPORTED_CODES.has(code)) {
            return;
          }
          throw error;
        }
      }
    },
    webview: {
      async openSession(request: WebviewSessionOpenRequest): Promise<WebviewSessionOpenResult> {
        try {
          const payload: Record<string, unknown> = {
            partition: request.partition,
            url: request.url
          };
          if (request.title !== undefined) payload.title = request.title;
          if (request.expectedCookies !== undefined) {
            payload.expectedCookies = request.expectedCookies;
          }
          const raw = asRecord(await runPluginCall(() => requireConnection().call(
            'host.video.webviewOpenSession',
            payload
          )));
          if (
            raw.status !== 'authenticated'
            && raw.status !== 'updated'
            && raw.status !== 'cancelled'
          ) {
            throw invalidResponse();
          }
          return { status: raw.status };
        } catch (error) {
          normalizeLegacyWebviewError(error);
        }
      },
      async extractMedia(request: WebviewExtractRequest): Promise<WebviewExtractResult> {
        try {
          const payload: Record<string, unknown> = {
            partition: request.partition,
            url: request.url,
            profile: request.profile
          };
          if (request.timeoutMs !== undefined) payload.timeoutMs = request.timeoutMs;
          const raw = asRecord(await runPluginCall(() => requireConnection().call(
            'host.video.webviewExtractMedia',
            payload
          )));
          if (
            raw.status === 'ok'
            && typeof raw.title === 'string'
            && typeof raw.mediaUrl === 'string'
          ) {
            return {
              status: 'ok',
              title: raw.title,
              mediaUrl: raw.mediaUrl
            };
          }
          if (raw.status === 'auth_required' && typeof raw.message === 'string') {
            return {
              status: 'auth_required',
              message: raw.message
            };
          }
          throw invalidResponse();
        } catch (error) {
          normalizeLegacyWebviewError(error);
        }
      },
      async clearSession(partition: WebviewPartition): Promise<void> {
        try {
          const raw = asRecord(await runPluginCall(() => requireConnection().call(
            'host.video.webviewClearSession',
            { partition }
          )));
          if (raw.cleared !== true) throw invalidResponse();
        } catch (error) {
          normalizeLegacyWebviewError(error);
        }
      }
    },
    async initialize(onTheme) {
      removeThemeListener?.();
      connection?.close();
      removeThemeListener = null;
      connection = await runPluginCall(() => connect(APP_ID));
      const handshake = await runPluginCall(() => connection!.handshake());
      const missing = REQUIRED_CAPABILITIES.find(
        (capability) => !handshake.capabilities.includes(capability)
      );
      if (missing) {
        connection.close();
        connection = null;
        throw new Error(`HOST_PERMISSION_DENIED: ${missing}`);
      }
      removeThemeListener = connection.onThemeChange(onTheme);
      onTheme(handshake.theme);
      return handshake.theme;
    },
    async request<T>(method: VideoServiceMethod, params: Record<string, unknown>): Promise<T> {
      return await runPluginCall(() => requireConnection().call('host.video.extract', { method, params })) as T;
    },
    async copyText(text) {
      const result = asRecord(await runPluginCall(() => requireConnection().call('host.clipboard.writeText', { text })));
      if (result.copied !== true) throw invalidResponse();
    },
    async openExternal(url) {
      const result = asRecord(await runPluginCall(() => requireConnection().call('host.external.open', { url })));
      if (result.opened !== true) throw invalidResponse();
    },
    async sendToAria2(urls): Promise<ActivationResult> {
      const payload = buildDownloadActivation(urls);
      const result = asRecord(await runPluginCall(() => requireConnection().call('host.app.activate', {
        appId: ARIA2_APP_ID,
        payload
      })));
      if (result.accepted !== true || typeof result.activationId !== 'string') {
        throw invalidResponse();
      }
      return { activationId: result.activationId };
    },
    async downloadLocal(request: LocalDownloadRequest): Promise<LocalDownloadResult> {
      try {
        const raw = asRecord(await runPluginCall(() => requireConnection().call('host.video.extract', {
          method: 'video.media.download',
          params: { items: request.items }
        })));
        if (
          typeof raw.directory !== 'string'
          || !Array.isArray(raw.files)
          || !raw.files.every((item) => typeof item === 'string')
        ) {
          throw invalidResponse();
        }
        return {
          directory: raw.directory,
          files: raw.files
        };
      } catch (error) {
        const code = getHostErrorCode(error);
        if (code && LEGACY_LOCAL_DOWNLOAD_UNSUPPORTED_CODES.has(code)) {
          throw normalizeHostError({
            code: VIDEO_LOCAL_DOWNLOAD_UNSUPPORTED,
            message: '当前宿主版本暂不支持内置本地下载'
          });
        }
        throw error;
      }
    },
    async openLocalFile(path: string): Promise<void> {
      const result = asRecord(await runPluginCall(() => requireConnection().call('host.video.openDownloadedFile', {
        path
      })));
      if (result.opened !== true) throw invalidResponse();
    },
    async revealLocalFile(path: string): Promise<void> {
      const result = asRecord(await runPluginCall(() => requireConnection().call('host.video.revealDownloadedFile', {
        path
      })));
      if (result.revealed !== true) throw invalidResponse();
    },
    dispose() {
      removeThemeListener?.();
      removeThemeListener = null;
      connection?.close();
      connection = null;
    }
  };
}

async function runPluginCall<T>(action: () => Promise<T>): Promise<T> {
  try {
    return await action();
  } catch (error) {
    throw normalizeHostError(error);
  }
}

function asRecord(value: unknown): Record<string, unknown> {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw invalidResponse();
  return value as Record<string, unknown>;
}

function invalidResponse(): Error {
  return new Error('VIDEO_HOST_RESPONSE_INVALID');
}
