import { useEffect, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Brain, Check, Clock3, Pencil, Plus, Trash2, UserRound } from 'lucide-react'
import { defineTranslations, setLanguage, useLanguage, useTranslations } from '../../i18n'
import { useNotices, useQueryErrorNotice } from '../../notices'
import { Button, ConfirmDialog, EmptyState, Field, Input, StatusBadge, Textarea } from '../../shared/ui'
import { ManagementLoading, ManagementSection, ManagementSheet, OverviewCard, OverviewGrid } from '../management/Management'
import { aboutApi, type FactInput, type ProfileFact, type UserAccount } from './aboutApi'
import { MEMORIES_KEY, memoriesApi, type Note } from './memoriesApi'
import './Activity.css'
import './WhatIKnow.css'

const messages = defineTranslations({
  editProfile: 'Edit profile', profile: 'Your profile', profileDescription: 'How Selu addresses you and handles dates and times.', remembered: 'What I know', rememberedDescription: 'What you told me, and what I noticed on my own while keeping an eye on things for you. You can remove any of it.', told: 'You told me', noticed: 'I noticed', noticedDescription: 'Things I saw in what I watch. I treat them as hints, not as facts, and forget them after a while unless they come up again.', noNoticed: 'Nothing yet', noNoticedBody: 'When I notice something worth keeping, it shows up here with where I saw it.', notesError: 'Couldn’t load my notes.', retry: 'Try again', thatsRight: 'That’s right', confirmed: 'You said that’s right', keptAsTold: 'Kept under “You told me”', forgetOn: 'I’ll forget this on {date} unless it comes up again', edit: 'Edit', editNoteTitle: 'Edit this note', noteSaved: 'Note saved', noteRemoved: 'Note removed', deleteNoteTitle: 'Remove this note?', deleteNoteBody: 'I will stop using it. This cannot be undone.', addFact: 'Add a detail', noFacts: 'Nothing saved yet', noFactsBody: 'Add a preference or detail whenever you want Selu to remember it.', displayName: 'Your name', language: 'Language', timezone: 'Timezone', timezoneHint: 'For example: Europe/Berlin or America/New_York', english: 'English', german: 'German', save: 'Save changes', cancel: 'Cancel', close: 'Close panel', profileSaved: 'Your profile was updated', fact: 'What should Selu remember?', category: 'Group', categoryHint: 'Optional — for example: preferences, family, or work', addTitle: 'Add a detail', editTitle: 'Edit this detail', factSaved: 'Saved to About you', deleteTitle: 'Remove this detail?', deleteBody: 'Selu will stop using this detail. This cannot be undone.', remove: 'Remove', removed: 'Detail removed', required: 'Please enter something for Selu to remember.', loadError: 'About you could not be loaded', saveError: 'Your changes were not saved', personal: 'Personal', updated: 'Updated {date}', accountSince: 'Using Selu since {date}', administrator: 'Administrator', member: 'Member', source: 'Saved by {source}',
}, {
  editProfile: 'Profil bearbeiten', profile: 'Dein Profil', profileDescription: 'Wie Selu dich anspricht und mit Datum und Uhrzeit umgeht.', remembered: 'Was ich weiß', rememberedDescription: 'Was du mir gesagt hast und was mir selbst aufgefallen ist, während ich für dich aufpasse. Du kannst alles davon entfernen.', told: 'Das hast du mir gesagt', noticed: 'Das ist mir aufgefallen', noticedDescription: 'Dinge, die ich bei dem gesehen habe, worauf ich achte. Ich nehme sie als Hinweise, nicht als Tatsachen, und vergesse sie nach einer Weile, wenn sie nicht wieder vorkommen.', noNoticed: 'Noch nichts', noNoticedBody: 'Wenn mir etwas auffällt, das ich mir merken sollte, steht es hier – zusammen damit, wo ich es gesehen habe.', notesError: 'Meine Notizen konnten nicht geladen werden.', retry: 'Erneut versuchen', thatsRight: 'Stimmt', confirmed: 'Von dir bestätigt', keptAsTold: 'Steht jetzt unter „Das hast du mir gesagt“', forgetOn: 'Das vergesse ich am {date}, wenn es nicht wieder vorkommt', edit: 'Bearbeiten', editNoteTitle: 'Diese Notiz bearbeiten', noteSaved: 'Notiz gespeichert', noteRemoved: 'Notiz entfernt', deleteNoteTitle: 'Diese Notiz entfernen?', deleteNoteBody: 'Ich verwende sie danach nicht mehr. Das kann nicht rückgängig gemacht werden.', addFact: 'Detail hinzufügen', noFacts: 'Noch nichts gespeichert', noFactsBody: 'Füge eine Vorliebe oder ein Detail hinzu, das Selu sich merken soll.', displayName: 'Dein Name', language: 'Sprache', timezone: 'Zeitzone', timezoneHint: 'Zum Beispiel: Europe/Berlin oder America/New_York', english: 'Englisch', german: 'Deutsch', save: 'Änderungen speichern', cancel: 'Abbrechen', close: 'Bereich schließen', profileSaved: 'Dein Profil wurde aktualisiert', fact: 'Was soll Selu sich merken?', category: 'Gruppe', categoryHint: 'Optional – zum Beispiel Vorlieben, Familie oder Arbeit', addTitle: 'Detail hinzufügen', editTitle: 'Dieses Detail bearbeiten', factSaved: 'Unter „Über dich“ gespeichert', deleteTitle: 'Dieses Detail entfernen?', deleteBody: 'Selu verwendet dieses Detail danach nicht mehr. Das kann nicht rückgängig gemacht werden.', remove: 'Entfernen', removed: 'Detail entfernt', required: 'Bitte gib ein, was Selu sich merken soll.', loadError: '„Über dich“ konnte nicht geladen werden', saveError: 'Deine Änderungen wurden nicht gespeichert', personal: 'Persönlich', updated: 'Aktualisiert: {date}', accountSince: 'Selu verwendet seit {date}', administrator: 'Administrator', member: 'Mitglied', source: 'Gespeichert von {source}',
})

