// Core tools mark metadata only after applying their own limits. Keeping the marker out of band lets their results
// through without trusting caller-provided metadata fields or changing the public result shape.
const truncated = new WeakSet<object>()

export const markTruncated = <T extends { readonly truncated: boolean }>(metadata: T) => {
  if (metadata.truncated) truncated.add(metadata)
  return metadata
}

export const isMarkedTruncated = (metadata: unknown) =>
  typeof metadata === "object" && metadata !== null && truncated.has(metadata)
