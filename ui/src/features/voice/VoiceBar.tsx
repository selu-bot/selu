import { useEffect, useRef, useState } from 'react'
import { AudioLines, Mic, MicOff, ShieldCheck, Square, Volume2, X } from 'lucide-react'
import { BrandMark } from '../../components/BrandMark'
import { useSeluIdentity } from '../../components/SeluIdentity'
import { t, useTranslations } from '../../i18n'
import { useNotices } from '../../notices'
import { canStartAgain, statusOf, voiceCopy, type VoiceCopy } from './copy'
import type { VoiceQuestion, VoiceState } from './session'
import { useVoice } from './VoiceProvider'
import './voice.css'

type BarActions = {
  onMute: (muted: boolean) => void
  onStop: () => void
  onEnd: () => void
  onAgain: () => void
  onDismiss: () => void
  onSound: () => void
}

/** What takes the composer's place while a conversation is spoken: what is going on, and the ways to mute, stop and end. */
export function VoiceBarView({ state, name, copy, actions, level }: { state: VoiceState; name: string; copy: VoiceCopy; actions: BarActions; level?: React.Ref<HTMLSpanElement> }) {
  const { title, hint } = statusOf(state, copy, name)
  const over = state.phase === 'ended'
  const live = !over && state.phase !== 'microphone' && state.phase !== 'connecting'
  const answering = state.phase === 'speaking' || state.phase === 'working' || state.phase === 'thinking'
  return <div className="composer-wrap voice-wrap">
    <section className={`composer voice-bar is-${state.phase}${state.muted ? ' is-muted' : ''}`} aria-label={copy.talkingWith.replace('{name}', name)}>
      <span className="voice-orb" ref={level} aria-hidden="true"><AudioLines /></span>
      <div className="voice-status" role={over ? 'alert' : 'status'} aria-live={over ? 'assertive' : 'polite'}>
        <strong>{title}</strong>
        {hint && <small>{hint}</small>}
      </div>
      <div className="voice-actions">
        {over ? <>
          {canStartAgain(state.ending) && <button type="button" className="voice-button is-primary" onClick={actions.onAgain}><Mic aria-hidden="true" />{copy.again}</button>}
          <button type="button" className="voice-button" onClick={actions.onDismiss}>{copy.close}</button>
        </> : <>
          {state.soundBlocked && <button type="button" className="voice-button is-primary" title={copy.soundBlocked} onClick={actions.onSound}><Volume2 aria-hidden="true" />{copy.soundOn}</button>}
          {live && answering && <button type="button" className="voice-icon" aria-label={copy.stop} title={copy.stop} onClick={actions.onStop}><Square aria-hidden="true" /></button>}
          {live && <button type="button" className="voice-icon" aria-pressed={state.muted} aria-label={state.muted ? copy.unmute : copy.mute} title={state.muted ? copy.unmute : copy.mute} onClick={() => actions.onMute(!state.muted)}>{state.muted ? <MicOff aria-hidden="true" /> : <Mic aria-hidden="true" />}</button>}
          <button type="button" className="voice-button is-end" onClick={actions.onEnd}><X aria-hidden="true" />{copy.end}</button>
        </>}
      </div>
    </section>
  </div>
}

/** The voice bar of the conversation on screen, wired to the conversation of this tab. */
export function VoiceBar({ restartIn }: { /** What "Start talking" starts again: a conversation's id, or `new`. */ restartIn: string }) {
  const { state, controller, shown } = useVoice()
  const copy = useTranslations(voiceCopy)
  const { name } = useSeluIdentity()
  const orb = useRef<HTMLSpanElement>(null)
  // While this bar is on screen the conversation has a place; without one it is ended.
  useEffect(() => shown(), [shown])
  // The microphone's level moves the orb directly: 25 times a second is nothing to render a page for.
  useEffect(() => controller?.onLevel((level) => orb.current?.style.setProperty('--voice-level', Math.min(1, level * 6).toFixed(3))), [controller])
  if (!controller) return null
  return <VoiceBarView state={state} name={name} copy={copy} level={orb} actions={{
    onMute: (muted) => controller.setMuted(muted),
    onStop: () => controller.stopAnswer(),
    onEnd: () => controller.end(),
    onAgain: () => void controller.start(restartIn),
    onDismiss: () => controller.dismiss(),
    onSound: () => controller.resumeSound(),
  }} />
}

/** The question the Selu asks aloud, shown as well: with a spoken yes allowed the buttons are a second way, otherwise the only one. */
export function VoiceQuestionView({ question, muted, busy, copy, onAnswer }: { question: VoiceQuestion; muted: boolean; busy: boolean; copy: VoiceCopy; onAnswer: (approved: boolean) => void }) {
  const hint = !question.spokenOk ? copy.questionTap : muted ? copy.questionMuted : copy.questionSpoken
  return <section className="approval-card voice-question" role="alert" aria-labelledby={`voice-question-${question.id}`}>
    <div className="approval-icon"><ShieldCheck aria-hidden="true" /></div>
    <div className="approval-copy">
      <span className="eyebrow">{copy.questionTitle}</span>
      <h2 id={`voice-question-${question.id}`}>{question.text}</h2>
      <p>{hint}</p>
      <div className="approval-actions">
        <button type="button" disabled={busy} onClick={() => onAnswer(false)}>{copy.no}</button>
        <button type="button" className="is-primary" disabled={busy} onClick={() => onAnswer(true)}>{copy.yes}</button>
      </div>
    </div>
  </section>
}

export function VoiceQuestion() {
  const { state, controller } = useVoice()
  const copy = useTranslations(voiceCopy)
  const notices = useNotices()
  const [busy, setBusy] = useState(false)
  if (!state.question || !controller) return null
  const answer = (approved: boolean) => {
    setBusy(true)
    // Somebody may have answered elsewhere first, or the question ran out: say so.
    controller.answer(approved).catch((error: unknown) => notices.error(error, copy.answerNotTaken)).finally(() => setBusy(false))
  }
  return <div className="pinned-approval"><VoiceQuestionView question={state.question} muted={state.muted} busy={busy} copy={copy} onAnswer={answer} /></div>
}

/** What is being said right now, at the end of the conversation, until each line settles into a stored message. */
export function VoiceLinesView({ userLine, assistantLine, name, copy }: { userLine: string; assistantLine: string; name: string; copy: VoiceCopy }) {
  if (!userLine && !assistantLine) return null
  return <>
    {userLine && <article className="message-row is-user is-forming" aria-live="off">
      <div className="message-content">
        <div className="message-meta"><span>{t('you')}</span><span className="live-label" title={copy.youAreSaying}><i />{t('live')}</span></div>
        <div className="message-surface"><p>{userLine}</p></div>
      </div>
    </article>}
    {assistantLine && <article className="message-row is-assistant is-forming" aria-live="off">
      <div className="message-avatar"><BrandMark compact /></div>
      <div className="message-content">
        <div className="message-meta"><span>{name}</span><span className="live-label" title={copy.seluIsSaying.replace('{name}', name)}><i />{t('live')}</span></div>
        <div className="message-surface"><p>{assistantLine}</p></div>
      </div>
    </article>}
  </>
}

export function VoiceLines({ withoutAssistant }: { /** The Selu's answer is already forming on screen as written text. */ withoutAssistant: boolean }) {
  const { state } = useVoice()
  const copy = useTranslations(voiceCopy)
  const { name } = useSeluIdentity()
  return <VoiceLinesView userLine={state.userLine} assistantLine={withoutAssistant ? '' : state.assistantLine} name={name} copy={copy} />
}
