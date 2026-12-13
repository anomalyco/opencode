// Keep the sidebar identity after removal without retaining the SSH command or its options.
export async function sshTargetKey(target: string) {
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(target.trim()))

  return Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, "0")).join("")
}

export async function previousSshID(
  target: string,
  identities: Readonly<Record<string, string>>,
  inUse: (id: string) => boolean,
) {
  const id = identities[await sshTargetKey(target)]

  return id && !inUse(id) ? id : undefined
}
