function nonEmptyString(value: unknown): string | null {
  return typeof value === 'string' && value.trim().length > 0 ? value : null;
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

export function normalizeHostError(error: unknown): Error {
  if (error instanceof Error) return error;
  return new Error(extractErrorMessage(error) ?? '', { cause: error });
}

export function readableError(error: unknown, fallback = '未知错误'): string {
  return extractErrorMessage(error) ?? fallback;
}
