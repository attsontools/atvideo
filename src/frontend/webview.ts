export type WebviewPartition = 'douyin';

export type WebviewExtractProfile = 'douyin-video';

export interface WebviewSessionOpenRequest {
  partition: WebviewPartition;
  url: string;
  title?: string;
  expectedCookies?: string[];
}

export interface WebviewSessionOpenResult {
  status: 'authenticated' | 'updated' | 'cancelled';
}

export interface WebviewExtractRequest {
  partition: WebviewPartition;
  url: string;
  profile: WebviewExtractProfile;
  timeoutMs?: number;
}

export type WebviewExtractResult =
  | {
      status: 'ok';
      title: string;
      mediaUrl: string;
    }
  | {
      status: 'auth_required';
      message: string;
    };

export interface ExternalWebviewHost {
  openSession(request: WebviewSessionOpenRequest): Promise<WebviewSessionOpenResult>;
  extractMedia(request: WebviewExtractRequest): Promise<WebviewExtractResult>;
  clearSession(partition: WebviewPartition): Promise<void>;
}
