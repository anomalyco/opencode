import { describe, expect, test } from 'bun:test'

import {
  FREEBUFF_GAME_PROTOCOL,
  buildCommunityShareUrl,
  buildGameIframeUrl,
  buildGamePopoutUrl,
  isEmbeddableCommunityPost,
  isGameTokenOriginAllowed,
  isGameTokenPostAllowed,
  mergeGameParamsIntoLocation,
  parseGameBridgeOrigin,
  parseGameToHostMessage,
  sanitizeGameParams,
} from '../game-bridge'

describe('game-bridge URL and parameter sanitization', () => {
  test('keeps only whitelisted multiplayer keys with safe token values', () => {
    expect(
      sanitizeGameParams({
        room: 'K7M2',
        mode: 'coop-4p',
        level: 'ch2_boss',
        evil: 'injected',
        seed: '../etc/passwd',
        team: 'red',
        autofs: '1',
        world: 'a'.repeat(40),
      }),
    ).toEqual({
      room: 'K7M2',
      mode: 'coop-4p',
      level: 'ch2_boss',
      team: 'red',
      autofs: '1',
    })
  })

  test('buildGameIframeUrl forwards safe params without altering origin', () => {
    const built = buildGameIframeUrl('https://knightfall.freebuff.site/?v=2', {
      room: 'K7M2',
      mode: 'coop',
      ignored: 'drop-me',
    })
    const url = new URL(built)
    expect(url.origin).toBe('https://knightfall.freebuff.site')
    expect(url.searchParams.get('v')).toBe('2')
    expect(url.searchParams.get('room')).toBe('K7M2')
    expect(url.searchParams.get('mode')).toBe('coop')
    expect(url.searchParams.get('ignored')).toBeNull()
  })

  test('buildGamePopoutUrl places auth token strictly in the hash fragment and strips autofs from query', () => {
    const built = buildGamePopoutUrl('https://neon-pulse.freebuff.site/', {
      params: { room: 'A9B2', mode: 'ctf', autofs: '1' },
      postId: '11111111-1111-4111-8111-111111111111',
      token: 'eyJhbGciOiJSUzI1NiJ9.payload.sig',
      fullscreen: true,
    })
    const url = new URL(built)
    expect(url.searchParams.get('room')).toBe('A9B2')
    expect(url.searchParams.get('mode')).toBe('ctf')
    expect(url.searchParams.get('autofs')).toBeNull()
    expect(url.searchParams.get('fb_auth')).toBeNull()
    const hash = new URLSearchParams(url.hash.slice(1))
    expect(hash.get('fb_auth')).toBe('eyJhbGciOiJSUzI1NiJ9.payload.sig')
    expect(hash.get('fs')).toBe('1')
    expect(hash.get('post')).toBe('11111111-1111-4111-8111-111111111111')
  })

  test('buildCommunityShareUrl strips autofs and encodes post id', () => {
    expect(
      buildCommunityShareUrl('https://freebuff.com', 'post-123', {
        room: 'K7M2',
        level: 'trenton',
        autofs: '1',
      }),
    ).toBe('https://freebuff.com/community/p/post-123?room=K7M2&level=trenton')
  })

  test('mergeGameParamsIntoLocation updates room params while preserving unrelated query keys', () => {
    expect(
      mergeGameParamsIntoLocation(
        'https://freebuff.com/workspace-community-preview?view=project&id=crosscut&room=OLD1',
        { room: 'NEW9', mode: 'tdm' },
      ),
    ).toBe('/workspace-community-preview?view=project&id=crosscut&room=NEW9&mode=tdm')
  })

  test('parseGameBridgeOrigin accepts HTTPS and loopback HTTP, rejects javascript: and credentials', () => {
    expect(parseGameBridgeOrigin('https://knightfall.freebuff.site/play')).toBe(
      'https://knightfall.freebuff.site',
    )
    expect(parseGameBridgeOrigin('http://127.0.0.1:5173/')).toBe('http://127.0.0.1:5173')
    expect(parseGameBridgeOrigin('http://evil.example/')).toBeNull()
    expect(parseGameBridgeOrigin('javascript:alert(1)')).toBeNull()
    expect(parseGameBridgeOrigin('https://user:pass@knightfall.freebuff.site')).toBeNull()
  })

  test('isEmbeddableCommunityPost embeds sites and official Freebuff-hosted game listings only', () => {
    expect(
      isEmbeddableCommunityPost({
        kind: 'site',
        category: 'tools',
        url: 'https://demo.freebuff.site',
      }),
    ).toBe(true)
    expect(
      isEmbeddableCommunityPost({
        kind: 'listing',
        category: 'games',
        url: 'https://buffcraft.freebuff.app',
      }),
    ).toBe(true)
    expect(
      isEmbeddableCommunityPost({
        kind: 'listing',
        category: 'games',
        url: 'https://knightfall.freebuff.site',
      }),
    ).toBe(true)
    expect(
      isEmbeddableCommunityPost({
        kind: 'listing',
        category: 'games',
        url: 'https://third-party.example.com',
      }),
    ).toBe(false)
    expect(
      isEmbeddableCommunityPost({
        kind: 'listing',
        category: 'tools',
        url: 'https://blank-website.freebuff.site',
      }),
    ).toBe(false)
    expect(
      isEmbeddableCommunityPost({
        kind: 'site',
        category: 'games',
        url: 'https://demo.freebuff.site',
        embeddable: false,
      }),
    ).toBe(false)
  })

  test('isGameTokenOriginAllowed and isGameTokenPostAllowed restrict tokens to Freebuff-hosted games only', () => {
    expect(isGameTokenOriginAllowed('https://knightfall.freebuff.site')).toBe(true)
    expect(isGameTokenOriginAllowed('https://buffcraft.freebuff.app')).toBe(true)
    expect(isGameTokenOriginAllowed('http://127.0.0.1:8787')).toBe(true)
    expect(isGameTokenOriginAllowed('https://evil.example.com')).toBe(false)
    expect(isGameTokenOriginAllowed('https://knightfall.freebuff.site.evil.com')).toBe(false)
    expect(isGameTokenOriginAllowed('https://nested.sub.freebuff.site')).toBe(false)

    expect(
      isGameTokenPostAllowed({
        kind: 'site',
        category: 'games',
        url: 'https://knightfall.freebuff.site/',
      }),
    ).toBe(true)
    expect(
      isGameTokenPostAllowed({
        kind: 'site',
        category: 'tools',
        url: 'https://demo.freebuff.site/',
      }),
    ).toBe(false)
    expect(
      isGameTokenPostAllowed({
        kind: 'site',
        category: 'games',
        url: 'https://custom-domain.example.com/',
      }),
    ).toBe(false)
  })
})

