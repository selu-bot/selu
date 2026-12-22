import { createContext, useCallback, useContext, useEffect, useId, useRef, useState, type ReactNode } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useBlocker } from '@tanstack/react-router'
import { AlertTriangle, Check, Clock, ExternalLink, Info, Link2 } from 'lucide-react'
import { ApiError, api } from '../../api'
import { defineTranslations, useLanguage, useTranslations } from '../../i18n'
import { formatInTimeZone } from '../../shared/dateTime'
import { useNotices } from '../../notices'
import { Button, ConfirmDialog, Field, Input, SecretField } from '../../shared/ui'
import { ManagementSheet } from '../management/Management'
import { MY_SKILLS_KEY, countdown, imageSource, inputFor, lostByLeaving, mySkillsApi, safeLink, secondsLeft, stepIsOver, stepMissing, stepValues, withSkill, worstLoss, type ConnectStep, type LeavingLoses, type MySkill, type SkillLink } from './mySkillsApi'
import { WATCHING_KEY } from './watchingApi'
import './WhatICanDo.css'

const messages = defineTranslations(
  {
    intro: 'This is connected step by step. I’ll lead you through it.',
    fieldsFirst: 'Fill in and save what is asked for above first.',
    start: 'Connect', again: 'Link again',
    connectedAs: 'Connected as {account}', connected: 'Connected',
    notConnected: 'Not connected yet',
    needsLinking: 'This has to be linked again',
    pausedUntil: 'Paused until {time}. There is nothing you need to do — I’ll carry on by myself.',
    paused: 'Paused for now. There is nothing you need to do — I’ll carry on by myself.',
    disconnect: 'Disconnect',
    disconnectTitle: 'Disconnect {name}?',
    disconnectBody: 'I’ll end the link and delete everything I kept for it on this Selu. You can connect it again at any time.',
    disconnected: 'Disconnected',
    disconnectError: 'That could not be disconnected',
    next: 'Continue', cancel: 'Cancel', close: 'Close',
    waiting: 'I’m waiting for the other side. This page moves on by itself.',
    validFor: 'Valid for {time}', expired: 'This has run out.', fresh: 'Get a new one',
    copy: 'Copy', copied: 'Copied',
    done: 'Connected. I can use this now.',
    doneAs: 'Connected as {account}. I can use this now.',
    tryAgain: 'Try again',
    startError: 'That could not be started',
    stepError: 'That didn’t go through',
    lost: 'This is no longer open. Start again.',
    missing: 'Fill this in.',
    required: 'Needed', optional: 'Optional',
    show: 'Show what you type', hide: 'Hide what you type',
    picture: 'Picture to scan with the other device',
    openPage: 'Open the page',
    sheetTitle: 'Connect',
    leaveTitle: 'Leave now?',
    leaveCode: 'The code stops working as soon as you leave, and nothing gets connected. If you still want to type it in, stay here until that is done.',
    leaveShown: 'What is shown here stops working as soon as you leave, and nothing gets connected. If you still want to use it, stay here until that is done.',
    leave: 'Leave', stay: 'Stay here',
    loadError: 'I couldn’t load this skill.', retry: 'Try again',
  },
  {
    intro: 'Das wird Schritt für Schritt verbunden. Ich führe dich durch.',
    fieldsFirst: 'Trag zuerst ein und speichere, wonach oben gefragt wird.',
    start: 'Verbinden', again: 'Neu verbinden',
    connectedAs: 'Verbunden als {account}', connected: 'Verbunden',
    notConnected: 'Noch nicht verbunden',
    needsLinking: 'Das muss neu verbunden werden',
    pausedUntil: 'Pausiert bis {time}. Du musst nichts tun – ich mache von selbst weiter.',
    paused: 'Macht gerade Pause. Du musst nichts tun – ich mache von selbst weiter.',
    disconnect: 'Trennen',
    disconnectTitle: '{name} trennen?',
    disconnectBody: 'Ich beende die Verbindung und lösche alles, was ich dafür auf diesem Selu aufbewahrt habe. Du kannst es jederzeit wieder verbinden.',
    disconnected: 'Getrennt',
    disconnectError: 'Das konnte nicht getrennt werden',
    next: 'Weiter', cancel: 'Abbrechen', close: 'Schließen',
    waiting: 'Ich warte auf die andere Seite. Diese Seite geht von selbst weiter.',
    validFor: 'Noch {time} gültig', expired: 'Das ist abgelaufen.', fresh: 'Neu anfordern',
    copy: 'Kopieren', copied: 'Kopiert',
    done: 'Verbunden. Ich kann das jetzt nutzen.',
    doneAs: 'Verbunden als {account}. Ich kann das jetzt nutzen.',
    tryAgain: 'Noch einmal versuchen',
    startError: 'Das konnte nicht gestartet werden',
    stepError: 'Das ist nicht angekommen',
    lost: 'Das ist nicht mehr offen. Fang noch einmal an.',
    missing: 'Trag das ein.',
    required: 'Nötig', optional: 'Optional',
    show: 'Eingabe anzeigen', hide: 'Eingabe ausblenden',
    picture: 'Bild zum Scannen mit dem anderen Gerät',
    openPage: 'Seite öffnen',
    sheetTitle: 'Verbinden',
    leaveTitle: 'Jetzt gehen?',
    leaveCode: 'Der Code funktioniert nicht mehr, sobald du gehst, und es wird nichts verbunden. Wenn du ihn noch eingeben möchtest, bleib hier, bis das erledigt ist.',
    leaveShown: 'Was hier angezeigt wird, funktioniert nicht mehr, sobald du gehst, und es wird nichts verbunden. Wenn du es noch nutzen möchtest, bleib hier, bis das erledigt ist.',
    leave: 'Gehen', stay: 'Hier bleiben',
    loadError: 'Ich konnte diesen Skill nicht laden.', retry: 'Erneut versuchen',
  },
)
type Copy = Record<keyof typeof messages.en, string>

