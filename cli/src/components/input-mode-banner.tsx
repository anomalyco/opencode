import React from 'react'

import { PendingAttachmentsBanner } from './pending-attachments-banner'
import { useChatStore } from '../state/chat-store'

/**
 * Banner shown below the input box: the pending attachments, in the default
 * input mode only.
 */
export const InputModeBanner = () => {
  const inputMode = useChatStore((state) => state.inputMode)
  return inputMode === 'default' ? <PendingAttachmentsBanner /> : null
}