/** One thing under "You told me": a detail from the profile, or a note. */
export type ToldEntry = { kind: 'fact'; fact: ProfileFact } | { kind: 'note'; note: Note }

/**
 * What the Selu knows, in its two groups. Told: the profile details, then the
 * notes the person wrote, said, or confirmed. Noticed: what the Selu saw on
 * its own. A kind of note this version does not know counts as told, so
 * nothing is offered for confirmation that is not a noticed note.
 */
export function knowledgeGroups(facts: ProfileFact[], notes: Note[]): { told: ToldEntry[]; noticed: Note[] } {
  return {
    told: [...facts.map((fact): ToldEntry => ({ kind: 'fact', fact })), ...notes.filter((note) => note.source !== 'observed').map((note): ToldEntry => ({ kind: 'note', note }))],
    noticed: notes.filter((note) => note.source === 'observed'),
  }
}

type Editing = { kind: 'new' } | { kind: 'fact'; fact: ProfileFact } | { kind: 'note'; note: Note }
type Removing = { kind: 'fact'; id: string } | { kind: 'note'; id: string }

/** "What I know": who the person is to their Selu, what they told it, and what it noticed. */
export function WhatIKnow() {
  const copy = useTranslations(messages)
  const language = useLanguage()
  const notices = useNotices()
  const cache = useQueryClient()
  const profile = useQuery({ queryKey: ['account', 'me'], queryFn: aboutApi.me })
  const facts = useQuery({ queryKey: ['profile-facts'], queryFn: aboutApi.facts })
  const notes = useQuery({ queryKey: MEMORIES_KEY, queryFn: memoriesApi.list })
  useQueryErrorNotice(profile.error ?? facts.error, copy.loadError)
  const [profileOpen, setProfileOpen] = useState(false)
  const [editing, setEditing] = useState<Editing | null>(null)
  const [removing, setRemoving] = useState<Removing | null>(null)

  const refreshFacts = () => cache.invalidateQueries({ queryKey: ['profile-facts'] })
  const refreshNotes = () => cache.invalidateQueries({ queryKey: MEMORIES_KEY })
  const saveProfile = useMutation({
    mutationFn: aboutApi.updateMe,
    onSuccess: (user) => { cache.setQueryData(['account', 'me'], user); setLanguage(user.language === 'de' ? 'de' : 'en'); setProfileOpen(false); notices.success(copy.profileSaved) },
    onError: (error) => notices.error(error, copy.saveError),
  })
  const save = useMutation({
    mutationFn: async ({ current, input }: { current: Editing; input: FactInput }) => {
      if (current.kind === 'new') await aboutApi.createFact(input)
      else if (current.kind === 'fact') await aboutApi.updateFact(current.fact.id, input)
      else await memoriesApi.update(current.note.id, input.fact, current.note.tags)
      return current.kind
    },
    onSuccess: (kind) => { setEditing(null); void (kind === 'note' ? refreshNotes() : refreshFacts()); notices.success(kind === 'note' ? copy.noteSaved : copy.factSaved) },
    onError: (error) => notices.error(error, copy.saveError),
  })
  const remove = useMutation({
    mutationFn: async (target: Removing) => { await (target.kind === 'fact' ? aboutApi.deleteFact(target.id) : memoriesApi.remove(target.id)); return target.kind },
    onSuccess: (kind) => { setRemoving(null); void (kind === 'note' ? refreshNotes() : refreshFacts()); notices.success(kind === 'note' ? copy.noteRemoved : copy.removed) },
    onError: (error) => notices.error(error, copy.saveError),
  })
  const confirm = useMutation({
    mutationFn: (id: string) => memoriesApi.confirm(id),
    onSuccess: () => { void refreshNotes(); notices.success(copy.keptAsTold) },
    onError: (error) => notices.error(error, copy.saveError),
  })

  const groups = knowledgeGroups(facts.data ?? [], notes.data ?? [])
  const notesFailed = notes.isError && !notes.data
  const updated = (value: string) => copy.updated.replace('{date}', formatDate(value, language))

  return <>
    {profile.isPending || facts.isPending ? <ManagementLoading cards={2} /> : <>
      {profile.data && <OverviewGrid>
        <OverviewCard icon={<UserRound />} status={<StatusBadge tone={profile.data.is_admin ? 'info' : 'neutral'}>{profile.data.is_admin ? copy.administrator : copy.member}</StatusBadge>} title={profile.data.display_name} description={`@${profile.data.username}`} meta={copy.accountSince.replace('{date}', formatDate(profile.data.created_at, language))} actions={<Button size="sm" onClick={() => setProfileOpen(true)}>{copy.editProfile}</Button>} />
        <OverviewCard icon={<Clock3 />} title={profile.data.timezone} description={profile.data.language === 'de' ? copy.german : copy.english} meta={copy.profileDescription} />
      </OverviewGrid>}
      <ManagementSection title={copy.remembered} description={copy.rememberedDescription} actions={<Button size="sm" leadingIcon={<Plus />} onClick={() => setEditing({ kind: 'new' })}>{copy.addFact}</Button>}>
        <div className="know-groups">
          <section className="know-group" aria-labelledby="know-told">
            <h3 id="know-told">{copy.told}</h3>
            {groups.told.length > 0
              ? <div className="about-facts">{groups.told.map((entry) => entry.kind === 'fact'
                ? <article className="about-fact" key={`fact:${entry.fact.id}`}>
                  <div><span>{entry.fact.category || copy.personal}</span><p>{entry.fact.fact}</p><small>{updated(entry.fact.updated_at)}</small></div>
                  <div className="about-fact-actions">
                    <Button size="sm" variant="ghost" onClick={() => setEditing(entry)} leadingIcon={<Pencil />}>{copy.edit}</Button>
                    <Button size="sm" variant="ghost" onClick={() => setRemoving({ kind: 'fact', id: entry.fact.id })} leadingIcon={<Trash2 />}>{copy.remove}</Button>
                  </div>
                </article>
                : <article className="about-fact" key={`note:${entry.note.id}`}>
                  <div><p>{entry.note.memory}</p><small>{entry.note.origin_line ? `${entry.note.origin_line}${entry.note.confirmed_at ? ` · ${copy.confirmed}` : ''}` : updated(entry.note.updated_at)}</small></div>
                  <div className="about-fact-actions">
                    <Button size="sm" variant="ghost" onClick={() => setEditing(entry)} leadingIcon={<Pencil />}>{copy.edit}</Button>
                    <Button size="sm" variant="ghost" onClick={() => setRemoving({ kind: 'note', id: entry.note.id })} leadingIcon={<Trash2 />}>{copy.remove}</Button>
                  </div>
                </article>)}</div>
              : <EmptyState icon={<Brain />} title={copy.noFacts} description={copy.noFactsBody} action={<Button variant="primary" leadingIcon={<Plus />} onClick={() => setEditing({ kind: 'new' })}>{copy.addFact}</Button>} />}
          </section>
          <section className="know-group" aria-labelledby="know-noticed" aria-busy={notes.isPending || undefined}>
            <h3 id="know-noticed">{copy.noticed}</h3>
            <p className="know-group-description">{copy.noticedDescription}</p>
            {notesFailed && <p className="activity-note" role="status">
              {copy.notesError} <button type="button" className="activity-retry" onClick={() => void notes.refetch()}>{copy.retry}</button>
            </p>}
            {notes.isSuccess && groups.noticed.length === 0 && <div className="activity-empty"><strong>{copy.noNoticed}</strong><p>{copy.noNoticedBody}</p></div>}
            {groups.noticed.length > 0 && <div className="about-facts">{groups.noticed.map((note) => <article className="about-fact" key={note.id}>
              <div>
                <p>{note.memory}</p>
                {note.origin_line && <small className="know-origin">{note.origin_line}</small>}
                {note.expires_at && <small>{copy.forgetOn.replace('{date}', formatDate(note.expires_at, language))}</small>}
              </div>
              <div className="about-fact-actions">
                <Button size="sm" variant="ghost" loading={confirm.isPending && confirm.variables === note.id} disabled={confirm.isPending} onClick={() => confirm.mutate(note.id)} leadingIcon={<Check />}>{copy.thatsRight}</Button>
                <Button size="sm" variant="ghost" onClick={() => setRemoving({ kind: 'note', id: note.id })} leadingIcon={<Trash2 />}>{copy.remove}</Button>
              </div>
            </article>)}</div>}
          </section>
        </div>
      </ManagementSection>
    </>}
    {profile.data && <ProfileSheet user={profile.data} open={profileOpen} copy={copy} onClose={() => setProfileOpen(false)} onSave={(input) => saveProfile.mutate(input)} busy={saveProfile.isPending} />}
    <FactSheet value={editing} copy={copy} onClose={() => setEditing(null)} onSave={(input) => editing && save.mutate({ current: editing, input })} busy={save.isPending} />
    <ConfirmDialog open={Boolean(removing)} title={removing?.kind === 'note' ? copy.deleteNoteTitle : copy.deleteTitle} message={removing?.kind === 'note' ? copy.deleteNoteBody : copy.deleteBody} confirmLabel={copy.remove} cancelLabel={copy.cancel} destructive busy={remove.isPending} onCancel={() => setRemoving(null)} onConfirm={() => removing && remove.mutate(removing)} />
  </>
}