/** How the steps tell the sheet they are in what leaving would cost: `null` once nothing would be lost. */
type Hold = (key: string, loses: LeavingLoses | null) => void
const LeaveGuard = createContext<Hold | null>(null)

/**
 * For a sheet that holds a skill's steps. Leaving gives the attempt up, and
 * a code that is shown stops working with it — so closing the sheet, going
 * to another page or closing the tab asks first while something is shown.
 * `close` goes where the sheet's own closing went, and `guard` goes around
 * the sheet's content.
 */
export function useLeaveQuestion(onClose: () => void): { close: () => void; guard: (children: ReactNode) => ReactNode } {
  const copy = useTranslations(messages)
  const held = useRef(new Map<string, LeavingLoses>())
  // What closing the sheet would lose, once it was asked for.
  const [asking, setAsking] = useState<LeavingLoses | null>(null)
  const hold = useCallback<Hold>((key, loses) => {
    if (loses) held.current.set(key, loses)
    else held.current.delete(key)
  }, [])
  const loses = () => worstLoss(held.current.values())
  // Going to another page, back or forward; and, with the browser's own question, closing or reloading the tab.
  const blocker = useBlocker({ shouldBlockFn: () => loses() !== null, enableBeforeUnload: () => loses() !== null, withResolver: true })
  const blocked = blocker.status === 'blocked'
  const lost = asking ?? (blocked ? loses() ?? 'shown' : null)
  const close = () => {
    // The question is on screen already: Escape there answers it, and is not a second wish to close.
    if (lost !== null) return
    const now = loses()
    if (now) setAsking(now)
    else onClose()
  }
  const stay = () => { setAsking(null); if (blocked) blocker.reset() }
  // Leaving after all: the steps leave the page, and the skill hears that the attempt is given up.
  const leave = () => {
    setAsking(null)
    held.current.clear()
    if (blocked) blocker.proceed()
    else onClose()
  }
  const guard = (children: ReactNode) => <LeaveGuard.Provider value={hold}>
    {children}
    <ConfirmDialog open={lost !== null} title={copy.leaveTitle} message={lost === 'shown' ? copy.leaveShown : copy.leaveCode}
      confirmLabel={copy.leave} cancelLabel={copy.stay} destructive onCancel={stay} onConfirm={leave} />
  </LeaveGuard.Provider>
  return { close, guard }
}

/** The current time, ticking once a second while something counts down. */
function useNow(ticking: boolean): number {
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    if (!ticking) return
    setNow(Date.now())
    const timer = window.setInterval(() => setNow(Date.now()), 1000)
    return () => window.clearInterval(timer)
  }, [ticking])
  return now
}

/**
 * Everything a skill connects by steps it leads through itself: where each
 * stands, the way to connect or link it again, and the way to disconnect.
 * `startNow` begins the steps at once — for someone who came from a card
 * that says it has to be linked again.
 */
export function SkillLinks({ skill, startNow = false }: { skill: MySkill; startNow?: boolean }) {
  const copy = useTranslations(messages)
  const links = skill.connections ?? []
  if (links.length === 0) return null
  return <>{links.map((link, index) => <LinkPanel key={link.capability_id} skill={skill} link={link} copy={copy} startNow={startNow && index === 0} />)}</>
}

