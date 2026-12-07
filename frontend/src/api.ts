// Admin API client.
//
// The admin key lives in a module-level variable: it is never written to
// localStorage, sessionStorage, cookies or the URL, so a page reload asks for it
// again. That is intentional — a persisted admin key would survive the tab and
// be readable by any script running on the origin.

let adminKey = "";

export function setAdminKey(key: string): void {
  adminKey = key.trim();
}

export function clearAdminKey(): void {
  adminKey = "";
}

export function hasAdminKey(): boolean {
  return adminKey.length > 0;
}

export class ApiFailure extends Error {
  status: number;
  constructor(message: string, status: number) {
    super(message);
    this.status = status;
  }
}

export async function api<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(`/admin/api${path}`, {
    ...init,
    headers: {
      "Content-Type": "application/json",
      Authorization: `Bearer ${adminKey}`,
      ...(init?.headers ?? {}),
    },
  });
  const text = await response.text();
  let body: unknown = null;
  if (text) {
    try {
      body = JSON.parse(text);
    } catch {
      body = null;
    }
  }
  if (!response.ok) {
    const message =
      (body as { error?: { message?: string } } | null)?.error?.message ??
      `request failed with HTTP ${response.status}`;
    throw new ApiFailure(message, response.status);
  }
  return body as T;
}

export function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
