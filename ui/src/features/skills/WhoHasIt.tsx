import { useEffect, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { defineTranslations, useTranslations } from '../../i18n'
import { useNotices } from '../../notices'
import { Button } from '../../shared/ui'
import { MY_SKILLS_KEY } from '../selu/mySkillsApi'
import { WATCHING_KEY } from '../selu/watchingApi'
import { skillsApi, type AudienceKind, type InstalledSkill } from './api'
import { audienceLine, choiceOf, FOR_EVERYONE, losing, sameChoice, withAudience, withPerson, type AudienceChoice } from './audience'

export const audienceMessages = defineTranslations({
  title: 'Who has this skill',
  body: 'A skill is for everyone on this Selu, or only for the people you choose. You are not included automatically: tick yourself if you want it too.',
  askTitle: 'Who is it for?',
  everyone: 'Everyone',
  everyoneHint: 'Also everyone who joins later.',
  chosen: 'Only chosen people',
  chosenHint: 'Someone who joins later gets it once you add them here.',
  people: 'People who have this skill',
  nobody: 'Nobody has this skill right now.',
  keeps: 'Taking a skill from someone deletes nothing. What they entered for it stays stored, unused, and it is all back when you give them the skill again. Until then their Selu stops what it watched through it and closes open questions about it, and tells them so.',
  losing: 'Will no longer have it: {names}',
  save: 'Save',
  saved: 'Saved who has this skill',
  saveFailed: 'That was not saved',
  loadFailed: 'Who has this skill could not be loaded.',
  retry: 'Try again',
  always: 'This is part of every Selu and always there for everyone.',
  cardEveryone: 'For everyone',
  cardNobody: 'For nobody yet',
  cardOne: 'For 1 person',
  cardMany: 'For {count} people',
  personTitle: 'Skills',
  personBody: 'What {name} has. A change here applies right away.',
  personNone: 'No skills have been added to this Selu yet.',
  personHas: '{name} has {skill}',
  personSaved: 'Saved',
}, {
  title: 'Wer diesen Skill hat',
  body: 'Ein Skill ist für alle auf diesem Selu da oder nur für die Personen, die du auswählst. Du selbst bist nicht automatisch dabei: Wähle dich mit aus, wenn du ihn auch haben möchtest.',
  askTitle: 'Für wen ist er?',
  everyone: 'Alle',
  everyoneHint: 'Auch alle, die später dazukommen.',
  chosen: 'Nur ausgewählte Personen',
  chosenHint: 'Wer später dazukommt, bekommt ihn, sobald du die Person hier hinzufügst.',
  people: 'Personen, die diesen Skill haben',
  nobody: 'Gerade hat niemand diesen Skill.',
  keeps: 'Wenn du jemandem einen Skill nimmst, wird nichts gelöscht. Was die Person dafür eingetragen hat, bleibt ungenutzt gespeichert und ist wieder da, sobald du ihr den Skill zurückgibst. Bis dahin achtet ihr Selu darüber auf nichts mehr, schließt offene Fragen dazu und sagt ihr das.',
  losing: 'Hat ihn danach nicht mehr: {names}',
  save: 'Speichern',
  saved: 'Gespeichert, wer diesen Skill hat',
  saveFailed: 'Das wurde nicht gespeichert',
  loadFailed: 'Wer diesen Skill hat, konnte nicht geladen werden.',
  retry: 'Erneut versuchen',
  always: 'Das gehört zu jedem Selu und ist immer für alle da.',
  cardEveryone: 'Für alle',
  cardNobody: 'Noch für niemanden',
  cardOne: 'Für 1 Person',
  cardMany: 'Für {count} Personen',
  personTitle: 'Skills',
  personBody: 'Was {name} hat. Eine Änderung hier gilt sofort.',
  personNone: 'Zu diesem Selu wurden noch keine Skills hinzugefügt.',
  personHas: '{name} hat {skill}',
  personSaved: 'Gespeichert',
})
type Copy = { [K in keyof typeof audienceMessages.en]: string }

/** "For everyone" or "For 3 people", as a skill's card says it. */
export function useAudienceLine() {
  const copy = useTranslations(audienceMessages)
  return (skill: Pick<InstalledSkill, 'audience' | 'people_count'>) => {
    const line = audienceLine(skill)
    return line.kind === 'everyone' ? copy.cardEveryone : line.kind === 'nobody' ? copy.cardNobody : line.kind === 'one' ? copy.cardOne : copy.cardMany.replace('{count}', String(line.count))
  }
}

/** The choice itself: everyone, or the people ticked below. */
export function AudiencePicker({ name, choice, people, disabled, onChange }: { name: string; choice: AudienceChoice; people: { id: string; display_name: string }[]; disabled?: boolean; onChange: (choice: AudienceChoice) => void }) {
  const copy = useTranslations(audienceMessages)
  const everyone = people.map((person) => person.id)
  const option = (value: AudienceKind, title: string, hint: string) => <label className="management-choice">
    <input type="radio" name={name} checked={choice.audience === value} disabled={disabled} onChange={() => onChange(withAudience(choice, value, everyone))} />
    <span>{title}<small>{hint}</small></span>
  </label>
  return <div className="management-choice-list">
    {option('everyone', copy.everyone, copy.everyoneHint)}
    {option('chosen', copy.chosen, copy.chosenHint)}
    {choice.audience === 'chosen' && <fieldset className="skill-people" disabled={disabled}>
      <legend>{copy.people}</legend>
      {people.map((person) => <label key={person.id}>
        <input type="checkbox" checked={choice.ids.includes(person.id)} onChange={(event) => onChange(withPerson(choice, person.id, event.target.checked))} />
        <span>{person.display_name}</span>
      </label>)}
      {choice.ids.length === 0 && <p className="management-muted" role="status">{copy.nobody}</p>}
    </fieldset>}
  </div>
}

function refreshWhatPeopleSee(cache: ReturnType<typeof useQueryClient>, skillId: string) {
  return Promise.all([
    cache.invalidateQueries({ queryKey: ['skill-audience', skillId] }),
    cache.invalidateQueries({ queryKey: ['person-skills'] }),
    cache.invalidateQueries({ queryKey: ['skills'] }),
    // The admin's own Selu changes with it when they are among the people.
    cache.invalidateQueries({ queryKey: MY_SKILLS_KEY }),
    cache.invalidateQueries({ queryKey: WATCHING_KEY }),
  ])
}

/** On a skill's sheet: who has it, and the admin's way to change that. */
export function WhoHasIt({ skillId }: { skillId: string }) {
  const copy = useTranslations(audienceMessages), notices = useNotices(), cache = useQueryClient()
  const current = useQuery({ queryKey: ['skill-audience', skillId], queryFn: () => skillsApi.audience(skillId), retry: false })
  const [choice, setChoice] = useState<AudienceChoice>(FOR_EVERYONE)
  useEffect(() => { if (current.data) setChoice(choiceOf(current.data)) }, [current.data])
  const save = useMutation({
    mutationFn: async () => { await skillsApi.setAudience(skillId, choice.audience, choice.ids); await refreshWhatPeopleSee(cache, skillId) },
    onSuccess: () => notices.success(copy.saved),
    onError: (error) => notices.error(error, copy.saveFailed),
  })
  return <section className="skill-section">
    <h3>{copy.title}</h3>
    {current.isPending ? null : current.isError || !current.data ? <><p className="management-muted">{copy.loadFailed}</p><div className="final-actions"><Button size="sm" loading={current.isFetching} onClick={() => void current.refetch()}>{copy.retry}</Button></div></>
      : !current.data.can_restrict ? <p className="management-muted">{copy.always}</p>
        : <Chooser copy={copy} skillId={skillId} current={current.data} choice={choice} busy={save.isPending} onChange={setChoice} onSave={() => save.mutate()} />}
  </section>
}

function Chooser({ copy, skillId, current, choice, busy, onChange, onSave }: { copy: Copy; skillId: string; current: Awaited<ReturnType<typeof skillsApi.audience>>; choice: AudienceChoice; busy: boolean; onChange: (choice: AudienceChoice) => void; onSave: () => void }) {
  const gone = losing(current, choice), changed = !sameChoice(choiceOf(current), choice)
  return <>
    <p className="management-muted">{copy.body}</p>
    <AudiencePicker name={`audience-${skillId}`} choice={choice} people={current.people} disabled={busy} onChange={onChange} />
    <p className="management-muted">{copy.keeps}</p>
    {gone.length > 0 && <div className="final-callout" role="status">{copy.losing.replace('{names}', gone.join(', '))}</div>}
    <div className="final-actions"><Button size="sm" variant="primary" loading={busy} disabled={!changed} onClick={onSave}>{copy.save}</Button></div>
  </>
}

/** On a person's sheet: the skills on this Selu, and which of them this person has. */
export function PersonSkills({ personId, name }: { personId: string; name: string }) {
  const copy = useTranslations(audienceMessages), notices = useNotices(), cache = useQueryClient()
  const key = ['person-skills', personId]
  const skills = useQuery({ queryKey: key, queryFn: () => skillsApi.personSkills(personId), retry: false })
  const change = useMutation({
    mutationFn: async ({ skillId, has }: { skillId: string; has: boolean }) => {
      const next = await skillsApi.setPersonSkill(personId, skillId, has)
      cache.setQueryData(key, next)
      await refreshWhatPeopleSee(cache, skillId)
    },
    onSuccess: () => notices.success(copy.personSaved),
    onError: (error) => notices.error(error, copy.saveFailed),
  })
  return <section className="skill-section person-skills">
    <h3>{copy.personTitle}</h3>
    {skills.isPending ? null : skills.isError || !skills.data ? <><p className="management-muted">{copy.loadFailed}</p><div className="final-actions"><Button size="sm" loading={skills.isFetching} onClick={() => void skills.refetch()}>{copy.retry}</Button></div></>
      : skills.data.skills.length === 0 ? <p className="management-muted">{copy.personNone}</p>
        : <>
          <p className="management-muted">{copy.personBody.replace('{name}', name)}</p>
          <fieldset className="skill-people" aria-label={copy.personTitle} disabled={change.isPending}>
            {skills.data.skills.map((skill) => <label key={skill.id}>
              <input type="checkbox" checked={skill.has} aria-label={copy.personHas.replace('{name}', name).replace('{skill}', skill.name)} onChange={(event) => change.mutate({ skillId: skill.id, has: event.target.checked })} />
              <span>{skill.name}</span>
            </label>)}
          </fieldset>
          <p className="management-muted">{copy.keeps}</p>
        </>}
  </section>
}
