const BASE_URL = import.meta.env.VITE_API_URL ?? ''

/**
 * Validate and percent-encode a single URL path segment.
 * Rejects empty values and dot-segments (`.` / `..`) to prevent path traversal.
 */
export function encodePathSegment(value: string): string {
  if (!value || value === '.' || value === '..') {
    throw new Error(`Invalid path segment: ${JSON.stringify(value)}`)
  }
  return encodeURIComponent(value)
}

function getAuthHeaders(): Record<string, string> {
  const token = localStorage.getItem('acteon-token')
  if (token) return { Authorization: `Bearer ${token}` }
  return {}
}

export async function apiResponse(
  path: string,
  options: RequestInit = {},
): Promise<Response> {
  const isFormData = options.body instanceof FormData
  const res = await fetch(`${BASE_URL}${path}`, {
    ...options,
    headers: {
      ...(isFormData ? {} : { 'Content-Type': 'application/json' }),
      ...getAuthHeaders(),
      ...options.headers,
    },
  })
  if (!res.ok) {
    const text = await res.text().catch(() => res.statusText)
    throw new Error(`${res.status}: ${text}`)
  }
  return res
}

export async function apiFetch<T>(path: string, options: RequestInit = {}): Promise<T> {
  const res = await apiResponse(path, options)
  if (res.status === 204) return undefined as T
  return res.json()
}

export function apiGet<T>(path: string, params?: Record<string, string | number | undefined>): Promise<T> {
  const base = BASE_URL || window.location.origin
  const url = new URL(path, base)
  if (params) {
    for (const [k, v] of Object.entries(params)) {
      if (v !== undefined && v !== '') url.searchParams.set(k, String(v))
    }
  }
  return apiFetch<T>(url.pathname + url.search)
}

export function apiPost<T>(path: string, body?: unknown, headers?: Record<string, string>): Promise<T> {
  return apiFetch<T>(path, {
    method: 'POST',
    headers,
    body: body !== undefined ? JSON.stringify(body) : undefined,
  })
}

export function apiPut<T>(path: string, body?: unknown): Promise<T> {
  return apiFetch<T>(path, {
    method: 'PUT',
    body: body !== undefined ? JSON.stringify(body) : undefined,
  })
}

export function apiDelete<T>(path: string): Promise<T> {
  return apiFetch<T>(path, { method: 'DELETE' })
}
