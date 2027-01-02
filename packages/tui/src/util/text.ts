/** Normalize CRLF line breaks to LF and drop remaining carriage returns. */
export function sanitizeCarriageReturns(text: string) {
  return text.replace(/\r\n/g, "\n").replace(/\r/g, "")
}
