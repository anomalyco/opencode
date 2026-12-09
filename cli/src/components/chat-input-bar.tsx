import {
  isShallowScanRoot,
  SHALLOW_SCAN_MAX_DEPTH,
} from '@codebuff/common/project-file-tree'
import React from 'react'

import { Button } from './button'
import { ClickableTitleBox } from './clickable-title-box'
import { MultipleChoiceForm } from './ask-user'
import { FeedbackContainer } from './feedback-container'
import { InputModeBanner } from './input-mode-banner'
import { MultilineInput, type MultilineInputHandle } from './multiline-input'
import { SponsoredAccountPrompt } from './sponsored-account-prompt'
import { SuggestionMenu, type SuggestionItem } from './suggestion-menu'
import { useAskUserBridge } from '../hooks/use-ask-user-bridge'
import { useEvent } from '../hooks/use-event'
import { getProjectRoot, tryGetProjectRoot } from '../project-files'
import { useChatStore } from '../state/chat-store'
import { useSponsoredRunStore } from '../state/sponsored-run-store'
import { shouldInterceptChatInputKey } from '../utils/chat-input-key-intercept'
import {
  dispatchProfileSurveyInput,
  getProfileSurveyKeyContext,
} from '../state/profile-survey-store'
import { readClipboardText } from '../utils/clipboard-image'
import { getInputModeConfig } from '../utils/input-modes'
import { captureCliFunnel, cliFunnelKey } from '../utils/cli-product-funnel'
import { recordTypedInput } from '../utils/input-profile'
import { sponsoredRunFor } from '../utils/sponsored-run'
import { BORDER_CHARS } from '../utils/ui-constants'

import type { useTheme } from '../hooks/use-theme'
import type { InputValue } from '../types/store'
import type { MouseEvent } from '@opentui/core'

type Theme = ReturnType<typeof useTheme>

interface ChatInputBarProps {
  // Input state
  inputValue: string
  cursorPosition: number
  setInputValue: (
    value: InputValue | ((prev: InputValue) => InputValue),
  ) => void
  inputFocused: boolean
  inputRef: React.MutableRefObject<MultilineInputHandle | null>
  inputPlaceholder: string
  lastEditDueToNav: boolean

  // Suggestion menus
  hasSlashSuggestions: boolean
  hasMentionSuggestions: boolean
  hasSuggestionMenu: boolean
  slashSuggestionItems: SuggestionItem[]
  agentSuggestionItems: SuggestionItem[]
  fileSuggestionItems: SuggestionItem[]
  slashSelectedIndex: number
  agentSelectedIndex: number
  onSlashItemClick?: (index: number) => void
  onMentionItemClick?: (index: number) => void

  // Layout
  theme: Theme
  terminalHeight: number
  separatorWidth: number
  shouldCenterInputVertically: boolean
  inputBoxTitle: string | undefined
  onQueuePreviewClick?: () => void
  isCompactHeight: boolean

  // Feedback mode
  feedbackMode: boolean
  handleExitFeedback: () => void

  // Handlers
  handleSubmit: () => Promise<void>
  onPaste: (fallbackText?: string) => void
  onInterruptStream: () => void
}

