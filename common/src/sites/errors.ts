export class SitesClientError extends Error {
  constructor(
    public status: number,
    public code: string,
    message: string,
    /** The server's own error code, when it sent one. */
    public serverCode?: string,
    /** From a 429's Retry-After header. */
    public retryAfterMs?: number,
  ) {
    super(message)
  }
}
