type GoModel = {
  id: string
  name: string
  requests: number
  allowance: number
  bonus?: number
  featured?: boolean
  fresh?: boolean
  limitedTime?: boolean
  regions?: boolean
}

// Requests are per 5 hours; allowances are monthly usage at official API prices.
export const goModels: GoModel[] = [
  { id: "kimi-k3", name: "Kimi K3", requests: 110, allowance: 15 },
  {
    id: "kimi-k3.1-pro",
    name: "Kimi K3.1 Pro",
    requests: 147,
    allowance: 15,
    featured: true,
  },
  { id: "qwen3.8-max", name: "Qwen3.8 Max", requests: 160, allowance: 15 },
  { id: "qwen4-max", name: "Qwen4 Max", requests: 460, allowance: 15, fresh: true },
  { id: "grok-4.7", name: "Grok 4.7", requests: 169, allowance: 15 },
  { id: "glm-5.4", name: "GLM-5.4", requests: 198, allowance: 15, featured: true, fresh: true },
  { id: "glm-5.3", name: "GLM-5.3", requests: 1467, allowance: 100, featured: true },
  { id: "step-5", name: "Step 5", requests: 1704, allowance: 60, featured: true, fresh: true, limitedTime: true },
  {
    id: "gemini-4-argon",
    name: "Gemini 4 Argon",
    requests: 220,
    allowance: 15,
  },
  { id: "glm-5.2", name: "GLM-5.2", requests: 880, allowance: 60 },
  { id: "deepseek-v4-pro", name: "DeepSeek V4 Pro", requests: 1050, allowance: 15 },
  { id: "hy4", name: "Hy4", requests: 2710, allowance: 60 },
  { id: "hy4-flash", name: "Hy4 flash", requests: 60700, allowance: 100, featured: true, fresh: true },
  { id: "gpt-5.6-luna", name: "GPT 5.6 Luna", requests: 2050, allowance: 15 },
  { id: "minimax-m4", name: "MiniMax M4", requests: 790, allowance: 15, featured: true, fresh: true },
  { id: "minimax-m3", name: "MiniMax M3", requests: 3200, allowance: 60 },
  { id: "mimo-v2.6-pro", name: "MiMo-V2.6-Pro", requests: 3250, allowance: 15 },
  { id: "minimax-m3.1-flash", name: "MiniMax M3.1 Flash", requests: 3880, allowance: 20 },
  { id: "claude-haiku-5-5", name: "Claude Haiku 5.5", requests: 3850, allowance: 15, featured: true },
  { id: "qwen3.7-plus", name: "Qwen3.7 Plus", requests: 4300, allowance: 60 },
  { id: "gpt-6-luna", name: "GPT 6 Luna", requests: 4230, allowance: 15, featured: true },
  { id: "qwen3.8-flash", name: "Qwen3.8 Flash", requests: 5400, allowance: 30, featured: true },
  { id: "glm-5.3-flash", name: "GLM-5.3-Flash", requests: 6320, allowance: 60 },
  {
    id: "deepseek-v4.1-flash",
    name: "DeepSeek V4.1 Flash",
    requests: 43330,
    allowance: 100,
    featured: true,
  },
  {
    id: "deepseek-v4.1-flash-fast",
    name: "DeepSeek V4.1 Flash Fast",
    requests: 8670,
    allowance: 20,
    limitedTime: true,
  },
  { id: "longcat-2.5", name: "LongCat 2.5", requests: 11400, allowance: 60, fresh: true },
  {
    id: "mimo-v2.6-flash",
    name: "MiMo-V2.6-Flash",
    requests: 30100,
    allowance: 60,
    featured: true,
  },
  {
    id: "muse-spark-1.3-contributor",
    name: "Muse Spark 1.3 Contributor",
    requests: 45300,
    allowance: 60,
    regions: true,
  },
  {
    id: "muse-spark-1.2-contributor",
    name: "Muse Spark 1.2 Contributor",
    requests: 45300,
    allowance: 60,
    regions: true,
  },
  {
    id: "beam-contributor",
    name: "Beam Contributor",
    requests: Infinity,
    allowance: Infinity,
    featured: true,
    fresh: true,
  },
  {
    id: "iceman-contributor-free",
    name: "Iceman Contributor Free",
    requests: Infinity,
    allowance: Infinity,
    limitedTime: true,
  },
  {
    id: "subq-savant-1.4-free",
    name: "SubQ Savant 1.4 Free",
    requests: Infinity,
    allowance: Infinity,
    featured: true,
    fresh: true,
    limitedTime: true,
  },
  {
    id: "muse-ember-1.1-free",
    name: "Muse Ember 1.1 Free",
    requests: Infinity,
    allowance: Infinity,
    fresh: true,
    limitedTime: true,
    regions: true,
  },
].sort((a, b) => a.requests - b.requests)