export const ChatInputBar = ({
  inputValue,
  cursorPosition,
  setInputValue,
  inputFocused,
  inputRef,
  inputPlaceholder,
  lastEditDueToNav,
  hasSlashSuggestions,
  hasMentionSuggestions,
  hasSuggestionMenu,
  slashSuggestionItems,
  agentSuggestionItems,
  fileSuggestionItems,
  slashSelectedIndex,
  agentSelectedIndex,
  onSlashItemClick,
  onMentionItemClick,
  theme,
  terminalHeight,
  separatorWidth,
  shouldCenterInputVertically,
  inputBoxTitle,
  onQueuePreviewClick,
  isCompactHeight,
  feedbackMode,
  handleExitFeedback,
  handleSubmit,
  onPaste,
  onInterruptStream,
}: ChatInputBarProps) => {
  const inputMode = useChatStore((state) => state.inputMode)
  const chatSessionId = useChatStore((state) => state.chatSessionId)
  const pendingSkillName = useChatStore((state) => state.pendingSkillName)

  const baseModeConfig = getInputModeConfig(inputMode)
  // Skill mode names the pending skill in the banner so the user can see
  // what their text will be attached to. Skill names run up to 64 chars;
  // keep the banner narrow enough to leave room for typing.
  const skillLabel =
    inputMode === 'skill' && pendingSkillName
      ? pendingSkillName.length > 24
        ? `${pendingSkillName.slice(0, 23)}…`
        : pendingSkillName
      : null
  const modeConfig = skillLabel
    ? {
        ...baseModeConfig,
        label: skillLabel,
        widthAdjustment: skillLabel.length + 3,
      }
    : baseModeConfig
  const askUserState = useChatStore((state) => state.askUserState)
  const sponsoredAccountAsk = useSponsoredRunStore(
    (state) => state.snapshot?.account ?? null,
  )
  const hasAnyPreview = hasSuggestionMenu
  const composerVisible =
    !sponsoredAccountAsk &&
    !feedbackMode &&
    !askUserState
  React.useEffect(() => {
    if (composerVisible)
      captureCliFunnel(
        'composer',
        'shown',
        { thread_id: cliFunnelKey(chatSessionId) },
        chatSessionId,
      )
  }, [composerVisible, chatSessionId])
  const recordComposerTyped = useEvent((text: string) => {
    recordTypedInput(text)
    if (text.trim() && (inputMode === 'default' || inputMode === 'skill'))
      captureCliFunnel(
        'draft',
        'started',
        { thread_id: cliFunnelKey(chatSessionId) },
        chatSessionId,
      )
  })

  // In the home directory (or an ancestor) the file tree is only scanned a few
  // levels deep, so tell the user why deeper files don't show up.
  const mentionMenuFooter = isShallowScanRoot(tryGetProjectRoot())
    ? `Files shown up to ${SHALLOW_SCAN_MAX_DEPTH} levels deep — open a project folder for full results`
    : undefined

  // Increase menu size on larger screen heights
  const normalModeMaxVisible = terminalHeight > 35 ? 15 : 10
  const { submitAnswers, skip } = useAskUserBridge()
  const [askUserTitle] = React.useState(' Some questions for you ')

  // Shared key intercept handler for suggestion menu navigation and history navigation
  const handleKeyIntercept = useEvent(
    (key: {
      name?: string
      sequence?: string
      shift?: boolean
      ctrl?: boolean
      meta?: boolean
      option?: boolean
    }) => {
      const draft = useChatStore.getState()
      return shouldInterceptChatInputKey(key, {
        inputMode: draft.inputMode,
        hasSlashSuggestions,
        hasMentionSuggestions,
        lastEditDueToNav: draft.lastEditDueToNav,
        cursorPosition: draft.cursorPosition,
        inputLength: draft.inputValue.length,
        profileSurvey: getProfileSurveyKeyContext(),
      })
    },
  )

  const handleSurveyPaste = useEvent((fallbackText?: string) => {
    const context = getProfileSurveyKeyContext()
    const draft = useChatStore.getState()
    if (
      context?.question.sponsoredKind === 'text' &&
      context.textEditing &&
      draft.inputMode === 'default' &&
      !draft.inputValue
    ) {
      dispatchProfileSurveyInput({
        type: 'text',
        text: fallbackText ?? readClipboardText() ?? '',
        now: Date.now(),
      })
      return
    }
    onPaste(fallbackText)
  })

  // A sponsored run waiting on the user's sign-in or key takes the composer's
  // place, as ask_user does; the run continues once it is answered. Ahead of
  // every other mode: the chat keyboard is off while it waits, so a banner
  // drawn instead would leave nothing that can answer it.
  if (sponsoredAccountAsk) {
    return (
      <SponsoredAccountPrompt
        // A new question mounts clean: a cursor left on one question's Yes
        // never carries into the next.
        key={sponsoredAccountAsk.kind}
        ask={sponsoredAccountAsk}
        onAnswer={(answer) =>
          sponsoredRunFor(getProjectRoot()).answerAccountStep(answer)
        }
        onInterrupt={onInterruptStream}
      />
    )
  }

  if (feedbackMode) {
    return (
      <FeedbackContainer
        inputRef={inputRef}
        onExitFeedback={handleExitFeedback}
        width={separatorWidth}
      />
    )
  }

  const handleFormSubmit = (
    answers: { question: string; answer: string }[],
  ) => {
    if (!askUserState) return

    // Convert accordion-style answers to the format expected by submitAnswers
    const formattedAnswers = askUserState.questions.map((q, idx) => {
      const answerObj = answers[idx]
      if (!answerObj || answerObj.answer === 'Skipped') {
        return { questionIndex: idx }
      }

      // For multi-select questions, always use selectedOptions array format
      if (q.multiSelect) {
        // Split by ', ' to get individual options (even if just one)
        const selectedOptions = answerObj.answer.split(', ').filter(Boolean)

        // Check if all selected options match known options (not "other" text)
        const allMatchKnownOptions = selectedOptions.every((selected) =>
          q.options.some((opt) => {
            const label = typeof opt === 'string' ? opt : opt.label
            return label === selected
          }),
        )

        if (allMatchKnownOptions && selectedOptions.length > 0) {
          return {
            questionIndex: idx,
            selectedOptions,
          }
        }

        // Otherwise it's an "other" text answer for multi-select
        return {
          questionIndex: idx,
          otherText: answerObj.answer,
        }
      }

      // For single-select questions, check if the answer matches one of the options
      const matchingOptionIndex = q.options.findIndex((opt) => {
        const label = typeof opt === 'string' ? opt : opt.label
        return label === answerObj.answer
      })

      if (matchingOptionIndex >= 0) {
        return {
          questionIndex: idx,
          selectedOption: answerObj.answer,
        }
      }

      // Otherwise it's an "other" text answer
      return {
        questionIndex: idx,
        otherText: answerObj.answer,
      }
    })

    submitAnswers(formattedAnswers)
  }

  const handleFormSkip = () => {
    if (!askUserState) return
    skip()
    onInterruptStream()
  }

  const effectivePlaceholder =
    inputMode === 'default' ? inputPlaceholder : modeConfig.placeholder
  const borderColor = theme[modeConfig.color]

  if (askUserState) {
    return (
      <box
        title={askUserTitle}
        titleAlignment="center"
        style={{
          width: '100%',
          borderStyle: 'single',
          borderColor: theme.primary,
          customBorderChars: BORDER_CHARS,
        }}
      >
        <MultipleChoiceForm
          questions={askUserState.questions}
          onSubmit={handleFormSubmit}
          onSkip={handleFormSkip}
        />
      </box>
    )
  }

  // Compact mode: no border, minimal chrome, supports menus and multiline
  if (isCompactHeight) {
    const compactMaxHeight = Math.floor(terminalHeight / 2)
    return (
      <>
        {hasSlashSuggestions ? (
          <SuggestionMenu
            items={slashSuggestionItems}
            selectedIndex={slashSelectedIndex}
            maxVisible={5}
            prefix="/"
            onItemClick={onSlashItemClick}
          />
        ) : null}
        {hasMentionSuggestions ? (
          <SuggestionMenu
            items={[...agentSuggestionItems, ...fileSuggestionItems]}
            selectedIndex={agentSelectedIndex}
            maxVisible={5}
            prefix="@"
            onItemClick={onMentionItemClick}
            footer={mentionMenuFooter}
          />
        ) : null}
        {inputBoxTitle && onQueuePreviewClick && (
          <Button
            onClick={(event) => {
              if ((event as MouseEvent | undefined)?.button === 0) {
                onQueuePreviewClick()
              }
            }}
            style={{
              width: '100%',
              height: 1,
              paddingLeft: 1,
              paddingRight: 1,
              backgroundColor: theme.surface,
              overflow: 'hidden',
            }}
          >
            <text style={{ fg: theme.muted, wrapMode: 'none' }}>
              {inputBoxTitle.trim()}
            </text>
          </Button>
        )}
        <box
          style={{
            flexDirection: 'row',
            alignItems: 'flex-start',
            width: '100%',
            paddingLeft: 1,
            paddingRight: 1,
            backgroundColor: theme.surface,
          }}
        >
          {modeConfig.label && (
            <box style={{ flexShrink: 0, paddingRight: 1 }}>
              <text>
                <span
                  bg={theme.info}
                  fg={theme.background}
                >{` ${modeConfig.label} `}</span>
              </text>
            </box>
          )}
          {modeConfig.icon && (
            <box
              style={{
                flexShrink: 0,
                paddingRight: 1,
              }}
            >
              <text style={{ fg: theme[modeConfig.color] }}>
                {modeConfig.icon}
              </text>
            </box>
          )}
          {/* In default modes the compact box has no border or label, so it can
              read as a passive status line. A shell-style prompt glyph signals
              that it's a focusable input — costs no extra height. */}
          {!modeConfig.label && !modeConfig.icon && (
            <box style={{ flexShrink: 0 }}>
              <text style={{ fg: theme.primary }}>❯</text>
            </box>
          )}
          <MultilineInput
            value={inputValue}
            onChange={setInputValue}
            onSubmit={handleSubmit}
            onPaste={handleSurveyPaste}
            onTypedText={recordComposerTyped}
            onKeyIntercept={handleKeyIntercept}
            placeholder={effectivePlaceholder}
            focused={inputFocused && !feedbackMode}
            maxHeight={compactMaxHeight}
            ref={inputRef}
            cursorPosition={cursorPosition}
          />
        </box>
        <InputModeBanner />
      </>
    )
  }

  return (
    <>
      <ClickableTitleBox
        title={inputBoxTitle}
        titleAlignment="center"
        onTitleClick={onQueuePreviewClick}
        style={{
          width: '100%',
          borderStyle: 'single',
          borderColor,
          customBorderChars: BORDER_CHARS,
          paddingLeft: 1,
          paddingRight: 1,
          paddingTop: 0,
          paddingBottom: 0,
          flexDirection: 'column',
          gap: hasAnyPreview ? 1 : 0,
        }}
      >
        {hasSlashSuggestions ? (
          <SuggestionMenu
            items={slashSuggestionItems}
            selectedIndex={slashSelectedIndex}
            maxVisible={normalModeMaxVisible}
            prefix="/"
            onItemClick={onSlashItemClick}
          />
        ) : null}
        {hasMentionSuggestions ? (
          <SuggestionMenu
            items={[...agentSuggestionItems, ...fileSuggestionItems]}
            selectedIndex={agentSelectedIndex}
            maxVisible={normalModeMaxVisible}
            prefix="@"
            onItemClick={onMentionItemClick}
            footer={mentionMenuFooter}
          />
        ) : null}
        <box
          style={{
            flexDirection: 'column',
            justifyContent: shouldCenterInputVertically
              ? 'center'
              : 'flex-start',
            minHeight: shouldCenterInputVertically ? 3 : undefined,
            gap: 0,
          }}
        >
          <box
            style={{
              flexDirection: 'row',
              alignItems: shouldCenterInputVertically ? 'center' : 'flex-start',
              width: '100%',
            }}
          >
            {modeConfig.label && (
              <box style={{ flexShrink: 0, paddingRight: 1 }}>
                <text>
                  <span
                    bg={theme.info}
                    fg={theme.background}
                  >{` ${modeConfig.label} `}</span>
                </text>
              </box>
            )}
            {modeConfig.icon && (
              <box
                style={{
                  flexShrink: 0,
                  paddingRight: 1,
                }}
              >
                <text style={{ fg: theme[modeConfig.color] }}>
                  {modeConfig.icon}
                </text>
              </box>
            )}
            <box style={{ flexGrow: 1, minWidth: 0 }}>
              <MultilineInput
                value={inputValue}
                onChange={setInputValue}
                onSubmit={handleSubmit}
                onPaste={handleSurveyPaste}
                onTypedText={recordComposerTyped}
                onKeyIntercept={handleKeyIntercept}
                placeholder={effectivePlaceholder}
                focused={inputFocused && !feedbackMode}
                maxHeight={Math.floor(terminalHeight / 2)}
                ref={inputRef}
                cursorPosition={cursorPosition}
              />
            </box>
          </box>
        </box>
      </ClickableTitleBox>
      <InputModeBanner />
    </>
  )
}
