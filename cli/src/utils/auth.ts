import fs from 'fs'
import path from 'path'

import { getCiEnv } from '@codebuff/common/env-ci'
import { z } from 'zod'

import {
  getCachedKeychainToken,
  resolveSecretStore,
  setCachedKeychainToken,
} from './auth-token-store'
import { getApiClient, setApiClientAuthToken } from './codebuff-api'
import { getConfigDir as getConfigDirBase } from './config-dir'
import { logger } from './logger'

import type { CiEnv } from '@codebuff/common/types/contracts/env'

// User schema
const userSchema = z.object({
  id: z.string().optional(),
  // The server's user record allows a null name (see `userSchema` in
  // common/src/util/credentials.ts), and the login response is written to disk
  // as-is. Requiring a string here made every launch fail to parse the file
  // for those accounts, so they could never stay logged in.
  name: z
    .string()
    .nullish()
    .transform((name) => name ?? ''),
  email: z.string(),
  authToken: z.string(),
  fingerprintId: z.string().optional(),
  fingerprintHash: z.string().optional(),
  credits: z.number().optional(),
})

export type User = z.infer<typeof userSchema>

/** What the file may hold: the token itself, or a pointer to the keychain
 *  (auth-token-store.ts). */
const storedUserSchema = userSchema.extend({
  authToken: z.string().optional(),
  tokenStore: z.literal('keychain').optional(),
})

// Each profile is validated on its own (`storedUserSchema` in userFromJson):
// a keychain-pointer profile has no `authToken`, which `userSchema` requires.
const credentialsSchema = z.object({}).catchall(z.unknown())

// Get the config directory path.
// Re-exported as a wrapper (rather than a bare `export ... from`) so existing
// tests can still `spyOn(authModule, 'getConfigDir')`.
export const getConfigDir = (): string => getConfigDirBase()

// Get the credentials file path
export const getCredentialsPath = (): string => {
  return path.join(getConfigDir(), 'credentials.json')
}

/** Owner read/write only: the file holds the bearer token for every API call. */
const CREDENTIALS_FILE_MODE = 0o600
/** Owner-only config dir, matching sdk/src/byok.ts and sponsored-run.ts. */
const CONFIG_DIR_MODE = 0o700

/**
 * Best-effort: clamp the credentials file to owner read/write.
 *
 * `writeFileSync` only applies `mode` when it CREATES the file, and the
 * process umask can still clear bits from the mode it is given, so the mode
 * is also asserted here. Called on each write's temp file -- the mode rides
 * the inode across the rename onto the real file -- and on read, so an
 * install that already has a umask-wide `credentials.json` (e.g.
 * `-rw-rw-r--`) is healed on the next launch. Skipped on Windows, where POSIX
 * mode bits do not apply and `chmod` can throw. Never throws: a failed chmod
 * must not cost the user their login.
 */
const tightenCredentialsFileMode = (credentialsPath: string): void => {
  if (process.platform === 'win32') return
  try {
    const mode = fs.statSync(credentialsPath).mode & 0o777
    if (mode !== CREDENTIALS_FILE_MODE) {
      fs.chmodSync(credentialsPath, CREDENTIALS_FILE_MODE)
    }
  } catch (error) {
    logger.debug(
      { error: error instanceof Error ? error.message : String(error) },
      'Could not tighten credentials file permissions',
    )
  }
}

/**
 * Replace `credentials.json` atomically: write a sibling temp file, then
 * `rename` it over the real one.
 *
 * `fs.writeFileSync` truncates the destination and then writes it, so for the
 * whole write there is a zero-length or half-written file on disk. Every
 * running CLI re-reads this file on EVERY render (`getUserCredentials()` is
 * called from the render body), the public SDK reads it too, and users
 * demonstrably run several clients at once -- so a reader that lands in that
 * window parses a truncated file, and `getUserCredentials()` returns null:
 * a signed-in user reads as signed out until the next render. In production
 * that is the `JSON Parse error: Unexpected EOF` / `Expected '}'` /
 * `Unterminated string` variant of "Error parsing user JSON": 55 distinct
 * users in 30 days, and that is a floor, since each process logs a given
 * failure once (`logCredentialsFailureOnce`). A writer killed mid-write left
 * the file corrupt for good.
 *
 * `rename(2)` within one directory is atomic: a reader sees either the whole
 * old file or the whole new one, never a partial one. Node's `renameSync`
 * replaces an existing destination on Windows as well. The temp file is
 * created owner-only and tightened before the rename, so the token is never
 * briefly group/other-readable, and the mode rides the inode across the
 * rename. A failed write leaves the previous file untouched.
 */
const writeCredentialsFileAtomic = (
  credentialsPath: string,
  contents: string,
): void => {
  // Same directory, so the rename stays within one filesystem. The pid keeps
  // two concurrent CLIs off each other's temp file.
  const tempPath = `${credentialsPath}.${process.pid}.tmp`
  try {
    fs.writeFileSync(tempPath, contents, { mode: CREDENTIALS_FILE_MODE })
    tightenCredentialsFileMode(tempPath)
    fs.renameSync(tempPath, credentialsPath)
  } catch (error) {
    // Best-effort: never leave a temp file holding the token behind.
    try {
      fs.rmSync(tempPath, { force: true })
    } catch {}
    throw error
  }
}