type Copy = { [K in keyof typeof messages.en]: string }
function ProfileSheet({ user, open, copy, onClose, onSave, busy }: { user: UserAccount; open: boolean; copy: Copy; onClose: () => void; onSave: (input: { display_name: string; language: 'en' | 'de'; timezone: string }) => void; busy: boolean }) {
  const [name, setName] = useState(user.display_name), [locale, setLocale] = useState<'en' | 'de'>(user.language === 'de' ? 'de' : 'en'), [timezone, setTimezone] = useState(user.timezone)
  useEffect(() => { if (open) { setName(user.display_name); setLocale(user.language === 'de' ? 'de' : 'en'); setTimezone(user.timezone) } }, [open, user])
  return <ManagementSheet open={open} title={copy.editProfile} description={copy.profileDescription} closeLabel={copy.close} onClose={onClose} busy={busy} actions={<><Button onClick={onClose} disabled={busy}>{copy.cancel}</Button><Button variant="primary" loading={busy} onClick={() => onSave({ display_name: name.trim(), language: locale, timezone: timezone.trim() })}>{copy.save}</Button></>}><div className="management-form"><Field label={copy.displayName}><Input value={name} onChange={(event) => setName(event.target.value)} maxLength={120} /></Field><Field label={copy.language}><select className="selu-ui-control selu-ui-select" value={locale} onChange={(event) => setLocale(event.target.value as 'en' | 'de')}><option value="en">{copy.english}</option><option value="de">{copy.german}</option></select></Field><Field label={copy.timezone} hint={copy.timezoneHint}><Input value={timezone} onChange={(event) => setTimezone(event.target.value)} maxLength={64} /></Field></div></ManagementSheet>
}

