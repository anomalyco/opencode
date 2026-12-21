/** Split an ordered token list into runs of consecutive tokens with the same speaker. */
export const group = <Item>(items: ReadonlyArray<Item>, speaker: (item: Item) => unknown) => {
  const turns: Array<Array<Item>> = []
  for (const item of items) {
    const last = turns.at(-1)
    if (last === undefined || speaker(last[0]) !== speaker(item)) turns.push([item])
    else last.push(item)
  }
  return turns
}

export * as SpeakerTurns from "./speaker-turns.js"
