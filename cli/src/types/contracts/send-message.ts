import type { PendingAttachment } from '../store'
import type { AgentMode } from '../../utils/constants'
import type { ChatMessage } from '../chat'
import type {
  SponsoredTurnPlan,
  SponsoredTurnResult,
} from '../../utils/sponsored-run'

export type PostUserMessageFn = (prev: ChatMessage[]) => ChatMessage[]

/**
 * A sponsored turn, run IN the conversation (#3989) rather than beside it.
 *
 * It rides the ordinary send path so it streams into the transcript and holds
 * the chain -- which is what queues the user's next message behind it -- but it
 * is NOT the user's turn: no user bubble, fresh agent memory, nothing written
 * back to the conversation's run state, no steering, and no Freebuff session
 * or credits, because the sponsor's grant pays for it.
 */
export type SponsoredSend = {
  plan: SponsoredTurnPlan
  /** The row that marks where the sponsored stretch begins. */
  anchor: ChatMessage
  onSettled: (result: SponsoredTurnResult) => void
}

/**
 * An event turn: a background command this chat started has ended. It is the
 * conversation's own turn, with its memory and steering, but the user did not
 * type it: no user bubble, no draft attachments or bash output taken, no
 * send analytics, and it never starts a Freebuff session.
 */
export type WakeSend = {
  /** The transcript row shown instead of the prompt. */
  anchor: ChatMessage
}

export type SendMessageFn = (params: {
  content: string
  agentMode: AgentMode
  postUserMessage?: PostUserMessageFn
  attachments?: PendingAttachment[]
  sponsored?: SponsoredSend
  wake?: WakeSend
}) => Promise<void>
