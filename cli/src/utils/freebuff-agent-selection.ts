import {
  FREEBUFF_CLI_CATALOG_ROOT_AGENT_ID,
  getFreebuffBase3RootAgentIdForModel,
  getFreebuffRootAgentIdForModel,
} from '@codebuff/common/constants/free-agents'

import { getFreebuffModelDirectory } from '../state/freebuff-catalog-store'
import { getSelectedFreebuffModel } from '../state/freebuff-model-store'
import { CLI_HARNESS } from './constants'

/**
 * The CLI is locked to LITE, so this is effectively "which root does the
 * selected model run". Both harnesses have a root per picker model; CLI_HARNESS picks the
 * family. Fable 5.1 is a deliberate base2 exception for its trace campaign.
 * The default is currently base3; keeping both branches live preserves the
 * release-based rollback path for the CLI.
 *
 * Takes a plain model id: a catalog row has no id and runs the catalog root
 * (see `getAgentIdForMode`).
 */
export function getFreebuffCliAgentIdForModel(model: string): string {
  return CLI_HARNESS === 'base3'
    ? getFreebuffBase3RootAgentIdForModel(model)
    : getFreebuffRootAgentIdForModel(model)
}

/**
 * The root a turn on this selection runs. A catalog row (the selection is a
 * catalog key) runs the ONE catalog root, whose definition is built at runtime
 * from the row (`freebuffCatalogRootAgent`); a compiled model keeps its own.
 */
export function getFreebuffCliAgentIdForSelection(selection: string): string {
  return getFreebuffModelDirectory().row(selection)?.key === selection
    ? FREEBUFF_CLI_CATALOG_ROOT_AGENT_ID
    : getFreebuffCliAgentIdForModel(selection)
}

export function getAgentIdForMode(): string {
  return getFreebuffCliAgentIdForSelection(getSelectedFreebuffModel())
}