describe('parseGameToHostMessage', () => {
  test('accepts valid messages and clamps/sanitizes fields', () => {
    expect(
      parseGameToHostMessage({
        protocol: FREEBUFF_GAME_PROTOCOL,
        type: 'fb:sync-params',
        params: { room: 'Z4K8', bad: 'nope', mode: 'bad value!' },
      }),
    ).toEqual({
      protocol: FREEBUFF_GAME_PROTOCOL,
      type: 'fb:sync-params',
      params: { room: 'Z4K8' },
    })

    expect(
      parseGameToHostMessage({
        protocol: FREEBUFF_GAME_PROTOCOL,
        type: 'fb:report-score',
        board: 'weekly',
        score: 14500,
        sortOrder: 'desc',
        metricLabel: 'Score',
        meta: { wave: 9, hero: 'Hector', nested: { bad: 1 } },
      }),
    ).toEqual({
      protocol: FREEBUFF_GAME_PROTOCOL,
      type: 'fb:report-score',
      board: 'weekly',
      score: 14500,
      sortOrder: 'desc',
      metricLabel: 'Score',
      meta: { wave: 9, hero: 'Hector' },
    })

    expect(
      parseGameToHostMessage({
        protocol: FREEBUFF_GAME_PROTOCOL,
        type: 'fb:feedback',
        context: 'level:ch2-barbehemoth',
        vote: 'up',
        tags: ['great_boss', ''],
        note: '  loved the juggling! ',
      }),
    ).toEqual({
      protocol: FREEBUFF_GAME_PROTOCOL,
      type: 'fb:feedback',
      context: 'level:ch2-barbehemoth',
      vote: 'up',
      tags: ['great_boss'],
      note: 'loved the juggling!',
    })
  })

  test('rejects wrong protocol, non-finite scores, and malformed feedback votes', () => {
    expect(parseGameToHostMessage({ protocol: 'wrong', type: 'fb:ready', gameId: 'x' })).toBeNull()
    expect(
      parseGameToHostMessage({
        protocol: FREEBUFF_GAME_PROTOCOL,
        type: 'fb:report-score',
        board: 'global',
        score: Number.NaN,
      }),
    ).toBeNull()
    expect(
      parseGameToHostMessage({
        protocol: FREEBUFF_GAME_PROTOCOL,
        type: 'fb:feedback',
        context: 'ch1',
        vote: 'maybe',
      }),
    ).toBeNull()
  })
})
