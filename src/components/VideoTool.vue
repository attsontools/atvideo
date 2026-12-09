<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue';
import { NButton, NInput } from 'naive-ui';

import type {
  BilibiliResult,
  MediaAssetKind,
  MediaDownloadItem,
  VideoHost,
  XhsResult,
  YoutubeResult
} from '../frontend/host';
import {
  canUseDouyinWebview,
  clearDouyinSession,
  extractDouyin,
  isDouyinAuthRequiredError,
  openDouyinLoginSession
} from '../frontend/douyinExtraction';
import { readableError } from '../frontend/errors';
import { downloadMedia } from '../frontend/mediaDownload';
import {
  extractVideoLinks,
  platformName,
  type VideoLink,
  type VideoPlatform
} from '../frontend/videoLinks';
import {
  canUseInlinePreview,
  createPreviewSessionController,
  formatPreviewError,
  PREVIEW_PLAYBACK_ERROR_MESSAGE
} from '../frontend/videoPreview';

interface MediaInfo {
  title: string;
  cover?: string;
  videoUrl?: string;
  audioUrl?: string;
  imageUrls?: string[];
  subtitles?: YoutubeResult['subtitleUrls'];
  hasWatermark?: boolean;
  uploader?: string;
  notes?: string;
}

interface DownloadedRecord {
  slot: string;
  kind: MediaAssetKind;
  directory: string;
  files: string[];
}

interface Entry {
  id: string;
  platform: VideoPlatform;
  sourceUrl: string;
  pageUrl: string;
  status: 'pending' | 'ok' | 'fail';
  info?: MediaInfo;
  error?: string;
  authRequired?: boolean;
  downloaded?: DownloadedRecord[];
  previewOpen?: boolean;
  previewLoading?: boolean;
  previewStreamUrl?: string;
  previewError?: string;
}

const props = defineProps<{ host: VideoHost }>();
const previewController = createPreviewSessionController(props.host);
const raw = ref('');
const youtubeProxy = ref('');
const entries = ref<Entry[]>([]);
const truncatedCount = ref(0);
const feedback = ref<{ kind: 'success' | 'error' | 'info'; text: string } | null>(null);
const douyinAuthBusy = ref(false);
const downloadingKeys = ref<string[]>([]);
let debounceTimer: ReturnType<typeof setTimeout> | undefined;
let runGeneration = 0;
let feedbackTimer: ReturnType<typeof setTimeout> | undefined;

watch(raw, () => {
  clearTimeout(debounceTimer);
  debounceTimer = setTimeout(extractNow, 300);
});

onBeforeUnmount(() => {
  runGeneration += 1;
  clearTimeout(debounceTimer);
  clearTimeout(feedbackTimer);
  void previewController.releaseAll();
});

const hasInput = computed(() => raw.value.trim().length > 0);
const hasYoutube = computed(() => entries.value.some((entry) => entry.platform === 'youtube'));
const hasDouyin = computed(() => entries.value.some((entry) => entry.platform === 'douyin'));
const canManageDouyinSession = computed(() => canUseDouyinWebview(props.host));
const hasDouyinAuthFailure = computed(() =>
  entries.value.some(
    (entry) => entry.platform === 'douyin' && entry.status === 'fail' && entry.authRequired
  )
);
const pendingCount = computed(() => entries.value.filter((entry) => entry.status === 'pending').length);
const isExtracting = computed(() => pendingCount.value > 0);
const successCount = computed(() => entries.value.filter((entry) => entry.status === 'ok').length);
const failureCount = computed(() => entries.value.filter((entry) => entry.status === 'fail').length);

function extractNow() {
  clearTimeout(debounceTimer);
  void previewController.releaseAll();
  const extracted = extractVideoLinks(raw.value);
  truncatedCount.value = extracted.truncatedCount;
  const generation = ++runGeneration;
  entries.value = extracted.links.map((link) => ({
    id: `${link.platform}:${link.url}`,
    platform: link.platform,
    sourceUrl: link.url,
    pageUrl: link.url,
    status: 'pending'
  }));
  void resolveLinks(generation, extracted.links);
}

async function resolveLinks(generation: number, links: VideoLink[]) {
  let cursor = 0;
  const worker = async () => {
    while (generation === runGeneration) {
      const link = links[cursor++];
      if (!link) return;
      await resolveLink(generation, link);
    }
  };
  await Promise.all(Array.from({ length: Math.min(4, links.length) }, worker));
}