/**
 * Distinct credentials read/parse failures already logged by this process.
 *
 * The credentials file is re-read on every render of the app shell
 * (`useAuthQuery` / `useAuthState` call `getUserCredentials()` in the render
 * body), so a file this process cannot parse used to log an error on every
 * frame. On 2026-10-01 a pre-0.2.4 CLI left running beside a 0.2.4 one (which
 * moved the token to the keychain) logged "Error parsing user JSON" ~11 times
 * a second per user, 35k lines per 20 minutes. One line per distinct failure
 * says everything; the rest is ingest cost. Bounded so a file that changes
 * shape forever cannot grow it without limit.
 */
const loggedCredentialsFailures = new Set<string>()
const MAX_LOGGED_CREDENTIALS_FAILURES = 20

const logCredentialsFailureOnce = (
  key: string,
  data: Record<string, unknown>,
  message: string,
): void => {
  if (loggedCredentialsFailures.has(key)) return
  if (loggedCredentialsFailures.size >= MAX_LOGGED_CREDENTIALS_FAILURES) return
  loggedCredentialsFailures.add(key)
  logger.error(data, message)
}

/** Test-only: forget which credentials failures were already logged. */
export const resetCredentialsFailureLogForTests = (): void => {
  loggedCredentialsFailures.clear()
}

/**
 * Parse user from JSON string
 */
const userFromJson = (
  json: string,
  profileName: string = 'default',
): User | undefined => {
  try {
    const allCredentials = credentialsSchema.parse(JSON.parse(json))
    const profile = allCredentials[profileName]
    // Validate that the profile matches the user schema
    const parsed = storedUserSchema.safeParse(profile)
    if (!parsed.success) return undefined
    const { tokenStore, ...stored } = parsed.data
    // A keychain pointer resolves to the token loaded at startup; with none
    // loaded (keychain unavailable this run) the user reads as signed out.
    const authToken =
      stored.authToken ??
      (tokenStore === 'keychain' ? getCachedKeychainToken() : undefined)
    return authToken ? { ...stored, authToken } : undefined
  } catch (error) {
    const errorMessage = error instanceof Error ? error.message : String(error)
    logCredentialsFailureOnce(
      `parse:${profileName}:${errorMessage}`,
      {
        errorMessage,
        errorStack: error instanceof Error ? error.stack : undefined,
        profileName,
      },
      'Error parsing user JSON',
    )
    return
  }
}

/**
 * Get user credentials from file system
 * @returns User object or null if not found/authenticated
 */
export const getUserCredentials = (): User | null => {
  const credentialsPath = getCredentialsPath()

  // Read user credentials directly from file
  if (!fs.existsSync(credentialsPath)) {
    return null
  }

  try {
    tightenCredentialsFileMode(credentialsPath)
    const credentialsFile = fs.readFileSync(credentialsPath, 'utf8')
    const user = userFromJson(credentialsFile)
    return user || null
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error)
    logCredentialsFailureOnce(
      `read:${message}`,
      { error: message },
      'Error reading credentials',
    )
    return null
  }
}

export type AuthTokenSource = 'credentials' | 'environment' | null

export interface AuthTokenDetails {
  token?: string
  source: AuthTokenSource
}

/**
 * Resolve the auth token and track where it came from.
 */
export const getAuthTokenDetails = (
  ciEnv: CiEnv = getCiEnv(),
): AuthTokenDetails => {
  const userCredentials = getUserCredentials()
  if (userCredentials?.authToken) {
    return { token: userCredentials.authToken, source: 'credentials' }
  }

  const envToken = ciEnv.CODEBUFF_API_KEY
  if (envToken) {
    return { token: envToken, source: 'environment' }
  }

  return { source: null }
}

/**
 * Get the auth token from user credentials or environment variable
 */
export const getAuthToken = (): string | undefined => {
  return getAuthTokenDetails().token
}

/**
 * Read existing credentials file, returns empty object if missing/invalid.
 *
 * Drops `chatgptOAuth`, which the removed ChatGPT integration wrote. Both
 * callers spread this result straight back over the file, so the dead key —
 * an OAuth access and refresh token for the user's ChatGPT account — is
 * cleaned up the next time we write for any reason. Doing it here rather than
 * in a startup pass means no extra write and no new race with login/logout;
 * nothing reads the key anymore, and with /connect gone the user has no way
 * to clear it themselves.
 */
const readCredentialsFile = (): Record<string, unknown> => {
  const credentialsPath = getCredentialsPath()
  if (!fs.existsSync(credentialsPath)) return {}
  try {
    const { chatgptOAuth: _removedIntegration, ...rest } = JSON.parse(
      fs.readFileSync(credentialsPath, 'utf8'),
    )
    return rest
  } catch {
    return {}
  }
}

