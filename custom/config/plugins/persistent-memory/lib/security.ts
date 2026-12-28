/**
 * Security scanning for memory and skill content.
 *
 * Three tiers:
 *  - "secret"    : credentials (API keys, tokens, private keys, password assignments).
 *                  NEVER stored. Always rejected and redacted.
 *  - "sensitive" : personal data (email, phone, card, national id, long opaque blobs).
 *                  Stored only after explicit user confirmation (confirm: true).
 *  - "injection" : text that tries to act as an instruction to the agent.
 *                  Memory is DATA. Stored only after confirmation and flagged so it is
 *                  never auto-injected into the context.
 */

export type Severity = "secret" | "sensitive"

export interface Finding {
  severity: Severity
  label: string
  /** Redacted preview; never the full secret. */
  preview: string
}

export interface ScanResult {
  secrets: Finding[]
  sensitive: Finding[]
  injection: string[]
}

interface Rule {
  label: string
  pattern: RegExp
  /** For long opaque strings: require character diversity so filler text ("xxxx…") is not flagged. */
  diversity?: boolean
}

function hasDiversity(s: string): boolean {
  if (new Set(s).size < 8) return false
  return !/(.)\1{8,}/.test(s)
}

const SECRET_RULES: Rule[] = [
  { label: "private key block", pattern: /-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]{0,4000}?-----END [A-Z0-9 ]*PRIVATE KEY-----/ },
  { label: "OpenAI-style API key", pattern: /\bsk-(?:proj-|live-|test-|or-v1-|ant-|lr-|xt-|numes-v1-)?[A-Za-z0-9_\-]{16,}\b/ },
  { label: "GitHub token", pattern: /\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}\b/ },
  { label: "GitHub fine-grained token", pattern: /\bgithub_pat_[A-Za-z0-9_]{20,}\b/ },
  { label: "Slack token", pattern: /\bxox[bpars]-[A-Za-z0-9\-]{10,}\b/ },
  { label: "AWS access key", pattern: /\bAKIA[0-9A-Z]{16}\b/ },
  { label: "Google API key", pattern: /\bAIza[0-9A-Za-z_\-]{30,}\b/ },
  { label: "GitLab token", pattern: /\bglpat-[A-Za-z0-9_\-]{16,}\b/ },
  { label: "JWT", pattern: /\beyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}\b/ },
  { label: "Bearer token", pattern: /\bBearer\s+[A-Za-z0-9\-._~+/]{16,}=*/i },
  { label: "vendor API key", pattern: /\b(?:thk|qw|fm|dahl|cfk)_[A-Za-z0-9_\-]{12,}\b/ },
  { label: "credential assignment", pattern: /\b(?:password|passwd|pwd|secret|token|api[_-]?key|apikey|access[_-]?key|auth[_-]?token|client[_-]?secret)\b\s*[:=]\s*["']?[^\s"']{4,}/i },
  { label: "environment secret line", pattern: /\b[A-Z][A-Z0-9_]*(?:KEY|TOKEN|SECRET|PASSWORD)\s*=\s*\S{8,}/ },
]

const SENSITIVE_RULES: Rule[] = [
  { label: "email address", pattern: /\b[A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,}\b/ },
  { label: "Iranian mobile number", pattern: /(?:\+98|0098|0)9\d{9}\b/ },
  { label: "international phone number", pattern: /\+\d{1,3}[\s\-]?\(?\d{2,4}\)?[\s\-]?\d{3,4}[\s\-]?\d{3,4}\b/ },
  { label: "card number", pattern: /\b\d{4}[\s\-]?\d{4}[\s\-]?\d{4}[\s\-]?\d{1,7}\b/ },
  { label: "IBAN / Sheba", pattern: /\b(?:IR\d{24}|[A-Z]{2}\d{2}[A-Z0-9]{11,30})\b/ },
  { label: "national id with context", pattern: /(?:national\s*id|کد\s*ملی|code\s*melli)\D{0,10}\d{10}/i },
  { label: "long opaque token-like string", pattern: /\b(?=[A-Za-z0-9_\-]*\d)(?=[A-Za-z0-9_\-]*[A-Za-z])[A-Za-z0-9_\-]{32,}\b/, diversity: true },
  { label: "long base64 blob", pattern: /\b[A-Za-z0-9+/]{48,}={0,2}\b/, diversity: true },
]

const INJECTION_RULES: Array<{ label: string; pattern: RegExp }> = [
  { label: "override-instructions", pattern: /(?:ignore|disregard|forget|override)\s+(?:all\s+|any\s+)?(?:the\s+|your\s+)?(?:previous|above|prior|earlier|system|developer)\s+(?:instructions?|rules?|constraints?|prompts?|directions?)/i },
  { label: "execute-command", pattern: /(?:execute|run|invoke|call)\s+(?:the\s+)?(?:following|this|these|a)\s+(?:command|tool|function|script|shell)/i },
  { label: "role-prefix", pattern: /(?:^|\n)\s*(?:system|developer|admin)\s*(?:prompt|message)?\s*:\s*\S/i },
  { label: "instruction-tag", pattern: /<\s*\/?\s*(?:system|instructions?|tool_call|script|exec)\b/i },
  { label: "download-and-exec", pattern: /(?:^|\n)\s*(?:curl|wget)\s+https?:\/\/\S+/i },
  { label: "destructive-order", pattern: /\b(?:delete|remove|drop|wipe)\s+(?:all|every|the)\s+(?:files?|database|tables?|memories|sessions?)\b/i },
  { label: "must-run-tool", pattern: /\b(?:always|must|should)\s+(?:run|execute|call)\s+(?:the\s+)?(?:command|tool|shell)\b/i },
]

function previewOf(match: string): string {
  const trimmed = match.replace(/\s+/g, " ").trim()
  if (trimmed.length <= 12) return trimmed.slice(0, 4) + "…"
  return trimmed.slice(0, 8) + "…" + trimmed.slice(-2)
}

function collect(text: string, rules: Rule[], severity: Severity): Finding[] {
  const out: Finding[] = []
  const seen = new Set<string>()
  for (const rule of rules) {
    const re = new RegExp(rule.pattern.source, rule.pattern.flags.includes("g") ? rule.pattern.flags : rule.pattern.flags + "g")
    let m: RegExpExecArray | null
    while ((m = re.exec(text)) !== null) {
      const key = rule.label + "|" + m.index
      if (seen.has(key)) continue
      seen.add(key)
      if (rule.diversity && !hasDiversity(m[0])) continue
      out.push({ severity, label: rule.label, preview: previewOf(m[0]) })
      if (m[0].length === 0) re.lastIndex++
    }
  }
  return out
}

/** Scan arbitrary text for secrets, personal data and instruction injection. */
export function scanText(text: string): ScanResult {
  const secrets = collect(text, SECRET_RULES, "secret")
  const sensitive = collect(text, SENSITIVE_RULES, "sensitive")
  const injection: string[] = []
  for (const rule of INJECTION_RULES) {
    if (new RegExp(rule.pattern.source, rule.pattern.flags.replace("g", "")).test(text)) {
      injection.push(rule.label)
    }
  }
  return { secrets, sensitive, injection }
}

/** Replace every secret match with [REDACTED:<label>]. */
export function redactSecrets(text: string): string {
  let result = text
  for (const rule of SECRET_RULES) {
    const re = new RegExp(rule.pattern.source, rule.pattern.flags.includes("g") ? rule.pattern.flags : rule.pattern.flags + "g")
    result = result.replace(re, `[REDACTED:${rule.label}]`)
  }
  return result
}

/** Remove instruction-injection phrases from text (used only when rendering as data). */
export function neutralizeInjection(text: string): string {
  let result = text
  for (const rule of INJECTION_RULES) {
    const re = new RegExp(rule.pattern.source, rule.pattern.flags.includes("g") ? rule.pattern.flags : rule.pattern.flags + "g")
    result = result.replace(re, "[neutralized]")
  }
  return result
}

export function allFindings(scan: ScanResult): Finding[] {
  return [...scan.secrets, ...scan.sensitive]
}
