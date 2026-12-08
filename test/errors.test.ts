import { describe, expect, it } from 'vitest';

import { normalizeHostError, readableError } from '../src/frontend/errors';

describe('errors', () => {
  it('extracts readable text from Error, strings, and structured error objects without [object Object]', () => {
    expect(readableError(new Error('URL 中未找到 video id'))).toBe('URL 中未找到 video id');
    expect(readableError('打开链接失败')).toBe('打开链接失败');
    expect(readableError({
      code: 'VIDEO_SERVICE_PAGE_STRUCTURE_CHANGED',
      message: 'URL 中未找到 video id',
      retryable: false
    })).toBe('URL 中未找到 video id');
    expect(readableError({ code: 'VIDEO_SERVICE_UNAVAILABLE', message: '   ' }))
      .toBe('VIDEO_SERVICE_UNAVAILABLE');
    expect(readableError({})).toBe('未知错误');
    expect(readableError(null)).toBe('未知错误');
    expect(readableError(new Error('   '), '自定义兜底')).toBe('自定义兜底');
    expect(readableError({}, '自定义兜底')).toBe('自定义兜底');
  });

  it('normalizes structured host rejections into Error instances without baking UI fallback copy', () => {
    const existing = new Error('existing failure');
    expect(normalizeHostError(existing)).toBe(existing);

    const payload = {
      code: 'VIDEO_SERVICE_PAGE_STRUCTURE_CHANGED',
      message: 'URL 中未找到 video id',
      retryable: false
    };
    const fromStructured = normalizeHostError(payload);
    expect(fromStructured).toBeInstanceOf(Error);
    expect(fromStructured.message).toBe('URL 中未找到 video id');
    expect(fromStructured.cause).toBe(payload);

    const fromString = normalizeHostError('打开链接失败');
    expect(fromString).toBeInstanceOf(Error);
    expect(fromString.message).toBe('打开链接失败');

    const fromEmptyObject = normalizeHostError({});
    expect(fromEmptyObject).toBeInstanceOf(Error);
    expect(fromEmptyObject.message).toBe('');
    expect(readableError(fromEmptyObject, '自定义兜底')).toBe('自定义兜底');
  });
});
