import type { ExternalWebviewHost } from './webview';

export type ThemeName = 'dark' | 'light';

export type VideoPlatform = 'douyin' | 'xhs' | 'bilibili' | 'youtube';

export type MediaAssetKind = 'video' | 'audio' | 'image' | 'subtitle';

export interface MediaDownloadItem {
  url: string;
  filenameHint?: string;
  platform?: VideoPlatform;
  kind?: MediaAssetKind;
}

export interface LocalDownloadRequest {
  items: MediaDownloadItem[];
}

export interface LocalDownloadResult {
  directory: string;
  files: string[];
}

export interface PreviewStreamRequest {
  url: string;
  platform?: VideoPlatform;
}

export interface PreviewStreamHandle {
  streamId: string;
  streamUrl: string;
}

export interface PreviewStreamHost {
  createStream(request: PreviewStreamRequest): Promise<PreviewStreamHandle>;
  releaseStream(streamId: string): Promise<void>;
}

export type VideoServiceMethod =
  | 'video.douyin.resolve'
  | 'video.douyin.extract'
  | 'video.xhs.extract'
  | 'video.bilibili.extract'
  | 'video.youtube.extract';

export interface DouyinResult {
  mp4Url: string;
  title: string;
  hasWatermark: boolean;
}

export interface XhsResult {
  title: string;
  noteType: string;
  cover?: string;
  videoUrl?: string;
  imageUrls: string[];
}

export interface BilibiliResult {
  title: string;
  cover?: string;
  uploader?: string;
  bvid: string;
  duration?: number;
  videoUrl?: string;
  audioUrl?: string;
  qualityNote?: string;
}

export interface YoutubeSubtitle {
  language: string;
  name: string;
  url: string;
}

export interface YoutubeResult {
  title: string;
  uploader?: string;
  cover?: string;
  duration?: number;
  videoUrl?: string;
  subtitleUrls: YoutubeSubtitle[];
  notes?: string;
}

export interface ActivationResult {
  activationId: string;
}

export interface VideoHost {
  readonly mode: 'standalone' | 'plugin';
  readonly canSendToAria2: boolean;
  readonly preview?: PreviewStreamHost;
  readonly webview?: ExternalWebviewHost;
  initialize(onTheme: (theme: ThemeName) => void): Promise<ThemeName>;
  request<T>(method: VideoServiceMethod, params: Record<string, unknown>): Promise<T>;
  copyText(text: string): Promise<void>;
  openExternal(url: string): Promise<void>;
  sendToAria2(urls: string[]): Promise<ActivationResult>;
  downloadLocal?(request: LocalDownloadRequest): Promise<LocalDownloadResult>;
  openLocalFile?(path: string): Promise<void>;
  revealLocalFile?(path: string): Promise<void>;
  dispose(): void;
}