function FactSheet({ value, copy, onClose, onSave, busy }: { value: Editing | null; copy: Copy; onClose: () => void; onSave: (input: FactInput) => void; busy: boolean }) {
  const [fact, setFact] = useState(''), [category, setCategory] = useState(''), [error, setError] = useState('')
  useEffect(() => { if (value) { setFact(value.kind === 'fact' ? value.fact.fact : value.kind === 'note' ? value.note.memory : ''); setCategory(value.kind === 'fact' ? value.fact.category : ''); setError('') } }, [value])
  // A note has no group; only details from the profile do.
  const isNote = value?.kind === 'note'
  const submit = (event: FormEvent) => { event.preventDefault(); if (!fact.trim()) { setError(copy.required); return } onSave({ fact: fact.trim(), category: category.trim() || undefined }) }
  return <ManagementSheet open={Boolean(value)} title={value?.kind === 'new' ? copy.addTitle : isNote ? copy.editNoteTitle : copy.editTitle} closeLabel={copy.close} onClose={onClose} busy={busy} actions={<><Button onClick={onClose} disabled={busy}>{copy.cancel}</Button><Button variant="primary" loading={busy} onClick={() => document.getElementById('about-fact-form')?.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }))}>{copy.save}</Button></>}><form id="about-fact-form" className="management-form" onSubmit={submit}><Field label={copy.fact} error={error}><Textarea rows={5} value={fact} onChange={(event) => { setFact(event.target.value); setError('') }} maxLength={isNote ? 4000 : 2000} /></Field>{!isNote && <Field label={copy.category} hint={copy.categoryHint}><Input value={category} onChange={(event) => setCategory(event.target.value)} maxLength={80} /></Field>}</form></ManagementSheet>
}
function formatDate(value: string, language: string) { const date = new Date(value); return Number.isNaN(date.valueOf()) ? '' : new Intl.DateTimeFormat(language, { dateStyle: 'medium' }).format(date) }
