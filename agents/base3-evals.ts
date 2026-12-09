import { createBase3CliRoot } from './base3'
import { OPUS_MODEL } from './constants'

/**
 * base3 on Opus as buffbench runs it.
 *
 * `noAskUser` matters: there is no human in an eval, so an ask_user call would
 * stall the run rather than gather anything.
 */
const definition = {
  ...createBase3CliRoot({ model: OPUS_MODEL, noAskUser: true }),
  id: 'base3-evals',
  displayName: 'Buffy the Evals Agent',
}

export default definition