async function resolveLink(generation: number, link: VideoLink) {
  try {
    if (link.platform === 'douyin') {
      const { pageUrl, result } = await extractDouyin(props.host, link.url);
      if (generation !== runGeneration) return;
      updateEntry(link, { pageUrl });
      updateEntryForRun(generation, link, {
        status: 'ok',
        error: undefined,
        authRequired: false,
        info: {
          title: result.title,
          videoUrl: result.mp4Url,
          hasWatermark: result.hasWatermark
        }
      });
      return;
    }
    if (link.platform === 'xhs') {
      const result = await props.host.request<XhsResult>('video.xhs.extract', { url: link.url });
      updateEntryForRun(generation, link, {
        status: 'ok',
        info: {
          title: result.title,
          cover: result.cover,
          videoUrl: result.videoUrl,
          imageUrls: result.imageUrls,
          notes: result.noteType === 'video' ? undefined : '图文帖：可批量下载全部图片'
        }
      });
      return;
    }
    if (link.platform === 'bilibili') {
      const result = await props.host.request<BilibiliResult>('video.bilibili.extract', { url: link.url });
      updateEntryForRun(generation, link, {
        pageUrl: `https://www.bilibili.com/video/${result.bvid}`,
        status: 'ok',
        info: {
          title: result.title,
          cover: result.cover,
          uploader: result.uploader,
          videoUrl: result.videoUrl,
          audioUrl: result.audioUrl,
          notes: result.qualityNote
        }
      });
      return;
    }
    const proxy = youtubeProxy.value.trim();
    const result = await props.host.request<YoutubeResult>('video.youtube.extract', {
      url: link.url,
      ...(proxy ? { proxy } : {})
    });
    updateEntryForRun(generation, link, {
      status: 'ok',
      info: {
        title: result.title,
        cover: result.cover,
        uploader: result.uploader,
        videoUrl: result.videoUrl,
        subtitles: result.subtitleUrls,
        notes: result.notes
      }
    });
  } catch (error) {
    updateEntryForRun(generation, link, {
      status: 'fail',
      error: readableError(error),
      authRequired: link.platform === 'douyin' && isDouyinAuthRequiredError(error)
    });
  }
}

async function loginDouyinAndRetry() {
  if (!canManageDouyinSession.value || douyinAuthBusy.value) return;
  douyinAuthBusy.value = true;
  const generation = runGeneration;
  try {
    const result = await openDouyinLoginSession(props.host);
    if (generation !== runGeneration) return;
    if (result.status === 'cancelled') {
      showFeedback('info', '已取消登录抖音');
      return;
    }
    const failedDouyinLinks: VideoLink[] = [];
    for (const entry of entries.value) {
      if (entry.platform === 'douyin' && entry.status === 'fail') {
        const link: VideoLink = { platform: 'douyin', url: entry.sourceUrl };
        updateEntryForRun(generation, link, {
          status: 'pending',
          error: undefined,
          authRequired: false
        });
        failedDouyinLinks.push(link);
      }
    }
    if (failedDouyinLinks.length > 0) {
      showFeedback('success', '抖音登录态已更新，正在自动重试失败链接');
      void resolveLinks(generation, failedDouyinLinks);
    } else {
      showFeedback('success', '抖音登录态已更新');
    }
  } catch (error) {
    showFeedback('error', `打开抖音登录窗口失败：${readableError(error)}`);
  } finally {
    douyinAuthBusy.value = false;
  }
}

async function clearDouyinLogin() {
  if (!canManageDouyinSession.value || douyinAuthBusy.value) return;
  douyinAuthBusy.value = true;
  try {
    await clearDouyinSession(props.host);
    showFeedback('success', '已清除本地抖音登录态');
  } catch (error) {
    showFeedback('error', `清除抖音登录态失败：${readableError(error)}`);
  } finally {
    douyinAuthBusy.value = false;
  }
}

function updateEntry(link: VideoLink, patch: Partial<Entry>) {
  const index = entries.value.findIndex((entry) => entry.id === `${link.platform}:${link.url}`);
  if (index < 0) return;
  entries.value[index] = { ...entries.value[index], ...patch };
}

