import { useEffect, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { AlertTriangle, Check, Info, Puzzle } from 'lucide-react'
import { ApiError, api } from '../../api'
import { defineTranslations, useLanguage, useTranslations } from '../../i18n'
import { formatInTimeZone } from '../../shared/dateTime'
import { serverTime } from '../home/ForYou'
import { useNotices } from '../../notices'
import { Button, ConfirmDialog, Field, Input, SecretField, StatusBadge } from '../../shared/ui'
import { ManagementSection, ManagementSheet } from '../management/Management'
import { MY_SKILLS_KEY, checkTone, fieldKey, inOrder, mySkillsApi, showsInput, statusTone, stillMissing, valuesToSend, withSkill, type MySkill, type SkillCheck, type SkillField } from './mySkillsApi'
import { SkillLinks, useLeaveQuestion } from './LinkSkill'
import { WATCHING_KEY } from './watchingApi'
import '../management/final-management.css'
import './WhatICanDo.css'

const messages = defineTranslations(
  {
    title: 'What I can do',
    description: 'My skills, and what each one needs from you. What you enter here is yours alone: nobody else on this Selu can use or see it.',
    loadError: 'I couldn’t load my skills.',
    retry: 'Try again',
    empty: 'No skills yet',
    emptyBody: 'The person who looks after this Selu can add skills. They show up here once they are there.',
    connected: 'Connected', needsYou: 'Needs something from you', waiting: 'Waiting', nothingNeeded: 'Nothing needed', paused: 'Paused',
    connect: 'Connect', manage: 'Manage', open: 'Open',
    sheetIntro: 'I keep what you enter encrypted and never show it again. You can replace or remove it at any time.',
    required: 'Needed', optional: 'Optional',
    saved: 'Saved', savedOn: 'Saved on {date}',
    replace: 'Replace', keep: 'Keep what is saved', remove: 'Remove',
    show: 'Show what you type', hide: 'Hide what you type',
    save: 'Save and check', saving: 'I’m checking whether that works. This can take a moment.',
    checkAgain: 'Check again',
    missing: 'Fill this in so I can use this skill.',
    nothingTyped: 'Enter something first.',
    saveError: 'That could not be saved',
    removeTitle: 'Remove this?', removeBody: 'I won’t be able to use {name} until you enter it again.', removed: 'Removed',
    removeError: 'That could not be removed',
    noFields: 'There is nothing for you to enter here.',
    cancel: 'Cancel', close: 'Close',
  },
  {
    title: 'Was ich kann',
    description: 'Meine Skills und was jeder von dir braucht. Was du hier einträgst, gehört nur dir: Niemand sonst auf diesem Selu kann es nutzen oder sehen.',
    loadError: 'Ich konnte meine Skills nicht laden.',
    retry: 'Erneut versuchen',
    empty: 'Noch keine Skills',
    emptyBody: 'Wer sich um dieses Selu kümmert, kann Skills hinzufügen. Sie erscheinen hier, sobald es welche gibt.',
    connected: 'Verbunden', needsYou: 'Braucht etwas von dir', waiting: 'Wartet', nothingNeeded: 'Nichts nötig', paused: 'Pausiert',
    connect: 'Verbinden', manage: 'Verwalten', open: 'Öffnen',
    sheetIntro: 'Ich bewahre verschlüsselt auf, was du einträgst, und zeige es nie wieder an. Du kannst es jederzeit ersetzen oder entfernen.',
    required: 'Nötig', optional: 'Optional',
    saved: 'Gespeichert', savedOn: 'Gespeichert am {date}',
    replace: 'Ersetzen', keep: 'Gespeichertes behalten', remove: 'Entfernen',
    show: 'Eingabe anzeigen', hide: 'Eingabe ausblenden',
    save: 'Speichern und prüfen', saving: 'Ich prüfe, ob das funktioniert. Das kann einen Moment dauern.',
    checkAgain: 'Noch einmal prüfen',
    missing: 'Trag das ein, damit ich diesen Skill nutzen kann.',
    nothingTyped: 'Trag zuerst etwas ein.',
    saveError: 'Das konnte nicht gespeichert werden',
    removeTitle: 'Das entfernen?', removeBody: 'Ich kann {name} erst wieder nutzen, wenn du es neu einträgst.', removed: 'Entfernt',
    removeError: 'Das konnte nicht entfernt werden',
    noFields: 'Hier gibt es nichts, was du eintragen musst.',
    cancel: 'Abbrechen', close: 'Schließen',
  },
)
type Copy = Record<keyof typeof messages.en, string>

const STATUS_COPY: Record<string, 'connected' | 'needsYou' | 'waiting' | 'nothingNeeded' | 'paused'> = { connected: 'connected', needs_you: 'needsYou', waiting: 'waiting', nothing_needed: 'nothingNeeded', paused: 'paused' }

/** The server's own sentence for a refusal it explained; the general wording otherwise. */
function useSkillFailure() {
  const notices = useNotices()
  return (error: unknown, title: string) => {
    if (error instanceof ApiError && error.code?.startsWith('skill.') && error.explanation) notices.notify({ kind: 'error', title, body: error.explanation })
    else notices.error(error, title)
  }
}

/** "What I can do" under Your Selu: every skill this person has, with where it stands and the way to connect it. */
export function WhatICanDo() {
  const copy = useTranslations(messages)
  const list = useQuery({ queryKey: MY_SKILLS_KEY, queryFn: mySkillsApi.list })
  const [open, setOpen] = useState<string | null>(null)
  const skills = inOrder(list.data ?? [])
  return <ManagementSection title={copy.title} description={copy.description}>
    <div id="what-i-can-do" aria-busy={list.isPending || undefined}>
      {list.isError && skills.length === 0 && <p className="activity-note" role="status">
        {copy.loadError} <button type="button" className="activity-retry" onClick={() => void list.refetch()}>{copy.retry}</button>
      </p>}
      {list.isSuccess && skills.length === 0 && <div className="activity-empty"><strong>{copy.empty}</strong><p>{copy.emptyBody}</p></div>}
      {skills.length > 0 && <ul className="can-do-list">
        {skills.map((skill) => {
          const needs = skill.status === 'needs_you'
          const action = needs ? copy.connect : skill.fields.length > 0 || (skill.connections?.length ?? 0) > 0 ? copy.manage : null
          return <li key={skill.id} className="can-do-row">
            <span className="can-do-icon" aria-hidden="true"><Puzzle /></span>
            <div className="can-do-copy">
              <div className="can-do-head"><strong>{skill.name}</strong><StatusBadge tone={statusTone(skill.status)}>{copy[STATUS_COPY[skill.status] ?? 'nothingNeeded']}</StatusBadge></div>
              <p>{skill.status_line}</p>
              {skill.status === 'connected' && skill.check && skill.check.outcome !== 'worked' && <p className={`can-do-check is-${checkTone(skill.check)}`}>{skill.check.message}</p>}
            </div>
            {action && <Button size="sm" variant={needs ? 'primary' : 'secondary'} aria-label={`${action}: ${skill.name}`} onClick={() => setOpen(skill.id)}>{action}</Button>}
          </li>
        })}
      </ul>}
    </div>
    <ConnectSkillSheet skillId={open} onClose={() => setOpen(null)} />
  </ManagementSection>
}

/**
 * The form one skill has for one person, generated from what the server
 * lists: a field for each thing only they can give. Opened from "What I can
 * do" and from the rows of "What I watch" that say something could be
 * connected.
 */
export function ConnectSkillSheet({ skillId, onClose }: { skillId: string | null; onClose: () => void }) {
  const copy = useTranslations(messages)
  const list = useQuery({ queryKey: MY_SKILLS_KEY, queryFn: mySkillsApi.list, enabled: skillId !== null })
  const skill = list.data?.find((candidate) => candidate.id === skillId) ?? null
  // The sheet keeps showing the skill while it closes.
  const [shown, setShown] = useState<MySkill | null>(null)
  useEffect(() => { if (skill) setShown(skill) }, [skill])
  const current = skill ?? shown
  // While a skill's own steps show a code, closing asks first.
  const leaving = useLeaveQuestion(onClose)
  return <ManagementSheet open={skillId !== null} title={current?.name ?? copy.title} description={current?.status_line} closeLabel={copy.close} onClose={leaving.close}>
    {leaving.guard(current && skillId !== null
      ? <ConnectForm key={current.id} skill={current} copy={copy} onClose={leaving.close} />
      : list.isError ? <p className="activity-note" role="status">{copy.loadError} <button type="button" className="activity-retry" onClick={() => void list.refetch()}>{copy.retry}</button></p> : null)}
  </ManagementSheet>
}

function ConnectForm({ skill, copy, onClose }: { skill: MySkill; copy: Copy; onClose: () => void }) {
  const cache = useQueryClient(), notices = useNotices(), fail = useSkillFailure()
  const locale = useLanguage() === 'de' ? 'de-DE' : 'en-US'
  const session = useQuery({ queryKey: ['session'], queryFn: api.session, staleTime: Infinity })
  const [typed, setTyped] = useState<Record<string, string>>({})
  const [replacing, setReplacing] = useState<ReadonlySet<string>>(new Set())
  const [missing, setMissing] = useState<ReadonlySet<string>>(new Set())
  const [check, setCheck] = useState<SkillCheck | null>(null)
  const [nothingTyped, setNothingTyped] = useState(false)
  const [removing, setRemoving] = useState<SkillField | null>(null)

  // What the server answered is the list's truth at once; what is watched follows.
  const keep = (next: MySkill) => {
    cache.setQueryData<MySkill[]>(MY_SKILLS_KEY, (all) => withSkill(all, next))
    void cache.invalidateQueries({ queryKey: WATCHING_KEY })
  }
  const answered = ({ skill: next, check: said }: { skill: MySkill; check: SkillCheck }) => {
    keep(next)
    setCheck(said)
    // What was typed is gone from the page as soon as it is stored.
    setTyped({})
    setReplacing(new Set())
  }
  const save = useMutation({
    mutationFn: () => mySkillsApi.save(skill.id, valuesToSend(skill.fields, typed)),
    onSuccess: answered,
    onError: (error) => fail(error, copy.saveError),
  })
  const again = useMutation({ mutationFn: () => mySkillsApi.check(skill.id), onSuccess: answered, onError: (error) => fail(error, copy.saveError) })
  const remove = useMutation({
    mutationFn: (field: SkillField) => mySkillsApi.remove(skill.id, field),
    onSuccess: (next) => { keep(next); setRemoving(null); setCheck(null); notices.success(copy.removed) },
    onError: (error) => { setRemoving(null); fail(error, copy.removeError) },
  })
  const busy = save.isPending || again.isPending

  const submit = () => {
    const lacking = stillMissing(skill.fields, typed)
    setMissing(new Set(lacking.map(fieldKey)))
    if (lacking.length > 0) return
    if (valuesToSend(skill.fields, typed).length === 0) { setNothingTyped(true); return }
    setNothingTyped(false)
    setCheck(null)
    save.mutate()
  }
  const savedLine = (field: SkillField) => {
    if (!field.set_at) return copy.saved
    return copy.savedOn.replace('{date}', formatInTimeZone(serverTime(field.set_at), locale, session.data?.timezone ?? 'UTC', { dateStyle: 'medium' }))
  }
  const tone = checkTone(check)

  const links = skill.connections ?? []
  if (skill.fields.length === 0) return <div className="can-do-form">
    {links.length > 0 ? <SkillLinks skill={skill} /> : <>
      <p className="management-muted">{copy.noFields}</p>
      <div className="final-actions"><Button onClick={onClose}>{copy.close}</Button></div>
    </>}
  </div>

  return <div className="can-do-form">
  <form className="can-do-form" noValidate onSubmit={(event) => { event.preventDefault(); if (!busy) submit() }}>
    <p className="management-muted">{copy.sheetIntro}</p>
    {skill.fields.map((field) => {
      const key = fieldKey(field)
      const input = showsInput(field, replacing)
      const value = typed[key] ?? ''
      const onChange = (text: string) => { setTyped((all) => ({ ...all, [key]: text })); setNothingTyped(false); setMissing((all) => { const next = new Set(all); next.delete(key); return next }) }
      return <div className="can-do-field" key={key}>
        {input
          ? <Field label={field.label} hint={field.hint ?? undefined} optional={field.required ? copy.required : copy.optional} error={missing.has(key) ? copy.missing : undefined}>
            {field.secret
              ? <SecretField value={value} onChange={(event) => onChange(event.target.value)} autoComplete="off" disabled={busy} showLabel={copy.show} hideLabel={copy.hide} />
              : <Input value={value} onChange={(event) => onChange(event.target.value)} autoComplete="off" autoCapitalize="none" spellCheck={false} disabled={busy} />}
          </Field>
          : <div className="can-do-saved">
            <div><strong>{field.label}</strong><small><Check aria-hidden="true" /> {savedLine(field)}</small></div>
            <div className="final-list-actions">
              <Button size="sm" aria-label={`${copy.replace}: ${field.label}`} disabled={busy} onClick={() => setReplacing((all) => new Set(all).add(key))}>{copy.replace}</Button>
              <Button size="sm" variant="ghost" aria-label={`${copy.remove}: ${field.label}`} disabled={busy} onClick={() => setRemoving(field)}>{copy.remove}</Button>
            </div>
          </div>}
        {input && field.is_set && <button type="button" className="activity-retry can-do-keep" disabled={busy} onClick={() => { setReplacing((all) => { const next = new Set(all); next.delete(key); return next }); setTyped((all) => ({ ...all, [key]: '' })) }}>{copy.keep}</button>}
      </div>
    })}
    {nothingTyped && <div className="management-inline-error" role="alert">{copy.nothingTyped}</div>}
    {busy && <p className="can-do-result is-info" role="status"><Info aria-hidden="true" /><span>{copy.saving}</span></p>}
    {!busy && check && <p className={`can-do-result is-${tone}`} role={tone === 'error' ? 'alert' : 'status'}>
      {tone === 'success' ? <Check aria-hidden="true" /> : tone === 'error' ? <AlertTriangle aria-hidden="true" /> : <Info aria-hidden="true" />}
      <span>{check.message}</span>
    </p>}
    <div className="final-actions">
      <Button type="submit" variant="primary" loading={save.isPending} disabled={again.isPending}>{copy.save}</Button>
      {skill.can_check && <Button loading={again.isPending} disabled={save.isPending} onClick={() => { setCheck(null); again.mutate() }}>{copy.checkAgain}</Button>}
    </div>
    <ConfirmDialog open={Boolean(removing)} title={copy.removeTitle} message={copy.removeBody.replace('{name}', skill.name)} confirmLabel={copy.remove} cancelLabel={copy.cancel} destructive busy={remove.isPending} onCancel={() => setRemoving(null)} onConfirm={() => removing && remove.mutate(removing)} />
  </form>
  {links.length > 0 && <SkillLinks skill={skill} />}
  </div>
}