function LinkPanel({ skill, link, copy, startNow }: { skill: MySkill; link: SkillLink; copy: Copy; startNow: boolean }) {
  const cache = useQueryClient(), notices = useNotices()
  const locale = useLanguage() === 'de' ? 'de-DE' : 'en-US'
  const session = useQuery({ queryKey: ['session'], queryFn: api.session, staleTime: Infinity })
  const [step, setStep] = useState<ConnectStep | null>(null)
  const [confirming, setConfirming] = useState(false)
  const fail = (error: unknown, title: string) => {
    if (error instanceof ApiError && error.code?.startsWith('connect.') && error.explanation) notices.notify({ kind: 'error', title, body: error.explanation })
    else notices.error(error, title)
  }
  const readAgain = () => {
    void cache.invalidateQueries({ queryKey: MY_SKILLS_KEY })
    void cache.invalidateQueries({ queryKey: WATCHING_KEY })
    void cache.invalidateQueries({ queryKey: ['cards'] })
    void cache.invalidateQueries({ queryKey: ['home'] })
  }
  // The card that led here goes away once it is linked, and this panel may go with it: the toast stays.
  const took = (next: ConnectStep) => {
    setStep(next)
    if (next.state === 'done') { notices.success(next.account ? copy.doneAs.replace('{account}', next.account) : copy.done); readAgain() }
  }
  // A session that is gone on the server is over here too.
  const lost = (error: unknown, title: string) => {
    if (error instanceof ApiError && error.status === 404) { setStep(null); notices.notify({ kind: 'error', title, body: copy.lost }) }
    else fail(error, title)
  }
  const start = useMutation({ mutationFn: () => mySkillsApi.startConnect(skill.id, link.capability_id), onSuccess: took, onError: (error) => fail(error, copy.startError) })
  const submit = useMutation({ mutationFn: (values: Record<string, string>) => mySkillsApi.submitStep(skill.id, step!.session, values), onSuccess: took, onError: (error) => lost(error, copy.stepError) })
  const refresh = useMutation({ mutationFn: () => mySkillsApi.refreshStep(skill.id, step!.session), onSuccess: took, onError: (error) => lost(error, copy.stepError) })
  const cancel = useMutation({ mutationFn: () => mySkillsApi.cancelStep(skill.id, step!.session), onSettled: () => setStep(null) })
  const disconnect = useMutation({
    mutationFn: () => mySkillsApi.disconnect(skill.id, link.capability_id),
    onSuccess: (next) => { cache.setQueryData<MySkill[]>(MY_SKILLS_KEY, (all) => withSkill(all, next)); readAgain(); setConfirming(false); setStep(null); notices.success(copy.disconnected) },
    onError: (error) => { setConfirming(false); fail(error, copy.disconnectError) },
  })

  // Someone who was sent here to link it again does not press a second button.
  const started = useRef(false)
  useEffect(() => {
    if (startNow && link.can_connect && !started.current) { started.current = true; start.mutate() }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [startNow, link.can_connect])

  // While something is shown, the server says when the other side has done its part.
  const following = step && step.state === 'show' ? `${step.session}:${step.rev}` : null
  useEffect(() => {
    if (!step || !following) return
    const abort = new AbortController()
    let stopped = false
    void (async () => {
      while (!stopped) {
        try {
          const next = await mySkillsApi.connectStep(skill.id, step.session, step.rev, abort.signal)
          if (stopped) return
          if (next.rev !== step.rev) { took(next); return }
        } catch (error) {
          if (stopped) return
          if (error instanceof ApiError && error.status === 404) { setStep(null); notices.notify({ kind: 'error', title: copy.stepError, body: copy.lost }); return }
          // The connection dropped for a moment: ask again shortly.
          await new Promise((resolve) => window.setTimeout(resolve, 2000))
        }
      }
    })()
    return () => { stopped = true; abort.abort() }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [following])

  // While something is shown, the sheet asks before it lets the person leave.
  const hold = useContext(LeaveGuard), holdKey = useId()
  const loses = lostByLeaving(step)
  useEffect(() => {
    hold?.(holdKey, loses)
    return () => hold?.(holdKey, null)
  }, [hold, holdKey, loses])

  // Leaving half-way is giving up: the skill hears it. Where a code is
  // shown the sheet has asked first.
  const open = useRef<ConnectStep | null>(null)
  open.current = step && !stepIsOver(step) ? step : null
  useEffect(() => () => {
    if (open.current) void mySkillsApi.cancelStep(skill.id, open.current.session).catch(() => undefined)
  }, [skill.id])

  const until = link.until ? formatInTimeZone(link.until, locale, session.data?.timezone ?? 'UTC', { dateStyle: 'medium', timeStyle: 'short' }) : null
  const busy = start.isPending || submit.isPending || refresh.isPending || cancel.isPending

  return <section className="can-do-link" aria-label={copy.sheetTitle}>
    {!step && <>
      {link.state === 'connected' && <p className="can-do-result is-success" role="status"><Check aria-hidden="true" /><span>{link.account ? copy.connectedAs.replace('{account}', link.account) : copy.connected}</span></p>}
      {link.state === 'needs_connecting' && <p className="can-do-result is-error" role="status"><AlertTriangle aria-hidden="true" /><span><strong>{copy.needsLinking}</strong>{link.message ? <><br />{link.message}</> : null}</span></p>}
      {link.state === 'paused' && <p className="can-do-result is-info" role="status"><Clock aria-hidden="true" /><span>{link.message ? <>{link.message}<br /></> : null}{until ? copy.pausedUntil.replace('{time}', until) : copy.paused}</span></p>}
      {link.state === 'not_connected' && <p className="management-muted">{link.can_connect ? copy.intro : copy.fieldsFirst}</p>}
      <div className="final-actions">
        {link.state !== 'connected' && link.state !== 'paused' && <Button variant="primary" leadingIcon={<Link2 />} loading={start.isPending} disabled={!link.can_connect} onClick={() => start.mutate()}>{link.state === 'needs_connecting' ? copy.again : copy.start}</Button>}
        {link.can_disconnect && <Button variant={link.state === 'connected' ? 'secondary' : 'ghost'} disabled={start.isPending} onClick={() => setConfirming(true)}>{copy.disconnect}</Button>}
      </div>
    </>}
    {step && <StepPanel key={`${step.session}:${step.state}`} step={step} copy={copy} busy={busy}
      onSubmit={(values) => submit.mutate(values)} onRefresh={() => refresh.mutate()} onCancel={() => cancel.mutate()}
      onRetry={() => start.mutate()} onClose={() => setStep(null)} refreshing={refresh.isPending} submitting={submit.isPending} />}
    <ConfirmDialog open={confirming} title={copy.disconnectTitle.replace('{name}', skill.name)} message={copy.disconnectBody} confirmLabel={copy.disconnect} cancelLabel={copy.cancel} destructive busy={disconnect.isPending} onCancel={() => setConfirming(false)} onConfirm={() => disconnect.mutate()} />
  </section>
}

function StepPanel({ step, copy, busy, submitting, refreshing, onSubmit, onRefresh, onCancel, onRetry, onClose }: {
  step: ConnectStep; copy: Copy; busy: boolean; submitting: boolean; refreshing: boolean
  onSubmit: (values: Record<string, string>) => void; onRefresh: () => void; onCancel: () => void; onRetry: () => void; onClose: () => void
}) {
  const [typed, setTyped] = useState<Record<string, string>>({})
  const [missing, setMissing] = useState<string[]>([])
  const [copied, setCopied] = useState(false)
  const now = useNow(step.state === 'show' && Boolean(step.expires_at))
  const left = secondsLeft(step.expires_at, now)
  const expired = left === 0
  const picture = imageSource(step.image)
  const link = safeLink(step.link)
  const head = <>
    {step.title && <h4 className="can-do-step-title">{step.title}</h4>}
    {step.text && step.state !== 'failed' && <p className="can-do-step-text">{step.text}</p>}
  </>

  if (step.state === 'done') return <div className="can-do-step" aria-live="polite">
    <p className="can-do-result is-success" role="status"><Check aria-hidden="true" /><span>{step.account ? copy.doneAs.replace('{account}', step.account) : copy.done}</span></p>
    {step.text && <p className="can-do-step-text">{step.text}</p>}
    <div className="final-actions"><Button variant="primary" onClick={onClose}>{copy.close}</Button></div>
  </div>

  if (step.state === 'failed') return <div className="can-do-step" aria-live="polite">
    {step.title && <h4 className="can-do-step-title">{step.title}</h4>}
    <p className="can-do-result is-error" role="alert"><AlertTriangle aria-hidden="true" /><span>{step.text}</span></p>
    {link && <a className="can-do-step-link" href={link} target="_blank" rel="noopener noreferrer"><ExternalLink aria-hidden="true" />{step.link?.label || copy.openPage}</a>}
    <div className="final-actions">
      {step.can_retry && <Button variant="primary" loading={busy} onClick={onRetry}>{copy.tryAgain}</Button>}
      <Button onClick={onClose} disabled={busy}>{copy.close}</Button>
    </div>
  </div>

  if (step.state === 'input') return <form className="can-do-step" noValidate aria-live="polite" onSubmit={(event) => {
    event.preventDefault()
    if (busy) return
    const lacking = stepMissing(step.fields, typed)
    setMissing(lacking)
    if (lacking.length === 0) onSubmit(stepValues(step.fields, typed))
  }}>
    {head}
    {link && <a className="can-do-step-link" href={link} target="_blank" rel="noopener noreferrer"><ExternalLink aria-hidden="true" />{step.link?.label || copy.openPage}</a>}
    {step.fields.map((field, index) => {
      const how = inputFor(field)
      const value = typed[field.name] ?? ''
      const onChange = (text: string) => { setTyped((all) => ({ ...all, [field.name]: text })); setMissing((all) => all.filter((name) => name !== field.name)) }
      return <Field key={field.name} label={field.label} hint={field.hint ?? undefined} optional={field.required ? copy.required : copy.optional} error={missing.includes(field.name) ? copy.missing : undefined}>
        {how.secret
          ? <SecretField value={value} onChange={(event) => onChange(event.target.value)} autoComplete="off" disabled={busy} showLabel={copy.show} hideLabel={copy.hide} />
          : <Input type={how.type} inputMode={how.inputMode} value={value} onChange={(event) => onChange(event.target.value)} autoComplete="off" autoCapitalize="none" spellCheck={false} disabled={busy} autoFocus={index === 0} />}
      </Field>
    })}
    <div className="final-actions">
      <Button type="submit" variant="primary" loading={submitting}>{copy.next}</Button>
      <Button onClick={onCancel} disabled={busy}>{copy.cancel}</Button>
    </div>
  </form>

  // `show`: something to type, scan or open somewhere else, and waiting.
  return <div className="can-do-step" aria-live="polite">
    {head}
    {step.code && <div className={`can-do-code${expired ? ' is-expired' : ''}`}>
      <output aria-label={step.code.split('').join(' ')}>{step.code}</output>
      <Button size="sm" disabled={expired} onClick={() => { void navigator.clipboard?.writeText(step.code ?? '').then(() => setCopied(true)).catch(() => undefined) }}>{copied ? copy.copied : copy.copy}</Button>
    </div>}
    {picture && <img className={`can-do-step-picture${expired ? ' is-expired' : ''}`} src={picture} alt={copy.picture} />}
    {link && <a className="can-do-step-link" href={link} target="_blank" rel="noopener noreferrer"><ExternalLink aria-hidden="true" />{step.link?.label || copy.openPage}</a>}
    {left !== null && <p className={`can-do-step-left${expired ? ' is-expired' : ''}`} role={expired ? 'alert' : undefined}><Clock aria-hidden="true" />{expired ? copy.expired : copy.validFor.replace('{time}', countdown(left))}</p>}
    {!expired && <p className="can-do-result is-info" role="status"><Info aria-hidden="true" /><span>{copy.waiting}</span></p>}
    <div className="final-actions">
      {step.can_refresh && <Button variant={expired ? 'primary' : 'secondary'} loading={refreshing} onClick={onRefresh}>{copy.fresh}</Button>}
      <Button onClick={onCancel} disabled={busy}>{copy.cancel}</Button>
    </div>
  </div>
}

/**
 * The steps of one skill on their own, in a sheet: opened from a card that
 * says the skill has to be linked again. The steps begin at once.
 */
export function LinkSkillSheet({ skillId, onClose }: { skillId: string | null; onClose: () => void }) {
  const copy = useTranslations(messages)
  const list = useQuery({ queryKey: MY_SKILLS_KEY, queryFn: mySkillsApi.list, enabled: skillId !== null })
  const skill = list.data?.find((candidate) => candidate.id === skillId) ?? null
  // The sheet keeps showing the skill while it closes.
  const [shown, setShown] = useState<MySkill | null>(null)
  useEffect(() => { if (skill) setShown(skill) }, [skill])
  const current = skill ?? shown
  const leaving = useLeaveQuestion(onClose)
  return <ManagementSheet open={skillId !== null} title={current?.name ?? copy.sheetTitle} description={current?.status_line} closeLabel={copy.close} onClose={leaving.close}>
    {leaving.guard(current && skillId !== null
      ? <div className="can-do-form"><SkillLinks key={current.id} skill={current} startNow /></div>
      : list.isError ? <p className="activity-note" role="status">{copy.loadError} <button type="button" className="activity-retry" onClick={() => void list.refetch()}>{copy.retry}</button></p> : null)}
  </ManagementSheet>
}
