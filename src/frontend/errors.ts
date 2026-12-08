export interface HostError extends Error {
  readonly code?: string;
}

function nonEmptyString(value: unknown): string | null {
  return typeof value === 'string' && value.trim().length > 0 ? value : null;
}

function extractObjectCode(value: unknown): string | undefined {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return undefined;
  const code = nonEmptyString((value as Record<string, unknown>).code);
  return code ?? undefined;
}

function extractErrorMessage(error: unknown): string | null {
  if (error instanceof Error) {
    return nonEmptyString(error.message);
  }
  if (typeof error === 'string') {
    return nonEmptyString(error);
  }
  if (error && typeof error === 'object' && !Array.isArray(error)) {
    const record = error as Record<string, unknown>;
    return nonEmptyString(record.message) ?? nonEmptyString(record.code);
  }
  return null;
}

export function getHostErrorCode(error: unknown): string | undefined {
  const direct = extractObjectCode(error);
  if (direct) return direct;
  if (error instanceof Error && 'cause' in error) {
    return extractObjectCode(error.cause);
  }
  return undefined;
}

export function normalizeHostError(error: unknown): HostError {
  if (error instanceof Error) return error;
  const normalized: HostError = new Error(extractErrorMessage(error) ?? '', { cause: error });
  const code = extractObjectCode(error);
  if (code) {
    Object.defineProperty(normalized, 'code', {
      value: code,
      enumerable: true
    });
  }
  return normalized;
}

export function readableError(error: unknown, fallback = '未知错误'): string {
  return extractErrorMessage(error) ?? fallback;
}
