import { mock } from 'bun:test'

import type { CodebuffApiClient } from '../../utils/codebuff-api'

export interface MockApiClientOverrides {
  get?: ReturnType<typeof mock>
  post?: ReturnType<typeof mock>
  put?: ReturnType<typeof mock>
  patch?: ReturnType<typeof mock>
  delete?: ReturnType<typeof mock>
  request?: ReturnType<typeof mock>
  me?: ReturnType<typeof mock>
  usage?: ReturnType<typeof mock>
  loginCode?: ReturnType<typeof mock>
  loginStatus?: ReturnType<typeof mock>
  publish?: ReturnType<typeof mock>
  logout?: ReturnType<typeof mock>
  feedback?: ReturnType<typeof mock>
  baseUrl?: string
  authToken?: string
}

/**
 * Default OK response for mock API methods.
 * Returns { ok: true, status: 200 } without data, matching our ApiResponse type
 * where `data` is optional for responses without a body.
 */
const defaultOkResponse = () =>
  Promise.resolve({ ok: true as const, status: 200 })

/**
 * Creates a mock CodebuffApiClient with sensible defaults.
 * All methods return { ok: true, status: 200 } by default.
 * Pass overrides to customize specific methods.
 */
export const createMockApiClient = (
  overrides: MockApiClientOverrides = {},
): CodebuffApiClient => ({
  get: (overrides.get ?? mock(defaultOkResponse)) as CodebuffApiClient['get'],
  post: (overrides.post ??
    mock(defaultOkResponse)) as CodebuffApiClient['post'],
  put: (overrides.put ?? mock(defaultOkResponse)) as CodebuffApiClient['put'],
  patch: (overrides.patch ??
    mock(defaultOkResponse)) as CodebuffApiClient['patch'],
  delete: (overrides.delete ??
    mock(defaultOkResponse)) as CodebuffApiClient['delete'],
  request: (overrides.request ??
    mock(defaultOkResponse)) as CodebuffApiClient['request'],
  me: (overrides.me ?? mock(defaultOkResponse)) as CodebuffApiClient['me'],
  loginCode: (overrides.loginCode ??
    mock(defaultOkResponse)) as CodebuffApiClient['loginCode'],
  loginStatus: (overrides.loginStatus ??
    mock(defaultOkResponse)) as CodebuffApiClient['loginStatus'],
  logout: (overrides.logout ??
    mock(defaultOkResponse)) as CodebuffApiClient['logout'],
  feedback: (overrides.feedback ??
    mock(defaultOkResponse)) as CodebuffApiClient['feedback'],
  baseUrl: overrides.baseUrl ?? 'https://test.codebuff.com',
  authToken: overrides.authToken,
})