function updateEntryForRun(generation: number, link: VideoLink, patch: Partial<Entry>) {
  if (generation !== runGeneration) return;
  updateEntry(link, patch);
}

function clearAll() {
  runGeneration += 1;
  void previewController.releaseAll();
  raw.value = '';
  entries.value = [];
  truncatedCount.value = 0;
  feedback.value = null;
}

async function copyText(text: string, successText = '已复制') {
  try {
    await props.host.copyText(text);
    showFeedback('success', successText);
  } catch (error) {
    showFeedback('error', `复制失败：${readableError(error)}`);
  }
}

async function openPage(entry: Entry) {
  try {
    await props.host.openExternal(entry.pageUrl);
    showFeedback('success', '已交给系统默认浏览器打开');
  } catch (error) {
    showFeedback('error', `打开失败：${readableError(error)}。可使用旁边的复制页面。`);
  }
}

function isDownloading(actionKey: string): boolean {
  return downloadingKeys.value.includes(actionKey);
}

function fileBasename(filePath: string): string {
  const parts = filePath.split(/[/\\]/);
  return parts[parts.length - 1] || filePath;
}

function recordDownloaded(generation: number, entryId: string, record: DownloadedRecord) {
  if (generation !== runGeneration) return;
  const index = entries.value.findIndex((entry) => entry.id === entryId);
  if (index < 0) return;
  const current = entries.value[index];
  const next = [
    ...(current.downloaded ?? []).filter((item) => item.slot !== record.slot),
    record
  ];
  entries.value[index] = { ...current, downloaded: next };
}

async function openDownloaded(path: string) {
  if (!props.host.openLocalFile) return;
  try {
    await props.host.openLocalFile(path);
  } catch (error) {
    showFeedback('error', `打开文件失败：${readableError(error)}`);
  }
}

async function revealDownloaded(path: string) {
  if (!props.host.revealLocalFile) return;
  try {
    await props.host.revealLocalFile(path);
  } catch (error) {
    showFeedback('error', `打开文件管理器失败：${readableError(error)}`);
  }
}

async function downloadAssets(
  entryId: string,
  slot: string,
  kind: MediaAssetKind,
  items: MediaDownloadItem[]
) {
  const actionKey = `${entryId}:${slot}`;
  if (isDownloading(actionKey)) return;
  const generation = runGeneration;
  downloadingKeys.value = [...downloadingKeys.value, actionKey];
  if (!props.host.canSendToAria2 && props.host.downloadLocal) {
    showFeedback('info', '正在下载到下载目录…');
  }
  try {
    const result = await downloadMedia(props.host, items);
    if (result.mode === 'aria2') {
      showFeedback('success', `已发送 ${result.count} 个链接到 Aria2`);
      return;
    }
    if (result.mode === 'local') {
      recordDownloaded(generation, entryId, {
        slot,
        kind,
        directory: result.directory,
        files: result.files
      });
      if (result.files.length === 1) {
        showFeedback('success', `已下载到下载目录：${fileBasename(result.files[0])}`);
      } else {
        showFeedback('success', `已下载 ${result.files.length} 个文件到下载目录（${result.directory}）`);
      }
      return;
    }
    showFeedback('info', `当前宿主暂不支持内置下载，已交给系统默认浏览器下载（${result.count} 个链接）`);
  } catch (error) {
    showFeedback('error', `下载失败：${readableError(error)}`);
  } finally {
    downloadingKeys.value = downloadingKeys.value.filter((key) => key !== actionKey);
  }
}

function canPreviewEntry(entry: Entry): boolean {
  return canUseInlinePreview(props.host, entry.info?.videoUrl);
}

