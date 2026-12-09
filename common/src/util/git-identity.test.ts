import { describe, expect, test } from 'bun:test'

import {
  buildGitIdentity,
  gitRemoteHostAndOwner,
  parseGitIdentity,
} from './git-identity'

describe('gitRemoteHostAndOwner', () => {
  test('https, ssh and scp-style spellings of one remote agree', () => {
    const expected = { host: 'github.com', owner: 'acme' }
    for (const remote of [
      'https://github.com/Acme/api.git',
      'https://jane:ghp_secret@github.com/acme/api',
      'ssh://git@github.com:22/acme/api.git',
      'git@github.com:acme/api.git\n',
      // The ssh-config alias that holds a second account on one host.
      'git@github.com-work:acme/api.git',
    ]) {
      expect(gitRemoteHostAndOwner(remote)).toEqual(expected)
    }
  })

  test('a self-hosted server keeps its host; the owner is the top-level namespace', () => {
    expect(
      gitRemoteHostAndOwner(
        'https://gitlab.acme.com:8443/platform/tools/api.git',
      ),
    ).toEqual({ host: 'gitlab.acme.com', owner: 'platform' })
    expect(
      gitRemoteHostAndOwner('git@ssh.dev.azure.com:v3/acme/Billing/api'),
    ).toEqual({ host: 'ssh.dev.azure.com', owner: 'acme' })
  })

  test('no remote, a path, or a host that names no organisation is nothing', () => {
    for (const remote of [
      undefined,
      null,
      '',
      '/home/jane/code/api',
      'file:///home/jane/code/api',
      'git@work:acme/api.git',
      'https://10.0.0.5/acme/api.git',
      'https://nas.local/jane/api.git',
      'https://github.com/acme',
      // Only the repository's name is left once Azure's `v3` is skipped.
      'git@ssh.dev.azure.com:v3/api',
    ]) {
      expect(gitRemoteHostAndOwner(remote)).toBeNull()
    }
  })
})

describe('the commit email', () => {
  test('keeps the domain and drops the local part', () => {
    expect(buildGitIdentity({ email: 'Jane.Doe@Acme.com\n' })).toEqual({
      email_domain: 'acme.com',
    })
  })

  test('an address that names no organisation is nothing', () => {
    for (const email of [
      undefined,
      '',
      'jane',
      '@acme.com',
      '12345+jane@users.noreply.github.com',
      'jane@Janes-MacBook-Pro.local',
      'you@example.com',
    ]) {
      expect(buildGitIdentity({ email })).toBeUndefined()
    }
  })
})

describe('the git_identity wire value', () => {
  test('what the SDK builds is what the server reads back, and holds no name or local part', () => {
    const sent = buildGitIdentity({
      remoteUrl: 'git@github.com:Acme/billing-api.git',
      email: 'jane.doe@acme.com',
    })
    expect(sent).toEqual({
      remote_host: 'github.com',
      remote_owner: 'acme',
      email_domain: 'acme.com',
    })
    const wire = JSON.stringify(sent)
    expect(wire).not.toContain('jane')
    expect(wire).not.toContain('billing-api')
    expect(parseGitIdentity(wire)).toEqual(sent!)
    expect(buildGitIdentity({ remoteUrl: null, email: null })).toBeUndefined()
  })

  test('the server keeps the three fields only, through the same normalisers', () => {
    expect(
      parseGitIdentity(
        JSON.stringify({
          remote_host: 'work',
          remote_owner: 'Acme',
          email_domain: 'jane.doe@Acme.com',
          repo: 'billing-api',
          path: '/home/jane/code',
        }),
      ),
    ).toEqual({ remote_owner: 'acme', email_domain: 'acme.com' })
    for (const raw of ['', '{not json', 'null', '42', '[]', '{}']) {
      expect(parseGitIdentity(raw)).toBeNull()
    }
    expect(
      parseGitIdentity(`{"remote_owner":"acme","pad":"${'a'.repeat(1_000)}"}`),
    ).toBeNull()
  })
})