// Go Plus and Go Teams limits are published per model in the Console (packages/shared/src/domain/go-published-limits.ts).
const plusLimits: Record<string, [number, number]> = {
  "kimi-k3": [440, 60],
  "kimi-k3.1-pro": [588, 60],
  "qwen3.8-max": [640, 60],
  "qwen4-max": [1840, 60],
  "grok-4.7": [676, 60],
  "glm-5.4": [792, 60],
  "glm-5.3": [2933, 200],
  "step-5": [5100, 180],
  "gemini-4-argon": [880, 60],
  "glm-5.2": [2640, 180],
  "deepseek-v4-pro": [4200, 60],
  hy4: [10840, 240],
  "hy4-flash": [121000, 200],
  "gpt-5.6-luna": [8200, 60],
  "minimax-m4": [3160, 60],
  "minimax-m3": [9600, 180],
  "mimo-v2.6-pro": [13000, 60],
  "minimax-m3.1-flash": [15500, 80],
  "qwen3.7-plus": [12900, 180],
  "gpt-6-luna": [16920, 60],
  "claude-haiku-5-5": [15380, 60],
  "qwen3.8-flash": [16200, 90],
  "glm-5.3-flash": [18960, 180],
  "deepseek-v4.1-flash": [86670, 200],
  "deepseek-v4.1-flash-fast": [34670, 80],
  "longcat-2.5": [45600, 240],
  "mimo-v2.6-flash": [60200, 120],
  "muse-spark-1.3-contributor": [90600, 120],
  "muse-spark-1.2-contributor": [90600, 120],
  "beam-contributor": [Infinity, Infinity],
  "iceman-contributor-free": [Infinity, Infinity],
  "subq-savant-1.4-free": [Infinity, Infinity],
  "muse-ember-1.1-free": [Infinity, Infinity],
}

const teamsLimits: Record<string, [number, number]> = {
  "kimi-k3": [147, 20],
  "kimi-k3.1-pro": [196, 20],
  "qwen3.8-max": [213, 20],
  "qwen4-max": [613, 20],
  "grok-4.7": [225, 20],
  "glm-5.4": [264, 20],
  "glm-5.3": [1540, 105],
  "step-5": [1846, 65],
  "gemini-4-argon": [293, 20],
  "glm-5.2": [953, 65],
  "deepseek-v4-pro": [1400, 20],
  hy4: [2936, 65],
  "hy4-flash": [63700, 105],
  "gpt-5.6-luna": [2733, 20],
  "minimax-m4": [1053, 20],
  "minimax-m3": [3467, 65],
  "mimo-v2.6-pro": [4333, 20],
  "minimax-m3.1-flash": [4850, 25],
  "qwen3.7-plus": [4658, 65],
  "gpt-6-luna": [5640, 20],
  "claude-haiku-5-5": [5133, 20],
  "qwen3.8-flash": [6300, 35],
  "glm-5.3-flash": [6847, 65],
  "deepseek-v4.1-flash": [45500, 105],
  "deepseek-v4.1-flash-fast": [10830, 25],
  "longcat-2.5": [12350, 65],
  "mimo-v2.6-flash": [32608, 65],
  "muse-spark-1.3-contributor": [49075, 65],
  "muse-spark-1.2-contributor": [49075, 65],
  "beam-contributor": [Infinity, Infinity],
  "iceman-contributor-free": [Infinity, Infinity],
  "subq-savant-1.4-free": [Infinity, Infinity],
  "muse-ember-1.1-free": [Infinity, Infinity],
}

// A bonus multiplies a model's usual allowance, which is shown crossed out beside the current limits.
export const goPlanModels = goModels.map((model) => {
  const [plusRequests, plusAllowance] = plusLimits[model.id]!
  const [teamsRequests, teamsAllowance] = teamsLimits[model.id]!
  const bonus = model.bonus
  return {
    ...model,
    plusRequests,
    plusAllowance,
    teamsRequests,
    teamsAllowance,
    previous:
      bonus === undefined
        ? undefined
        : {
            requests: model.requests / bonus,
            allowance: model.allowance / bonus,
            plusRequests: plusRequests / bonus,
            plusAllowance: plusAllowance / bonus,
            teamsRequests: teamsRequests / bonus,
            teamsAllowance: teamsAllowance / bonus,
          },
  }
})