async function togglePreview(entryId: string) {
  const index = entries.value.findIndex((entry) => entry.id === entryId);
  if (index < 0) return;
  const current = entries.value[index];
  if (current.previewOpen || current.previewLoading) {
    entries.value[index] = {
      ...current,
      previewOpen: false,
      previewLoading: false,
      previewStreamUrl: undefined,
      previewError: undefined
    };
    void previewController.close(entryId);
    return;
  }

  const videoUrl = current.info?.videoUrl;
  if (!videoUrl) return;

  entries.value[index] = {
    ...current,
    previewOpen: true,
    previewLoading: true,
    previewStreamUrl: undefined,
    previewError: undefined
  };

  try {
    const handle = await previewController.open(entryId, {
      url: videoUrl,
      platform: current.platform
    });
    if (!handle) return;
    const nextIndex = entries.value.findIndex((entry) => entry.id === entryId);
    if (nextIndex < 0 || !entries.value[nextIndex].previewOpen) {
      void previewController.close(entryId);
      return;
    }
    entries.value[nextIndex] = {
      ...entries.value[nextIndex],
      previewLoading: false,
      previewStreamUrl: handle.streamUrl,
      previewError: undefined
    };
  } catch (error) {
    const nextIndex = entries.value.findIndex((entry) => entry.id === entryId);
    if (nextIndex < 0 || !entries.value[nextIndex].previewOpen) return;
    entries.value[nextIndex] = {
      ...entries.value[nextIndex],
      previewLoading: false,
      previewStreamUrl: undefined,
      previewError: formatPreviewError(error)
    };
  }
}

function onPreviewError(entryId: string) {
  const index = entries.value.findIndex((entry) => entry.id === entryId);
  if (index < 0) return;
  const current = entries.value[index];
  if (!current.previewOpen) return;
  entries.value[index] = {
    ...current,
    previewError: PREVIEW_PLAYBACK_ERROR_MESSAGE
  };
}

function clearPreviewError(entryId: string) {
  const index = entries.value.findIndex((entry) => entry.id === entryId);
  if (index < 0) return;
  const current = entries.value[index];
  if (!current.previewError) return;
  entries.value[index] = { ...current, previewError: undefined };
}

function showFeedback(kind: 'success' | 'error' | 'info', text: string) {
  clearTimeout(feedbackTimer);
  feedback.value = { kind, text };
  feedbackTimer = setTimeout(() => {
    feedback.value = null;
  }, 4000);
}
</script>

