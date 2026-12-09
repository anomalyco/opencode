import { describe, expect, test } from 'bun:test'

import { parseSocialPostLink } from '../social-post-link'

// The post id is the duplicate key: every form of one post must give the same id.
describe('parseSocialPostLink', () => {
  test.each([
    [
      'https://www.tiktok.com/@maker/video/7301234567890123456?is_from_webapp=1',
      'tiktok',
      '7301234567890123456',
    ],
    [
      'tiktok.com/@maker/photo/7301234567890123456',
      'tiktok',
      '7301234567890123456',
    ],
    [
      'https://www.tiktok.com/@/video/7301234567890123456',
      'tiktok',
      '7301234567890123456',
    ],
    [
      'https://x.com/maker/status/1861234567890123456?s=20',
      'x',
      '1861234567890123456',
    ],
    [
      'https://mobile.twitter.com/maker/status/1861234567890123456',
      'x',
      '1861234567890123456',
    ],
    [
      'https://x.com/i/web/status/1861234567890123456',
      'x',
      '1861234567890123456',
    ],
    [
      'https://www.instagram.com/p/C1a2B3c4D5e/?igsh=abc',
      'instagram',
      'C1a2B3c4D5e',
    ],
    ['https://www.instagram.com/reel/C1a2B3c4D5e/', 'instagram', 'C1a2B3c4D5e'],
    [
      'https://www.instagram.com/maker/reel/C1a2B3c4D5e/',
      'instagram',
      'C1a2B3c4D5e',
    ],
    [
      'https://www.facebook.com/maker/posts/pfbid02abcDEF123',
      'facebook',
      'pfbid02abcDEF123',
    ],
    [
      'https://www.facebook.com/reel/1535656380759655',
      'facebook',
      '1535656380759655',
    ],
    [
      'https://m.facebook.com/watch/?v=1535656380759655',
      'facebook',
      '1535656380759655',
    ],
    [
      'https://www.facebook.com/permalink.php?story_fbid=123456&id=789',
      'facebook',
      '123456',
    ],
    [
      'https://www.facebook.com/maker/videos/wished-i-had-this-sooner/1535656380759655/',
      'facebook',
      '1535656380759655',
    ],
    [
      'https://www.facebook.com/maker/posts/free-ai-coding-agent/pfbid02abcDEF123',
      'facebook',
      'pfbid02abcDEF123',
    ],
  ])('%s', (link, platform, postId) => {
    expect(parseSocialPostLink(link)).toMatchObject({ platform, postId })
  })

  test.each([
    'https://www.tiktok.com/@maker',
    'https://x.com/maker',
    'https://www.instagram.com/maker/',
    'https://vm.tiktok.com/ZMabc123/',
    'https://www.instagram.com/share/reel/BAabc123',
    'https://www.facebook.com/share/v/1AbCdEfGh/',
    'https://www.facebook.com/maker/videos/freebuff-is-free/',
    'https://youtube.com/watch?v=abc',
    'https://evil.com/x.com/maker/status/1',
    'ftp://x.com/maker/status/1',
    'not a link',
  ])('rejects %s', (link) => {
    expect(parseSocialPostLink(link)).toBeNull()
  })
})
