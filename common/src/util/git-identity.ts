/**
 * `codebuff_metadata.git_identity`: which organisation a checkout belongs to,
 * so Freebuff can tell which company or school an account works for.
 *
 * It holds the host and the owner (the first path segment) of the `origin`
 * remote, e.g. `github.com` and `acme` for `git@github.com:acme/api.git`, and
 * what follows the `@` in `git config user.email`. Nothing else: never the
 * repository's name, a path, a branch, or the address itself. A remote on an
 * SSH alias, an intranet short name or an IP address is left out, and so is a
 * no-reply or placeholder address: none of them names an organisation.
 *
 * Lives in `common` because the SDK builds the value and the server reads it
 * back through the same normalisers, so neither a hand-written client nor a
 * later SDK change can put anything else into these fields.
 */
import { repoKeyFromRemote } from '../desktop-cloud/repo-key'

/** Whether clients send it at all: `false`, and the SDK reads nothing from git for it. */
export const SEND_GIT_IDENTITY = true

export type GitIdentity = {
  remote_host?: string
  remote_owner?: string
  email_domain?: string
}

/** Longer than any real value; a larger one is not ours and is not parsed. */
export const MAX_GIT_IDENTITY_CHARS = 1_000

/** Two or more labels, the last one alphabetic at its start: `10.0.0.5` and a
 *  bare `gitlab` are not domain names. */
const DOMAIN_NAME =
  /^(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z][a-z0-9-]{0,61}[a-z0-9]$/
/** Reserved for documentation and testing (RFC 2606, RFC 6761), or only
 *  meaningful on one machine or network: `jane@Janes-MacBook.local` names a
 *  laptop, not an employer. */
const UNROUTABLE_TLDS = new Set([
  'arpa',
  'example',
  'home',
  'internal',
  'invalid',
  'lan',
  'local',
  'localdomain',
  'localhost',
  'test',
])
const PLACEHOLDER_DOMAIN = /(^|\.)example\.(com|net|org)$/
/** `Host github.com-work` in `~/.ssh/config` is how one machine holds two
 *  accounts on one of these hosts; the remote then names the alias. */
const SSH_ALIAS_OF_PUBLIC_HOST =
  /^(github\.com|gitlab\.com|bitbucket\.org)-[a-z0-9._-]+$/
/** Azure DevOps' SSH remotes are `v3/<organisation>/<project>/<repository>`. */
const AZURE_SSH_HOST = /^(ssh\.dev\.azure\.com|vs-ssh\.visualstudio\.com)$/

function isPublicDomainName(name: string): boolean {
  if (name.length > 253 || !DOMAIN_NAME.test(name)) return false
  if (UNROUTABLE_TLDS.has(name.slice(name.lastIndexOf('.') + 1))) return false
  return !PLACEHOLDER_DOMAIN.test(name)
}

/** A git server's host name, lowercased, or null when it is not one. */
export function normalizeGitHost(value: unknown): string | null {
  if (typeof value !== 'string') return null
  const host = value
    .trim()
    .toLowerCase()
    .replace(SSH_ALIAS_OF_PUBLIC_HOST, '$1')
  return isPublicDomainName(host) ? host : null
}

/** A repository owner (a user, an organisation or a top-level group),
 *  lowercased, or null. Hosts treat owners case-insensitively. */
export function normalizeGitOwner(value: unknown): string | null {
  if (typeof value !== 'string') return null
  const owner = value.trim().toLowerCase()
  return /^[a-z0-9][a-z0-9._-]{0,99}$/.test(owner) ? owner : null
}

/** An email DOMAIN, lowercased, or null. Only what follows the last `@`
 *  survives, so a whole address passed by mistake loses its local part. */
export function normalizeEmailDomain(value: unknown): string | null {
  if (typeof value !== 'string' || value.length > 320) return null
  const domain = value
    .slice(value.lastIndexOf('@') + 1)
    .trim()
    .toLowerCase()
    .replace(/\.$/, '')
  if (!isPublicDomainName(domain)) return null
  // GitHub's and GitLab's commit-email relays (`users.noreply.github.com`).
  if (domain.split('.').includes('noreply')) return null
  return domain
}

/**
 * The host and owner of a git remote URL, or null. Built on
 * `repoKeyFromRemote`, so the https, ssh and scp-like spellings of one remote
 * agree, credentials and ports are dropped, and a path or `file://` remote is
 * not a hosted repository. The owner is the FIRST path segment (GitHub's
 * organisation, GitLab's top-level group); the repository's name is the last
 * and is never returned.
 */
export function gitRemoteHostAndOwner(
  remoteUrl: string | null | undefined,
): { host: string; owner: string } | null {
  const key = repoKeyFromRemote(remoteUrl)
  if (!key) return null
  const [rawHost, ...segments] = key.split('/')
  const host = normalizeGitHost(rawHost)
  if (!host) return null
  if (AZURE_SSH_HOST.test(host) && segments[0] === 'v3') segments.shift()
  if (segments.length < 2) return null
  const owner = normalizeGitOwner(segments[0])
  return owner ? { host, owner } : null
}

/** What the SDK sends for a checkout, or undefined when there is nothing. */
export function buildGitIdentity(input: {
  /** `git remote get-url origin` */
  remoteUrl?: string | null
  /** `git config user.email`: only an address with a local part counts */
  email?: string | null
}): GitIdentity | undefined {
  const remote = gitRemoteHostAndOwner(input.remoteUrl)
  const emailDomain =
    input.email && input.email.trim().lastIndexOf('@') > 0
      ? normalizeEmailDomain(input.email)
      : null
  if (!remote && !emailDomain) return undefined
  return {
    ...(remote && { remote_host: remote.host, remote_owner: remote.owner }),
    ...(emailDomain && { email_domain: emailDomain }),
  }
}

/**
 * The server's reading of the JSON string in `codebuff_metadata.git_identity`.
 * Every field goes through the same normaliser the SDK used, and an unknown
 * field is dropped, because anything that can reach the endpoint can send
 * anything. Null when nothing is left.
 */
export function parseGitIdentity(raw: string): GitIdentity | null {
  if (raw.length > MAX_GIT_IDENTITY_CHARS) return null
  // Anything but an object has none of the three fields.
  let fields: Record<string, unknown> | null
  try {
    fields = JSON.parse(raw)
  } catch {
    return null
  }
  const owner = normalizeGitOwner(fields?.remote_owner)
  const host = owner ? normalizeGitHost(fields?.remote_host) : null
  const emailDomain = normalizeEmailDomain(fields?.email_domain)
  if (!owner && !emailDomain) return null
  return {
    ...(host && { remote_host: host }),
    ...(owner && { remote_owner: owner }),
    ...(emailDomain && { email_domain: emailDomain }),
  }
}