<template>
  <main class="video-tool">
    <section class="input-section">
      <div class="section-heading">
        <div>
          <h1>视频链接抽取</h1>
          <p>抖音、小红书、B 站与 YouTube</p>
        </div>
        <div class="actions">
          <n-button secondary @click="clearAll">清空</n-button>
          <n-button
            :type="isExtracting ? 'default' : 'primary'"
            :secondary="isExtracting"
            :disabled="isExtracting"
            :loading="isExtracting"
            @click="extractNow"
          >
            {{ isExtracting ? '提取中' : '提取链接' }}
          </n-button>
        </div>
      </div>

      <n-input
        v-model:value="raw"
        type="textarea"
        placeholder="粘贴分享文案或多个视频链接"
        :autosize="{ minRows: 5, maxRows: 10 }"
      />

      <div v-if="hasYoutube" class="proxy-row">
        <label for="youtube-proxy">YouTube 代理</label>
        <n-input
          id="youtube-proxy"
          v-model:value="youtubeProxy"
          size="small"
          placeholder="socks5://127.0.0.1:1080"
        />
      </div>
      <p v-if="truncatedCount" class="notice error-text">
        已处理前 100 条，另有 {{ truncatedCount }} 条未处理
      </p>
    </section>

    <section class="result-section">
      <div class="result-heading">
        <div>
          <h2>提取结果</h2>
          <p v-if="entries.length">
            成功 {{ successCount }} · 失败 {{ failureCount }} · 解析中 {{ pendingCount }}
          </p>
        </div>
        <div class="actions">
          <n-button
            v-if="canManageDouyinSession && hasDouyin"
            size="small"
            secondary
            :disabled="douyinAuthBusy"
            @click="clearDouyinLogin"
          >
            清除抖音登录态
          </n-button>
          <n-button
            v-if="entries.length"
            size="small"
            secondary
            :disabled="pendingCount > 0"
            @click="copyText(entries.map((entry) => entry.pageUrl).join('\n'), '已复制全部页面')"
          >
            复制全部页面
          </n-button>
        </div>
      </div>

      <div v-if="canManageDouyinSession && hasDouyinAuthFailure" class="auth-banner" role="region">
        <span>抖音页面需要登录或验证后才能提取，完成登录后将自动重试失败链接</span>
        <n-button size="small" type="primary" :loading="douyinAuthBusy" @click="loginDouyinAndRetry">
          登录抖音
        </n-button>
      </div>

      <div v-if="feedback" class="feedback" :class="feedback.kind" role="status">
        {{ feedback.text }}
      </div>

      <div v-if="entries.length" class="result-list">
        <article v-for="(entry, index) in entries" :key="entry.id" class="result-row">
          <span class="index">{{ index + 1 }}</span>
          <div class="result-content">
            <div class="page-line">
              <span class="platform">{{ platformName(entry.platform) }}</span>
              <span class="page-url">{{ entry.pageUrl }}</span>
              <div class="row-actions">
                <n-button size="tiny" secondary @click="copyText(entry.pageUrl, '已复制页面')">
                  复制页面
                </n-button>
                <n-button size="tiny" secondary @click="openPage(entry)">打开</n-button>
              </div>
            </div>

            <div v-if="entry.status === 'pending'" class="state-line">解析中</div>
            <div v-else-if="entry.status === 'fail'" class="state-line error-line">
              <span class="error-text">{{ entry.error }}</span>
              <n-button
                v-if="entry.authRequired && canManageDouyinSession"
                size="tiny"
                type="primary"
                :loading="douyinAuthBusy"
                @click="loginDouyinAndRetry"
              >
                登录抖音
              </n-button>
            </div>
            <div v-else-if="entry.info" class="media-block">
              <img v-if="entry.info.cover" :src="entry.info.cover" alt="" class="cover" />
              <div class="media-content">
                <div class="title-line">
                  <strong>{{ entry.info.title || '未命名内容' }}</strong>
                  <span v-if="entry.info.uploader">{{ entry.info.uploader }}</span>
                  <span v-if="entry.info.hasWatermark !== undefined" class="tag">
                    {{ entry.info.hasWatermark ? '含水印' : '无水印' }}
                  </span>
                </div>

                <div v-if="entry.info.videoUrl" class="asset-line">
                  <span class="asset-url">{{ entry.info.videoUrl }}</span>
                  <div class="row-actions">
                    <n-button
                      v-if="canPreviewEntry(entry)"
                      size="tiny"
                      secondary
                      :loading="Boolean(entry.previewLoading)"
                      @click="togglePreview(entry.id)"
                    >
                      {{ entry.previewOpen ? '收起预览' : '预览' }}
                    </n-button>
                    <n-button size="tiny" secondary @click="copyText(entry.info.videoUrl, '已复制地址')">
                      复制地址
                    </n-button>
                    <n-button
                      size="tiny"
                      type="primary"
                      :loading="isDownloading(`${entry.id}:video`)"
                      @click="downloadAssets(entry.id, 'video', 'video', [{
                        url: entry.info.videoUrl,
                        filenameHint: entry.info.title,
                        platform: entry.platform,
                        kind: 'video'
                      }])"
                    >
                      下载视频
                    </n-button>
                  </div>
                </div>

                <div v-if="entry.previewOpen && entry.info.videoUrl" class="preview-block">
                  <div v-if="entry.previewLoading" class="state-line">正在准备预览流…</div>
                  <video
                    v-else-if="entry.previewStreamUrl"
                    class="preview-player"
                    :src="entry.previewStreamUrl"
                    :poster="entry.info.cover"
                    controls
                    preload="metadata"
                    playsinline
                    @error="onPreviewError(entry.id)"
                    @loadeddata="clearPreviewError(entry.id)"
                  />
                  <p v-if="entry.previewError" class="preview-error error-text">
                    {{ entry.previewError }}
                  </p>
                </div>

                <div v-if="entry.info.audioUrl" class="asset-line">
                  <span class="asset-url">{{ entry.info.audioUrl }}</span>
                  <n-button
                    size="tiny"
                    secondary
                    :loading="isDownloading(`${entry.id}:audio`)"
                    @click="downloadAssets(entry.id, 'audio', 'audio', [{
                      url: entry.info.audioUrl,
                      filenameHint: entry.info.title,
                      platform: entry.platform,
                      kind: 'audio'
                    }])"
                  >
                    下载音频
                  </n-button>
                </div>

                <div v-if="entry.info.imageUrls?.length" class="asset-line">
                  <span>图片 {{ entry.info.imageUrls.length }} 张</span>
                  <n-button
                    size="tiny"
                    secondary
                    :loading="isDownloading(`${entry.id}:images`)"
                    @click="downloadAssets(
                      entry.id,
                      'images',
                      'image',
                      entry.info.imageUrls.map((url, idx) => ({
                        url,
                        filenameHint: entry.info?.title ? `${entry.info.title}_${idx + 1}` : undefined,
                        platform: entry.platform,
                        kind: 'image'
                      }))
                    )"
                  >
                    下载全部图片
                  </n-button>
                </div>

                <div v-if="entry.info.subtitles?.length" class="subtitle-line">
                  <span>字幕</span>
                  <n-button
                    v-for="subtitle in entry.info.subtitles"
                    :key="subtitle.url"
                    size="tiny"
                    secondary
                    :loading="isDownloading(`${entry.id}:subtitle:${subtitle.url}`)"
                    @click="downloadAssets(entry.id, `subtitle:${subtitle.url}`, 'subtitle', [{
                      url: subtitle.url,
                      filenameHint: entry.info?.title ? `${entry.info.title}_${subtitle.name}` : subtitle.name,
                      platform: entry.platform,
                      kind: 'subtitle'
                    }])"
                  >
                    {{ subtitle.name }}
                  </n-button>
                </div>

                <div v-if="entry.downloaded?.length" class="downloaded-list">
                  <div v-for="item in entry.downloaded" :key="item.slot" class="downloaded-line">
                    <span class="tag tag-success">已下载</span>
                    <span class="downloaded-path">
                      {{
                        item.files.length === 1
                          ? item.files[0]
                          : `已保存 ${item.files.length} 个文件至 ${item.directory}`
                      }}
                    </span>
                    <div class="row-actions">
                      <n-button
                        v-if="item.files.length === 1 && host.openLocalFile"
                        size="tiny"
                        secondary
                        @click="openDownloaded(item.files[0])"
                      >
                        {{ item.kind === 'video' ? '打开视频' : '打开文件' }}
                      </n-button>
                      <n-button
                        v-if="host.revealLocalFile"
                        size="tiny"
                        secondary
                        @click="revealDownloaded(item.files.length === 1 ? item.files[0] : item.directory)"
                      >
                        {{ item.files.length === 1 ? '在文件管理器中打开' : '打开目录' }}
                      </n-button>
                    </div>
                  </div>
                </div>

                <p v-if="entry.info.notes" class="notes">{{ entry.info.notes }}</p>
              </div>
            </div>
          </div>
        </article>
      </div>
      <div v-else class="empty-state">
        {{ hasInput ? '未识别到支持的平台链接' : '等待输入分享文案' }}
      </div>
    </section>
  </main>
