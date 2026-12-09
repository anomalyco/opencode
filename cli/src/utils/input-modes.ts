// Input mode types and configurations
// To add a new mode:
// 1. Add it to the InputMode type
// 2. Add its configuration to INPUT_MODE_CONFIGS

export type InputMode =
  | 'default'
  | 'bash'
  | 'homeDir'
  | 'plan'
  | 'review'
  | 'interview'
  | 'skill'
  | 'help'

// Theme color keys that are valid color values (must match ChatTheme keys)
export type ThemeColorKey =
  | 'foreground'
  | 'background'
  | 'error'
  | 'warning'
  | 'success'
  | 'info'
  | 'muted'
  | 'imageCardBorder'
  | 'link'

export type InputModeConfig = {
  /** Prefix icon shown before input (e.g., "!" for bash) */
  icon: string | null
  /** Colored label shown before input (e.g., "Plan") */
  label: string | null
  /** Theme color key for icon and border */
  color: ThemeColorKey
  /** Input placeholder text */
  placeholder: string
  /** Width adjustment for the prefix (icon width + padding) */
  widthAdjustment: number
  /** Whether to disable slash command suggestions */
  disableSlashSuggestions: boolean
}

export const INPUT_MODE_CONFIGS: Record<InputMode, InputModeConfig> = {
  default: {
    icon: null,
    label: null,
    color: 'foreground',
    placeholder: 'enter a coding task or / for commands',
    widthAdjustment: 0,
    disableSlashSuggestions: false,
  },
  bash: {
    icon: null,
    label: '!',
    color: 'info',
    placeholder: 'enter bash command...',
    widthAdjustment: 4, // ` ! ` (3 chars) + 1 padding
    disableSlashSuggestions: true,
  },
  homeDir: {
    icon: null,
    label: null,
    color: 'warning',
    placeholder: 'enter a coding task or / for commands',
    widthAdjustment: 0,
    disableSlashSuggestions: false,
  },
  interview: {
    icon: null,
    label: 'Interview',
    color: 'info',
    placeholder: 'describe a feature/bug or other request to be fleshed out...',
    widthAdjustment: 12,
    disableSlashSuggestions: true,
  },
  skill: {
    icon: null,
    // Label is replaced with the pending skill's name at render time
    // (chat-input-bar), so the mode banner names what is about to run.
    label: 'Skill',
    color: 'info',
    placeholder: 'add instructions for this skill, or press Enter to run it as-is...',
    widthAdjustment: 8,
    disableSlashSuggestions: true,
  },
  plan: {
    icon: null,
    label: 'Plan',
    color: 'info',
    placeholder: 'describe what you want to plan...',
    widthAdjustment: 7,
    disableSlashSuggestions: true,
  },
  review: {
    icon: null,
    label: 'Review',
    color: 'info',
    placeholder: 'describe what to review...',
    widthAdjustment: 9,
    disableSlashSuggestions: true,
  },
  help: {
    icon: null,
    label: null,
    color: 'info',
    placeholder: 'enter a coding task or / for commands',
    widthAdjustment: 0,
    disableSlashSuggestions: false,
  },
}

export function getInputModeConfig(mode: InputMode): InputModeConfig {
  return INPUT_MODE_CONFIGS[mode]
}
