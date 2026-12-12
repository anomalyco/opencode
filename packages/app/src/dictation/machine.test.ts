import { describe, expect, test } from "bun:test"
import { IDLE, isBusy, isRecording, transition, type DictationState } from "./machine"

const requesting: DictationState = { status: "requesting", attempt: 1 }

const recording: DictationState = { status: "recording", attempt: 1 }

const transcribing: DictationState = { status: "transcribing", attempt: 1 }

describe("dictation machine", () => {
  test("starts only from idle", () => {
    expect(transition(IDLE, { type: "start", attempt: 1 })).toEqual(requesting)
    expect(transition(recording, { type: "start", attempt: 2 })).toBe(recording)
  })

  test("records once the permission grants the attempt", () => {
    expect(transition(requesting, { type: "recording.started", attempt: 1 })).toEqual(recording)
    expect(transition(requesting, { type: "recording.started", attempt: 2 })).toBe(requesting)
  })

  test("stops into transcription only for the recording attempt", () => {
    expect(transition(recording, { type: "stop", attempt: 1 })).toEqual(transcribing)
    expect(transition(recording, { type: "stop", attempt: 2 })).toBe(recording)
    expect(transition(recording, { type: "stop" })).toEqual(transcribing)
  })

  test("returns to idle after transcription or failure", () => {
    expect(transition(transcribing, { type: "transcribed", attempt: 1 })).toBe(IDLE)
    expect(transition(transcribing, { type: "failed", attempt: 1 })).toBe(IDLE)
    expect(transition(transcribing, { type: "transcribed", attempt: 2 })).toBe(transcribing)
  })

  test("cancels any phase without waiting for a late result", () => {
    expect(transition(requesting, { type: "cancel" })).toBe(IDLE)
    expect(transition(recording, { type: "cancel" })).toBe(IDLE)
    expect(transition(transcribing, { type: "cancel" })).toBe(IDLE)
    expect(transition(IDLE, { type: "cancel" })).toBe(IDLE)
  })

  test("selectors name the visible phases", () => {
    expect(isRecording(recording)).toBe(true)
    expect(isRecording(transcribing)).toBe(false)
    expect(isBusy(requesting)).toBe(true)
    expect(isBusy(transcribing)).toBe(true)
    expect(isBusy(recording)).toBe(false)
  })
})