</template>

<style scoped>
.video-tool {
  display: grid;
  min-height: 100%;
  grid-template-rows: auto minmax(0, 1fr);
}

.input-section,
.result-section {
  padding: 20px 24px;
}

.input-section {
  border-bottom: 1px solid var(--line);
}

.section-heading,
.result-heading,
.page-line,
.asset-line,
.subtitle-line,
.title-line,
.proxy-row,
.actions,
.row-actions {
  display: flex;
  align-items: center;
}

.section-heading,
.result-heading,
.page-line,
.asset-line {
  justify-content: space-between;
}

.section-heading,
.result-heading {
  gap: 16px;
  margin-bottom: 14px;
}

h1,
h2,
p {
  margin: 0;
}

h1 {
  font-size: var(--fs-xl);
  font-weight: 650;
}

h2 {
  font-size: var(--fs-lg);
  font-weight: 650;
}

.section-heading p,
.result-heading p,
.notes,
.state-line {
  color: var(--text-muted);
  font-size: var(--fs-xs);
}

.actions,
.row-actions,
.subtitle-line,
.title-line,
.proxy-row {
  gap: 8px;
}

.proxy-row {
  margin-top: 12px;
}

.proxy-row label {
  flex: none;
  color: var(--text-muted);
  font-size: var(--fs-xs);
}

.proxy-row :deep(.n-input) {
  max-width: 360px;
}

.notice {
  margin-top: 10px;
}

.result-section {
  display: flex;
  flex-direction: column;
  min-height: 0;
}

.auth-banner {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 10px 12px;
  margin-bottom: 10px;
  border: 1px solid var(--accent-line);
  border-radius: var(--radius);
  background: var(--bg-elevated);
  color: var(--text);
  font-size: var(--fs-xs);
}

