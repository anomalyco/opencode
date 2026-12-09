import type { SocialPostPlatform } from '../constants/freebuff-xp'

export interface SocialPostLink {
  platform: SocialPostPlatform
  /** The platform's own id for the post. */
  postId: string
  url: string
}

const PLATFORM_BY_HOST: Record<string, SocialPostPlatform> = {
  'tiktok.com': 'tiktok',
  'x.com': 'x',
  'twitter.com': 'x',
  'instagram.com': 'instagram',
  'facebook.com': 'facebook',
}

/** Hosts whose links only redirect to a post. */
const SHORT_LINK_HOSTS = new Set([
  'vm.tiktok.com',
  'vt.tiktok.com',
  't.co',
  'fb.watch',
])

const POST_ID: Record<SocialPostPlatform, (url: URL) => string | undefined> = {
  tiktok: (url) => url.pathname.match(/^\/@[^/]*\/(?:video|photo)\/(\d+)/)?.[1],
  x: (url) => url.pathname.match(/^\/(?:\w+|i\/web)\/status\/(\d+)/)?.[1],
  // A `/share/` link names a share, not the post: it is followed instead.
  instagram: (url) =>
    url.pathname.match(
      /^\/(?:(?!share\/)[\w.]+\/)?(?:p|reels?|tv)\/([\w-]+)/,
    )?.[1],
  facebook: (url) =>
    url.searchParams.get('story_fbid') ??
    url.searchParams.get('fbid') ??
    url.searchParams.get('v') ??
    // A post or video link may put a title slug before its id.
    url.pathname.match(
      /\/(?:posts|videos|reel)\/(?:[^/]+\/)?(pfbid[A-Za-z0-9]+|\d+)(?:\/|$)/,
    )?.[1],
}

const bareHost = (url: URL) =>
  url.hostname.toLowerCase().replace(/^(?:www|m|mobile|web)\./, '')

/**
 * The link as an https URL when it is on TikTok, X, Instagram or Facebook,
 * or on one of their short-link hosts; null otherwise. The only links worth
 * fetching while resolving a short link.
 */
export function socialPostUrl(raw: string): URL | null {
  const text = raw.trim()
  let url: URL
  try {
    url = new URL(/^https?:\/\//i.test(text) ? text : `https://${text}`)
  } catch {
    return null
  }
  url.protocol = 'https:'
  const host = bareHost(url)
  return host in PLATFORM_BY_HOST || SHORT_LINK_HOSTS.has(host) ? url : null
}

/**
 * The platform and post id a full post link names, or null when it is not a
 * TikTok, X, Instagram or Facebook post. Short links (`vm.tiktok.com`,
 * `t.co`, `fb.watch`, `/share/` links) must be followed to the full link first.
 */
export function parseSocialPostLink(raw: string): SocialPostLink | null {
  const url = socialPostUrl(raw)
  const platform = url && PLATFORM_BY_HOST[bareHost(url)]
  const postId = platform && POST_ID[platform](url)
  return platform && postId ? { platform, postId, url: url.href } : null
}