/**
 * Save user credentials to file system.
 */
export const saveUserCredentials = (user: User): void => {
  const configDir = getConfigDir()
  const credentialsPath = getCredentialsPath()

  try {
    if (!fs.existsSync(configDir)) {
      fs.mkdirSync(configDir, { recursive: true, mode: CONFIG_DIR_MODE })
    }

    // The login response is cast to `User`, so `name` can be null at runtime.
    const normalizedUser = { ...user, name: user.name ?? '' }
    const updatedData = { ...readCredentialsFile(), default: normalizedUser }
    writeCredentialsFileAtomic(
      credentialsPath,
      JSON.stringify(updatedData, null, 2),
    )
    // The file holds the token until the keychain has it (never throws).
    setCachedKeychainToken(normalizedUser.authToken)
    void moveTokenToKeychain()
  } catch (error) {
    logger.error(
      {
        error: error instanceof Error ? error.message : String(error),
      },
      'Error saving credentials',
    )
    throw error
  }
}

/**
 * Clear user credentials from file system.
 * Only removes the 'default' field, preserving other credentials.
 */
export const clearUserCredentials = (): void => {
  const credentialsPath = getCredentialsPath()

  try {
    if (!fs.existsSync(credentialsPath)) return

    const { default: _, ...rest } = readCredentialsFile()
    setCachedKeychainToken(null)
    const store = resolveSecretStore({ credentialsPath })
    if (store) {
      void store.delete().catch((error) => {
        logger.debug(
          { error: error instanceof Error ? error.message : String(error) },
          'Could not remove the keychain token',
        )
      })
    }

    if (Object.keys(rest).length === 0) {
      fs.unlinkSync(credentialsPath)
    } else {
      writeCredentialsFileAtomic(credentialsPath, JSON.stringify(rest, null, 2))
    }
  } catch (error) {
    logger.error(
      {
        error: error instanceof Error ? error.message : String(error),
      },
      'Error clearing credentials',
    )
    throw error
  }
}

/**
 * Move the file's token into the keychain, once the keychain has proved it
 * can hand it back. Leaves the file alone on any failure, and when the file
 * changed meanwhile (a concurrent login). Never throws.
 */
export async function moveTokenToKeychain(): Promise<boolean> {
  const credentialsPath = getCredentialsPath()
  const store = resolveSecretStore({ credentialsPath })
  if (!store) return false
  try {
    const before = readCredentialsFile()
    const profile = storedUserSchema.safeParse(before.default)
    const token = profile.success ? profile.data.authToken : undefined
    if (!token) return false
    await store.set(token)
    if ((await store.get()) !== token) return false
    const now = readCredentialsFile()
    const current = storedUserSchema.safeParse(now.default)
    if (!current.success || current.data.authToken !== token) return false
    const { authToken: _moved, ...profileOnly } = current.data
    writeCredentialsFileAtomic(
      credentialsPath,
      JSON.stringify(
        { ...now, default: { ...profileOnly, tokenStore: 'keychain' } },
        null,
        2,
      ),
    )
    setCachedKeychainToken(token)
    return true
  } catch (error) {
    logger.debug(
      { error: error instanceof Error ? error.message : String(error) },
      'Auth token stays in the credentials file (keychain unavailable)',
    )
    return false
  }
}

/**
 * Startup: load a keychain token into memory so the synchronous readers see
 * it, or move a file token into the keychain. Must run before anything reads
 * the credentials. Never throws.
 */
export async function loadStoredAuthToken(): Promise<void> {
  const credentialsPath = getCredentialsPath()
  const store = resolveSecretStore({ credentialsPath })
  if (!store) return
  const profile = storedUserSchema.safeParse(readCredentialsFile().default)
  if (!profile.success) return
  if (profile.data.authToken) {
    await moveTokenToKeychain()
    return
  }
  if (profile.data.tokenStore !== 'keychain') return
  try {
    setCachedKeychainToken((await store.get()) ?? null)
  } catch (error) {
    logger.warn(
      { error: error instanceof Error ? error.message : String(error) },
      'Could not read the auth token from the keychain',
    )
  }
}

export async function logoutUser(): Promise<boolean> {
  try {
    const user = getUserCredentials()
    if (user?.authToken) {
      setApiClientAuthToken(user.authToken)
      const apiClient = getApiClient()
      try {
        const response = await apiClient.logout({
          userId: user.id,
          fingerprintId: user.fingerprintId,
          fingerprintHash: user.fingerprintHash,
        })
        if (!response.ok) {
          logger.error(
            { status: response.status, error: response.error },
            'Logout request failed',
          )
        }
      } catch (err) {
        logger.error(err, 'Logout request error')
      }
    }
  } catch (error) {
    logger.error(error, 'Unexpected error preparing logout')
  }

  try {
    clearUserCredentials()
  } catch (error) {
    logger.debug({ error }, 'Failed to clear credentials during logout')
  }
  return true
}
