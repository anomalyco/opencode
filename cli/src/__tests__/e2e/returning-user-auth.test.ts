import fs from 'fs'
import os from 'os'
import path from 'path'

import { API_KEY_ENV_VAR } from '@codebuff/common/old-constants'
import {
  describe,
  test,
  expect,
  beforeEach,
  afterEach,
  mock,
  spyOn,
} from 'bun:test'

import { validateApiKey } from '../../hooks/use-auth-query'
import * as AuthModule from '../../utils/auth'
import { getAuthTokenDetails, saveUserCredentials } from '../../utils/auth'
import { setSecretStoreForTests } from '../../utils/auth-token-store'

import type { GetUserInfoFromApiKeyFn } from '@codebuff/common/types/contracts/database'
import type { Logger } from '@codebuff/common/types/contracts/logger'

type User = AuthModule.User

const RETURNING_USER: User = {
  id: 'returning-user-456',
  name: 'Returning User',
  email: 'returning@example.com',
  authToken: 'valid-session-token-xyz',
  fingerprintId: 'returning-fingerprint',
  fingerprintHash: 'returning-hash',
}

const createLogger = (): Logger & Record<string, ReturnType<typeof mock>> => ({
  info: mock(() => {}),
  error: mock(() => {}),
  warn: mock(() => {}),
  debug: mock(() => {}),
})

describe('Returning User Authentication helpers', () => {
  const originalEnv: Record<string, string | undefined> = {}
  let tempConfigDir: string

  beforeEach(() => {
    // Never the real keychain: NODE_ENV=production runs skip its test guard.
    setSecretStoreForTests(null)
    tempConfigDir = fs.mkdtempSync(
      path.join(os.tmpdir(), 'manicode-returning-'),
    )
    originalEnv[API_KEY_ENV_VAR] = process.env[API_KEY_ENV_VAR]
  })

  afterEach(() => {
    setSecretStoreForTests(undefined)
    if (fs.existsSync(tempConfigDir)) {
      fs.rmSync(tempConfigDir, { recursive: true, force: true })
    }
    process.env[API_KEY_ENV_VAR] = originalEnv[API_KEY_ENV_VAR]
    mock.restore()
  })

  test('should load auth token from credentials file for returning user', () => {
    spyOn(AuthModule, 'getConfigDir').mockReturnValue(tempConfigDir)
    spyOn(AuthModule, 'getCredentialsPath').mockReturnValue(
      path.join(tempConfigDir, 'credentials.json'),
    )

    saveUserCredentials(RETURNING_USER)

    const details = getAuthTokenDetails()
    expect(details.source).toBe('credentials')
    expect(details.token).toBe(RETURNING_USER.authToken)
  })

  test('should fall back to CODEBUFF_API_KEY when credentials are missing', () => {
    spyOn(AuthModule, 'getConfigDir').mockReturnValue(tempConfigDir)
    spyOn(AuthModule, 'getCredentialsPath').mockReturnValue(
      path.join(tempConfigDir, 'credentials.json'),
    )

    process.env[API_KEY_ENV_VAR] = 'env-token-123'

    const details = getAuthTokenDetails()
    expect(details.source).toBe('environment')
    expect(details.token).toBe('env-token-123')
  })

  test('should validate stored credentials without blocking the UI thread', async () => {
    spyOn(AuthModule, 'getConfigDir').mockReturnValue(tempConfigDir)
    spyOn(AuthModule, 'getCredentialsPath').mockReturnValue(
      path.join(tempConfigDir, 'credentials.json'),
    )

    saveUserCredentials(RETURNING_USER)

    const logger = createLogger()
    const mockGetUserInfoFromApiKey: GetUserInfoFromApiKeyFn = mock(
      async () => ({
        id: RETURNING_USER.id,
        email: RETURNING_USER.email,
      }),
    ) as GetUserInfoFromApiKeyFn

    const result = await validateApiKey({
      apiKey: RETURNING_USER.authToken,
      getUserInfoFromApiKey: mockGetUserInfoFromApiKey,
      logger,
    })

    expect(RETURNING_USER.id).toBeDefined()
    expect(result.id).toBe(RETURNING_USER.id!)
    expect(result.email).toBe(RETURNING_USER.email)
    expect(mockGetUserInfoFromApiKey).toHaveBeenCalledTimes(1)
  })
})