.error-line {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.feedback {
  padding: 8px 10px;
  margin-bottom: 10px;
  border: 1px solid var(--line-strong);
  border-radius: var(--radius);
  font-size: var(--fs-xs);
}

.feedback.success {
  border-color: var(--accent-line);
  color: var(--success);
}

.feedback.error,
.error-text {
  color: var(--error);
}

.feedback.info {
  color: var(--info);
}

.result-list {
  display: grid;
  flex: 1;
  min-height: 0;
  gap: 8px;
  overflow: auto;
  align-content: start;
}

.result-row {
  display: grid;
  grid-template-columns: 26px minmax(0, 1fr);
  gap: 10px;
  padding: 10px 12px;
  border: 1px solid var(--line);
  border-radius: var(--radius);
  background: var(--bg-elevated);
}

.index {
  color: var(--text-faint);
  font-size: var(--fs-xs);
  text-align: right;
  font-variant-numeric: tabular-nums;
}

.result-content,
.media-content {
  display: grid;
  min-width: 0;
  gap: 8px;
}

.page-line {
  min-width: 0;
  gap: 8px;
}

.platform,
.tag {
  flex: none;
  padding: 1px 6px;
  border: 1px solid var(--line-strong);
  border-radius: var(--radius-sm);
  color: var(--text-muted);
  font-size: var(--fs-xxs);
}

.page-url,
.asset-url {
  min-width: 0;
  overflow-wrap: anywhere;
  color: var(--text);
  font-family: var(--font-mono);
  font-size: var(--fs-xs);
}

.page-url,
.asset-url,
.title-line strong {
  flex: 1;
}

.media-block {
  display: grid;
  grid-template-columns: auto minmax(0, 1fr);
  gap: 10px;
  padding-top: 8px;
  border-top: 1px solid var(--line);
}

.cover {
  width: 72px;
  height: 54px;
  border-radius: var(--radius-sm);
  object-fit: cover;
  background: var(--bg-elev-2);
}

.title-line {
  min-width: 0;
  flex-wrap: wrap;
  color: var(--text-muted);
  font-size: var(--fs-xs);
}

.title-line strong {
  min-width: 160px;
  overflow: hidden;
  color: var(--text);
  text-overflow: ellipsis;
  white-space: nowrap;
}

.asset-line,
.subtitle-line {
  min-width: 0;
  gap: 8px;
  color: var(--text-muted);
  font-size: var(--fs-xs);
}

.subtitle-line {
  flex-wrap: wrap;
}

.downloaded-list {
  display: grid;
  gap: 6px;
}

.preview-block {
  display: grid;
  gap: 6px;
  padding: 8px;
  border: 1px solid var(--line);
  border-radius: var(--radius-sm);
  background: var(--bg-elev-2);
}

.preview-player {
  display: block;
  width: 100%;
  max-height: 360px;
  border-radius: var(--radius-sm);
  background: var(--bg-base);
}

.preview-error {
  font-size: var(--fs-xs);
}

.downloaded-line {
  display: flex;
  align-items: center;
  justify-content: space-between;
  min-width: 0;
  gap: 8px;
  padding: 6px 8px;
  border: 1px solid var(--line);
  border-radius: var(--radius-sm);
  background: var(--bg-elev-2);
}

.tag-success {
  border-color: var(--accent-line);
  color: var(--success);
}

.downloaded-path {
  flex: 1;
  min-width: 0;
  overflow-wrap: anywhere;
  color: var(--text);
  font-family: var(--font-mono);
  font-size: var(--fs-xs);
}

.empty-state {
  display: grid;
  min-height: 180px;
  place-items: center;
  border: 1px dashed var(--line-strong);
  border-radius: var(--radius-md);
  color: var(--text-muted);
  font-size: var(--fs-sm);
}

@media (max-width: 640px) {
  .input-section,
  .result-section {
    padding: 16px;
  }

  .section-heading,
  .result-heading,
  .page-line,
  .asset-line {
    align-items: flex-start;
    flex-direction: column;
  }

  .actions,
  .row-actions {
    width: 100%;
  }

  .row-actions :deep(.n-button) {
    flex: 1;
  }

  .result-row {
    grid-template-columns: 20px minmax(0, 1fr);
    padding: 10px 8px;
  }

  .media-block {
    grid-template-columns: minmax(0, 1fr);
  }

  .cover {
    width: 100%;
    height: auto;
    max-height: 180px;
  }
}
</style>
