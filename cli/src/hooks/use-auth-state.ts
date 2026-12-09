import { AnalyticsEvent } from '@codebuff/common/constants/analytics-events'
import { useCallback, useEffect, useLayoutEffect, useState } from 'react'

import { useAuthQuery, useLogoutMutation } from './use-auth-query'
import { adReports } from '../ads/ad-reports'
import { useLoginStore } from '../state/login-store'
import { captureCliFunnel } from '../utils/cli-product-funnel'
import { identifyUser, trackEvent } from '../utils/analytics'
import { getAuthToken, getUserCredentials } from '../utils/auth'
import { resetCodebuffClient } from '../utils/codebuff-client'
import { loggerContext } from '../utils/logger'

import type { MultilineInputHandle } from '../components/multiline-input'
import type { User } from '../utils/auth'

const setAuthLoggerContext = (params: { userId: string; email: string }) => {
  loggerContext.userId = params.userId
  loggerContext.userEmail = params.email
  identifyUser(params.userId, { email: params.email, freebuff: true })
}

const clearAuthLoggerContext = () => {
  delete loggerContext.userId
  delete loggerContext.userEmail
}

interface UseAuthStateOptions {
  requireAuth: boolean | null
  skipAuth?: boolean
  inputRef: React.MutableRefObject<MultilineInputHandle | null>
  setInputFocused: (focused: boolean) => void
  resetChatStore: () => void
}

export const useAuthState = ({
  requireAuth,
  skipAuth = false,
  inputRef,
  setInputFocused,
  resetChatStore,
}: UseAuthStateOptions) => {
  const authQuery = useAuthQuery({ enabled: !skipAuth })
  const logoutMutation = useLogoutMutation()
  const { resetLoginState } = useLoginStore()

  const initialAuthState = requireAuth === null ? null : !requireAuth
  const [isAuthenticated, setIsAuthenticated] = useState<boolean | null>(
    initialAuthState,
  )
  const [user, setUser] = useState<User | null>(null)
  const authToken = getAuthToken()
  useLayoutEffect(() => adReports.reset(), [authToken])

  // Update authentication state when requireAuth changes
  useEffect(() => {
    if (requireAuth === null) {
      return
    }
    setIsAuthenticated(!requireAuth)
  }, [requireAuth])

  // Update authentication state based on query results
  useEffect(() => {
    if (authQuery.isSuccess && authQuery.data) {
      setIsAuthenticated(true)
      if (!user) {
        const userCredentials = getUserCredentials()
        const userData: User = {
          id: authQuery.data.id,
          name: userCredentials?.name || '',
          email: authQuery.data.email || '',
          authToken: userCredentials?.authToken || '',
        }
        setUser(userData)
        // Identify first so the login event is attributed to the real user id
        // and the pre-login anonymous history is aliased in.
        setAuthLoggerContext({
          userId: authQuery.data.id,
          email: authQuery.data.email || '',
        })
        // Returning users restore an existing session instead of going through
        // the login modal, so `cli.login` would otherwise never fire for them —
        // making them look like a login-step drop-off in the funnel even though
        // they're authenticated. Emit it here too, tagged by `via`.
        captureCliFunnel('login', 'succeeded', { restored: true }, 'restore')
        trackEvent(AnalyticsEvent.LOGIN, {
          userId: authQuery.data.id,
          via: 'session_restore',
          hasEmail: Boolean(authQuery.data.email),
          hasName: Boolean(userCredentials?.name),
        })
      }
    } else if (authQuery.isError) {
      adReports.reset()
      setIsAuthenticated(false)
      setUser(null)
      clearAuthLoggerContext()
    }
  }, [authQuery.isSuccess, authQuery.isError, authQuery.data, user])

  // Handle successful login
  const handleLoginSuccess = useCallback(
    (loggedInUser: User) => {
      adReports.reset()
      // Identify first (aliases the pre-login anonymous history to the real
      // user id) so the login event below is attributed to the user.
      if (loggedInUser.id && loggedInUser.email) {
        setAuthLoggerContext({
          userId: loggedInUser.id,
          email: loggedInUser.email,
        })
      }

      captureCliFunnel('login', 'succeeded', { restored: false })

      // Track successful login
      trackEvent(AnalyticsEvent.LOGIN, {
        userId: loggedInUser.id,
        via: 'modal',
        hasEmail: Boolean(loggedInUser.email),
        hasName: Boolean(loggedInUser.name),
      })

      // Reset the SDK client to pick up new credentials
      resetCodebuffClient()
      resetChatStore()
      resetLoginState()
      setInputFocused(true)
      setUser(loggedInUser)
      setIsAuthenticated(true)
    },
    [resetChatStore, resetLoginState, setInputFocused],
  )

  // Auto-focus input after authentication
  useEffect(() => {
    if (isAuthenticated !== true) return

    setInputFocused(true)

    const focusNow = () => {
      const handle = inputRef.current
      if (handle && typeof handle.focus === 'function') {
        handle.focus()
      }
    }

    focusNow()
    const timeoutId = setTimeout(focusNow, 0)

    return () => clearTimeout(timeoutId)
  }, [isAuthenticated, setInputFocused, inputRef])

  return {
    isAuthenticated,
    setIsAuthenticated,
    user,
    setUser,
    handleLoginSuccess,
    logoutMutation,
  }
}
