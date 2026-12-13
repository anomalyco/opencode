/** OpenCode's own models with no input cost are the free tier; every other provider is paid or BYOK. */
export const isFreeModel = (model: { provider: { id: string }; cost?: { input: number } }) =>
  model.provider.id === "opencode" && (!model.cost || model.cost.input === 0)
