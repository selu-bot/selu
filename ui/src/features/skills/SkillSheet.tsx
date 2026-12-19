import { useEffect, useRef, useState, type ReactNode } from 'react'
import { createPortal } from 'react-dom'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { AlertTriangle, CloudDownload, PackagePlus, Star, Trash2 } from 'lucide-react'
import { ApiError } from '../../api'
import { useNotices } from '../../notices'
import { Button, ConfirmDialog, EmptyState, Field, Input, SecretField, Select, StatusBadge } from '../../shared/ui'
import { ManagementLoading, ManagementSheet } from '../management/Management'
import { asLine, declaredThings, namedOnce } from '../selu/WhatIWatch'
import { WATCHING_KEY, watchingApi, type WatchGroup } from '../selu/watchingApi'
import { skillsApi, type Asks, type CatalogueSkill, type Credential, type InstalledSkill, type Policy, type SkillPart, type Tool } from './api'
import type { SkillCopy } from './messages'
import { peopleApi } from '../people/api'
import { FOR_EVERYONE, type AudienceChoice } from './audience'
import { AudiencePicker, audienceMessages, WhoHasIt } from './WhoHasIt'
import { useTranslations } from '../../i18n'
import { allCredentials, allTools, credentialKey, declarationProblemKind, missingCredentials, partsToDownload, partsWithAddressList, policyChoices, policyOf, problemsToShow, setupDefaults, setupPayload, shownPolicy, skillProblem, toolKey, updatePhase, watchGroupsOf, type DeclarationProblemKind, type SheetView } from './skills'

export type SkillSheetProps = {
  view: SheetView
  copy: SkillCopy
  /** The running update of the open skill, if there is one. */
  jobId: string | null
  onClose: () => void
  /** Reload the list of skills; resolves once the fresh list is there. */
  onRefresh: () => Promise<unknown>
  onSetup: (skillId: string, update: boolean) => void
  onSetupDone: () => void
  onUpdateStarted: (skillId: string, jobId: string) => void
  onUpdateEnded: () => void
}

/** Failures get the general wording unless they are one of the few worth explaining. */
export function useSkillFailure(copy: SkillCopy) {
  const notices = useNotices()
  return (error: unknown, title: string) => {
    const problem = skillProblem(error)
    if (!problem) { notices.error(error, title); return }
    const body = problem === 'docker' ? copy.problemDocker : problem === 'catalogue' ? copy.problemCatalogue : problem === 'gone' ? copy.problemGone : copy.problemBusy
    notices.notify({ kind: 'error', title, body })
  }
}

/**
 * The one sheet a skill has. What it shows follows the skill: an offer to add
 * it, its set-up steps, the progress of an update, or its page with connect,
 * permissions, updates and remove.
 */
export function SkillSheet({ view, copy, jobId, onClose, onRefresh, onSetup, onSetupDone, onUpdateStarted, onUpdateEnded }: SkillSheetProps) {
  const [footer, setFooter] = useState<HTMLElement | null>(null)
  const [busy, setBusy] = useState(false)
  useEffect(() => { if (view.kind === 'closed') setBusy(false) }, [view.kind])
  if (view.kind === 'closed') return null

  const name = view.kind === 'add' ? view.entry.name : view.skill.name
  const title = view.kind === 'setup' ? copy.setupTitle.replace('{name}', name) : view.kind === 'updating' ? copy.updateTitle.replace('{name}', name) : name
  const description = view.kind === 'add' ? `${copy.by.replace('{author}', view.entry.author)} · ${copy.version.replace('{version}', view.entry.version)}`
    : view.kind === 'setup' ? copy.setupBody
      : view.kind === 'detail' ? (view.skill.is_bundled ? copy.included : copy.version.replace('{version}', view.skill.version || '—'))
        : undefined
  const hasFooter = view.kind === 'add' || view.kind === 'setup'

  return <ManagementSheet
    open
    title={title}
    description={description}
    closeLabel={copy.close}
    onClose={onClose}
    busy={busy}
    actions={hasFooter ? <div className="skill-sheet-footer" ref={setFooter} /> : undefined}
  >
    {view.kind === 'add' && <AddView key={view.entry.id} entry={view.entry} copy={copy} footer={footer} onBusy={setBusy} onClose={onClose} onRefresh={onRefresh} onSetup={onSetup} />}
    {view.kind === 'setup' && <SetupView key={`${view.skill.id}:${view.update}`} skill={view.skill} update={view.update} copy={copy} footer={footer} onBusy={setBusy} onClose={view.skill.setup_complete ? onSetupDone : onClose} onRefresh={onRefresh} onDone={onSetupDone} />}
    {view.kind === 'updating' && jobId && <UpdateView key={jobId} skill={view.skill} jobId={jobId} copy={copy} onBusy={setBusy} onRefresh={onRefresh} onSetup={onSetup} onEnded={onUpdateEnded} />}
    {view.kind === 'detail' && <DetailView key={view.skill.id} skill={view.skill} entry={view.entry} copy={copy} onClose={onClose} onRefresh={onRefresh} onSetup={onSetup} onUpdateStarted={onUpdateStarted} />}
  </ManagementSheet>
}

/**
 * Rows come and go as things are saved. If the control that had the keyboard
 * focus went with one, focus returns to the sheet instead of falling through
 * to the page behind it.
 */
function useKeepFocusInSheet<T extends HTMLElement>() {
  const ref = useRef<T>(null)
  useEffect(() => {
    if (document.activeElement && document.activeElement !== document.body) return
    ref.current?.closest<HTMLElement>('[role="dialog"]')?.focus()
  })
  return ref
}

function Footer({ target, children }: { target: HTMLElement | null; children: ReactNode }) {
  return target ? createPortal(children, target) : null
}

function Section({ title, description, children }: { title: string; description?: string; children: ReactNode }) {
  return <section className="skill-section"><h3>{title}</h3>{description && <p className="management-muted">{description}</p>}{children}</section>
}

/** Why Allow is missing for a tool that asks by itself. */
function asksText(copy: SkillCopy, asks?: Asks | null) {
  return asks === 'always' ? copy.asksAlways : asks === 'per_recipient' ? copy.asksPerRecipient : null
}

function policyText(copy: SkillCopy, policy: string) {
  const value = policyOf(policy)
  return value === 'allow' ? copy.allow : value === 'ask' ? copy.ask : copy.block
}

function PolicySelect({ copy, label, value, asks, disabled, onChange }: { copy: SkillCopy; label: string; value: Policy; /** The tool asks by itself: Allow is not offered. */ asks?: Asks | null; disabled?: boolean; onChange: (policy: Policy) => void }) {
  return <Select aria-label={label} value={shownPolicy(value, asks)} disabled={disabled} onChange={(event) => onChange(policyOf(event.target.value))}>
    {policyChoices(asks).map((policy) => <option key={policy} value={policy}>{policyText(copy, policy)}</option>)}
  </Select>
}

function AddView({ entry, copy, footer, onBusy, onClose, onRefresh, onSetup }: { entry: CatalogueSkill; copy: SkillCopy; footer: HTMLElement | null; onBusy: (busy: boolean) => void; onClose: () => void; onRefresh: () => Promise<unknown>; onSetup: (skillId: string, update: boolean) => void }) {
  const notices = useNotices(), fail = useSkillFailure(copy)
  // Adding always continues with set-up, so the person sees the suggested
  // permissions even when the skill asks for nothing else.
  // Who the new skill is for is asked before it is added; "everyone" is the answer already given.
  const who = useTranslations(audienceMessages)
  const people = useQuery({ queryKey: ['people'], queryFn: peopleApi.list, retry: false })
  const [choice, setChoice] = useState<AudienceChoice>(FOR_EVERYONE)
  const add = useMutation({
    mutationFn: async () => { await skillsApi.add(entry.entry_json, choice.audience, choice.ids); await onRefresh() },
    onSuccess: () => { notices.success(copy.added); onSetup(entry.id, false) },
    onError: (error) => fail(error, copy.addFailed),
  })
  useEffect(() => { onBusy(add.isPending); return () => onBusy(false) }, [add.isPending, onBusy])
  return <div className="skill-sheet">
    <p className="skill-sheet-lead">{entry.description}</p>
    {entry.average_rating ? <p className="management-muted">{copy.ratingBadge.replace('{rating}', entry.average_rating.toFixed(1))}{entry.rating_count ? ` · ${(entry.rating_count === 1 ? copy.ratingCountOne : copy.ratingCountMany).replace('{count}', String(entry.rating_count))}` : ''}</p> : null}
    <p className="management-muted">{copy.addBody}</p>
    <Section title={who.askTitle} description={who.body}>
      <AudiencePicker name={`audience-new-${entry.id}`} choice={choice} people={people.data ?? []} disabled={add.isPending} onChange={setChoice} />
    </Section>
    <Footer target={footer}>
      <Button onClick={onClose} disabled={add.isPending}>{copy.cancel}</Button>
      <Button variant="primary" leadingIcon={<PackagePlus />} loading={add.isPending} onClick={() => add.mutate()}>{copy.add}</Button>
    </Footer>
  </div>
}

function SetupView({ skill, update, copy, footer, onBusy, onClose, onRefresh, onDone }: { skill: InstalledSkill; update: boolean; copy: SkillCopy; footer: HTMLElement | null; onBusy: (busy: boolean) => void; onClose: () => void; onRefresh: () => Promise<unknown>; onDone: () => void }) {
  const notices = useNotices(), fail = useSkillFailure(copy), cache = useQueryClient()
  const setup = useQuery({ queryKey: ['skill-setup', skill.id, update], queryFn: () => skillsApi.setup(skill.id, update), retry: false, gcTime: 0, staleTime: Infinity, refetchOnWindowFocus: false })
  const [values, setValues] = useState<Record<string, string>>({}), [policies, setPolicies] = useState<Record<string, Policy>>({}), [tested, setTested] = useState<Record<string, boolean>>({})
  useEffect(() => {
    if (!setup.data) return
    const defaults = setupDefaults(setup.data)
    setValues(defaults.values); setPolicies(defaults.policies); setTested({})
  }, [setup.data])
  const complete = useMutation({
    mutationFn: async () => {
      await skillsApi.completeSetup(skill.id, setupPayload(setup.data!, values, policies), update)
      await Promise.all([onRefresh(), cache.invalidateQueries({ queryKey: ['skill', skill.id] })])
    },
    onSuccess: () => { notices.success(copy.setupDone); onDone() },
    // The server marks a skill as not set up while it works; show that if it stopped half-way.
    onError: (error) => { fail(error, copy.setupFailed); void onRefresh() },
  })
  const stepValues = () => Object.fromEntries(Object.entries(values).map(([id, value]) => [`step_${id}`, value]))
  const test = useMutation({
    mutationFn: (step: string) => skillsApi.testSetup(skill.id, step, stepValues()),
    onSuccess: (result, step) => setTested((current) => ({ ...current, [step]: result.ok })),
    onError: (_, step) => setTested((current) => ({ ...current, [step]: false })),
  })
  useEffect(() => { onBusy(complete.isPending); return () => onBusy(false) }, [complete.isPending, onBusy])

  const footerButtons = <Footer target={footer}>
    <Button onClick={onClose} disabled={complete.isPending}>{copy.cancel}</Button>
    <Button variant="primary" loading={complete.isPending} disabled={!setup.data} onClick={() => complete.mutate()}>{copy.completeSetup}</Button>
  </Footer>
  if (setup.isPending) return <>{footerButtons}<ManagementLoading cards={2} /></>
  if (setup.isError || !setup.data) return <>{footerButtons}<EmptyState icon={<AlertTriangle />} title={copy.setupLoadError} action={<Button loading={setup.isFetching} onClick={() => void setup.refetch()}>{copy.retry}</Button>} /></>

  return <div className="skill-sheet">
    {footerButtons}
    {setup.data.discovery_warning && <div className="final-callout">{copy.discoveryWarning}</div>}
    {setup.data.steps.length ? <div className="management-form">{setup.data.steps.map((step) => step.kind === 'input'
      ? <Field key={step.id} label={step.label} hint={step.description || undefined}>
        <SecretField value={values[step.id] ?? ''} onChange={(event) => setValues((current) => ({ ...current, [step.id]: event.target.value }))} autoComplete="off" showLabel={copy.show} hideLabel={copy.hide} />
      </Field>
      : <div className="final-list-row" key={step.id}>
        <div className="final-list-copy"><strong>{step.label}</strong>{step.description && <small>{step.description}</small>}</div>
        <div className="final-list-actions">
          <span role="status">{tested[step.id] !== undefined && <StatusBadge tone={tested[step.id] ? 'success' : 'danger'}>{tested[step.id] ? copy.testPassed : copy.testFailed}</StatusBadge>}</span>
          <Button size="sm" loading={test.isPending && test.variables === step.id} onClick={() => test.mutate(step.id)}>{copy.test}</Button>
        </div>
      </div>)}</div> : <p className="management-muted">{copy.setupNothing}</p>}
    {setup.data.permissions.length > 0 && <Section title={copy.permissions} description={copy.permissionsBody}>
      <div className="final-list">{setup.data.permissions.map((permission) => <div className="final-list-row" key={permission.key}>
        <div className="final-list-copy"><strong>{permission.display_name}</strong><small>{permission.description}{permission.description && <br />}{asksText(copy, permission.asks) ?? copy.recommended.replace('{policy}', policyText(copy, permission.recommended))}</small></div>
        <PolicySelect copy={copy} asks={permission.asks} label={copy.permissionFor.replace('{name}', permission.display_name)} value={policies[permission.key] ?? policyOf(permission.recommended)} onChange={(policy) => setPolicies((current) => ({ ...current, [permission.key]: policy }))} />
      </div>)}</div>
    </Section>}
  </div>
}

function UpdateView({ skill, jobId, copy, onBusy, onRefresh, onSetup, onEnded }: { skill: InstalledSkill; jobId: string; copy: SkillCopy; onBusy: (busy: boolean) => void; onRefresh: () => Promise<unknown>; onSetup: (skillId: string, update: boolean) => void; onEnded: () => void }) {
  const notices = useNotices(), cache = useQueryClient()
  const job = useQuery({ queryKey: ['skill-update', jobId], queryFn: () => skillsApi.updateStatus(jobId), retry: 2, refetchInterval: (query) => query.state.data?.done || query.state.status === 'error' ? false : 1_000 })
  // Losing sight of the job (for example after a restart) ends the wait; it does not mean the update failed.
  const phase = job.isError ? 'failed' : updatePhase(job.data)
  const waiting = phase === 'preparing' || phase === 'downloading' || phase === 'finishing'
  useEffect(() => { onBusy(waiting); return () => onBusy(false) }, [waiting, onBusy])
  useEffect(() => {
    if (phase !== 'done') return
    let live = true
    void Promise.all([onRefresh(), cache.invalidateQueries({ queryKey: ['skill', skill.id] })]).finally(() => {
      if (!live) return
      notices.success(copy.updated)
      onEnded()
    })
    return () => { live = false }
    // Runs once, when the job reaches "done"; the callbacks need not retrigger it.
  }, [phase])
  const text = phase === 'preparing' ? copy.updatePreparing : phase === 'downloading' ? copy.updateDownloading : phase === 'finishing' ? copy.updateFinishing : phase === 'failed' ? copy.updateFailed : phase === 'needs-setup' ? copy.updateNeedsSetup : copy.updated
  const progress = phase === 'failed' ? 0 : job.data?.progress ?? 5
  return <div className="skill-sheet">
    <div className="final-progress" role="progressbar" aria-label={copy.updateTitle.replace('{name}', skill.name)} aria-valuemin={0} aria-valuemax={100} aria-valuenow={progress}><span style={{ width: `${progress}%` }} /></div>
    <p className="skill-sheet-lead" role="status">{text}</p>
    {phase === 'failed' && <><p className="management-muted">{copy.updateFailedBody}</p><div className="final-actions"><Button onClick={() => { void onRefresh(); onEnded() }}>{copy.back}</Button></div></>}
    {phase === 'needs-setup' && <div className="final-actions"><Button variant="primary" onClick={() => { void onRefresh(); onSetup(skill.id, true); onEnded() }}>{copy.finishSetup}</Button></div>}
  </div>
}

function DetailView({ skill, entry, copy, onClose, onRefresh, onSetup, onUpdateStarted }: { skill: InstalledSkill; entry: CatalogueSkill | null; copy: SkillCopy; onClose: () => void; onRefresh: () => Promise<unknown>; onSetup: (skillId: string, update: boolean) => void; onUpdateStarted: (skillId: string, jobId: string) => void }) {
  const notices = useNotices(), fail = useSkillFailure(copy), cache = useQueryClient()
  const detail = useQuery({ queryKey: ['skill', skill.id], queryFn: () => skillsApi.detail(skill.id), retry: false })
  // What this skill can watch is part of the generated "What I watch" list; a skill that declares nothing is not in it.
  const watching = useQuery({ queryKey: WATCHING_KEY, queryFn: watchingApi.list })
  const reload = () => cache.invalidateQueries({ queryKey: ['skill', skill.id] })
  const [removing, setRemoving] = useState(false)
  const root = useKeepFocusInSheet<HTMLDivElement>()
  const update = useMutation({ mutationFn: () => skillsApi.startUpdate(entry!.entry_json), onSuccess: (job) => onUpdateStarted(skill.id, job.job_id), onError: (error) => fail(error, copy.updateFailed) })
  const autoUpdate = useMutation({ mutationFn: async (enabled: boolean) => { await skillsApi.setAutoUpdate(skill.id, enabled); await Promise.all([reload(), onRefresh()]) }, onSuccess: () => notices.success(copy.saved), onError: (error) => fail(error, copy.saveFailed) })
  const remove = useMutation({ mutationFn: async () => { await skillsApi.remove(skill.id); await onRefresh() }, onSuccess: () => { setRemoving(false); notices.success(copy.removed); onClose() }, onError: (error) => { setRemoving(false); fail(error, copy.removeFailed) } })

  if (detail.isPending) return <ManagementLoading cards={2} />
  if (detail.isError || !detail.data) return <EmptyState icon={<AlertTriangle />} title={copy.loadError} description={skillProblem(detail.error) === 'gone' ? copy.problemGone : undefined} action={<Button loading={detail.isFetching} onClick={() => void detail.refetch()}>{copy.retry}</Button>} />

  const data = detail.data
  const missing = missingCredentials(data), downloads = partsToDownload(data), network = partsWithAddressList(data)
  return <div className="skill-sheet" ref={root}>
    {downloads.map((part) => <DownloadCallout key={part.id} skillId={skill.id} part={part} copy={copy} onDone={reload} />)}
    {missing.length > 0 && <div className="final-callout" role="status">{copy.missing.replace('{name}', data.name)}</div>}
    {skill.update_available && entry && <div className="final-callout skill-update-callout">
      <span>{copy.updateWaiting.replace('{version}', entry.version)}</span>
      <Button size="sm" variant="primary" leadingIcon={<CloudDownload />} loading={update.isPending} onClick={() => update.mutate()}>{copy.update}</Button>
    </div>}

    <Section title={copy.connect} description={copy.connectBody}>
      <Credentials skillId={skill.id} credentials={allCredentials(data)} copy={copy} onChanged={reload} />
      <div className="final-actions"><Button size="sm" variant="ghost" onClick={() => onSetup(skill.id, false)}>{copy.setupAgain}</Button></div>
    </Section>

    <Section title={copy.permissions} description={copy.permissionsBody}>
      <Permissions skillId={skill.id} tools={allTools(data)} copy={copy} onChanged={reload} />
    </Section>

    <CanWatch groups={watchGroupsOf(data, watching.data?.watching)} copy={copy} />

    {!data.is_bundled && <WhoHasIt skillId={skill.id} />}

    {!data.is_bundled && <Section title={copy.updates}>
      <SwitchRow title={copy.autoUpdate} description={copy.autoUpdateBody} checked={data.auto_update} onChange={(next) => { if (!autoUpdate.isPending) autoUpdate.mutate(next) }} />
    </Section>}

    {network.length > 0 && <details className="skill-advanced">
      <summary>{copy.advanced}</summary>
      <div><p className="management-muted">{copy.advancedBody}</p>{network.map((part) => <Addresses key={part.id} skillId={skill.id} part={part} copy={copy} onChanged={reload} />)}</div>
    </details>}

    {entry && <Rating skillId={skill.id} copy={copy} />}

    <Section title={copy.removeSkill} description={data.is_bundled ? copy.removeIncluded : copy.removeBody}>
      {!data.is_bundled && <div className="final-actions"><Button variant="danger" leadingIcon={<Trash2 />} onClick={() => setRemoving(true)}>{copy.removeSkill}</Button></div>}
    </Section>
    <ConfirmDialog open={removing} title={copy.removeTitle.replace('{name}', data.name)} message={copy.removeBody} confirmLabel={copy.removeSkill} cancelLabel={copy.cancel} destructive busy={remove.isPending} onCancel={() => setRemoving(false)} onConfirm={() => remove.mutate()} />
  </div>
}

function DownloadCallout({ skillId, part, copy, onDone }: { skillId: string; part: SkillPart; copy: SkillCopy; onDone: () => Promise<unknown> }) {
  const notices = useNotices(), fail = useSkillFailure(copy)
  const download = useMutation({ mutationFn: async () => { await skillsApi.download(skillId, part.id); await onDone() }, onSuccess: () => notices.success(copy.downloaded), onError: (error) => fail(error, copy.downloadFailed) })
  return <div className="final-callout skill-update-callout"><span>{copy.downloadNeeded}</span><Button size="sm" variant="primary" leadingIcon={<CloudDownload />} loading={download.isPending} onClick={() => download.mutate()}>{copy.download}</Button></div>
}

function Credentials({ skillId, credentials, copy, onChanged }: { skillId: string; credentials: Credential[]; copy: SkillCopy; onChanged: () => Promise<unknown> }) {
  const notices = useNotices(), fail = useSkillFailure(copy)
  const [editing, setEditing] = useState<string | null>(null), [value, setValue] = useState('')
  const list = useKeepFocusInSheet<HTMLDivElement>(), lastEdited = useRef<string | null>(null)
  // Closing the small editor hands the keyboard back to the row it belongs to.
  useEffect(() => {
    if (editing) { lastEdited.current = editing; return }
    if (!lastEdited.current) return
    const row = Array.from(list.current?.querySelectorAll<HTMLElement>('[data-credential]') ?? []).find((item) => item.dataset.credential === lastEdited.current)
    lastEdited.current = null
    row?.querySelector<HTMLElement>('button:not(:disabled)')?.focus()
  }, [editing, list])
  const save = useMutation({ mutationFn: async (credential: Credential) => { await skillsApi.setCredential(skillId, credential, value); await onChanged() }, onSuccess: () => { setEditing(null); setValue(''); notices.success(copy.secretSaved) }, onError: (error) => fail(error, copy.saveFailed) })
  const remove = useMutation({ mutationFn: async (credential: Credential) => { await skillsApi.removeCredential(skillId, credential); await onChanged() }, onSuccess: () => notices.success(copy.secretRemoved), onError: (error) => fail(error, copy.saveFailed) })
  if (!credentials.length) return <p className="management-muted">{copy.noCredentials}</p>
  return <div className="final-list" ref={list}>{credentials.map((credential) => {
    const key = credentialKey(credential), label = credential.description || credential.name
    return <div className="skill-credential" key={key} data-credential={key}>
      <div className="final-list-row">
        <div className="final-list-copy"><strong>{label}</strong><small>{credential.scope === 'system' ? copy.forEveryone : copy.forYou}</small></div>
        <div className="final-list-actions">
          <StatusBadge tone={credential.is_set ? 'success' : credential.required ? 'warning' : 'neutral'}>{credential.is_set ? copy.secretSet : credential.required ? copy.secretMissing : copy.secretOptional}</StatusBadge>
          {editing !== key && <Button size="sm" aria-label={`${credential.is_set ? copy.replace : copy.enter}: ${label}`} onClick={() => { setEditing(key); setValue('') }}>{credential.is_set ? copy.replace : copy.enter}</Button>}
          {credential.is_set && editing !== key && <Button size="sm" variant="ghost" aria-label={`${copy.remove}: ${label}`} loading={remove.isPending && remove.variables !== undefined && credentialKey(remove.variables) === key} onClick={() => remove.mutate(credential)}>{copy.remove}</Button>}
        </div>
      </div>
      {editing === key && <form className="skill-credential-editor" onSubmit={(event) => { event.preventDefault(); if (value) save.mutate(credential) }}>
        <Field label={copy.secretValue.replace('{name}', label)}>
          <SecretField autoFocus value={value} onChange={(event) => setValue(event.target.value)} autoComplete="off" showLabel={copy.show} hideLabel={copy.hide} />
        </Field>
        <div className="final-actions"><Button size="sm" variant="primary" type="submit" loading={save.isPending} disabled={!value}>{copy.save}</Button><Button size="sm" disabled={save.isPending} onClick={() => setEditing(null)}>{copy.cancel}</Button></div>
      </form>}
    </div>
  })}</div>
}

function Permissions({ skillId, tools, copy, onChanged }: { skillId: string; tools: Tool[]; copy: SkillCopy; onChanged: () => Promise<unknown> }) {
  const notices = useNotices(), fail = useSkillFailure(copy)
  const change = useMutation({ mutationFn: async ({ tool, policy }: { tool: Tool; policy: Policy }) => { await skillsApi.setPermission(skillId, tool, policy); await onChanged() }, onSuccess: () => notices.success(copy.permissionSaved), onError: (error) => fail(error, copy.saveFailed) })
  const reset = useMutation({ mutationFn: async (tool: Tool) => { await skillsApi.resetPermission(skillId, tool); await onChanged() }, onSuccess: () => notices.success(copy.permissionSaved), onError: (error) => fail(error, copy.saveFailed) })
  if (!tools.length) return <p className="management-muted">{copy.noTools}</p>
  return <div className="final-list">{tools.map((tool) => <div className="final-list-row" key={toolKey(tool)}>
    <div className="final-list-copy">
      <strong>{tool.display_name}</strong>
      <small>{tool.description}{tool.description && <br />}{tool.has_override ? copy.yourChoice : copy.usualChoice.replace('{policy}', policyText(copy, tool.global_default))}</small>
      {asksText(copy, tool.asks) && <small>{asksText(copy, tool.asks)}</small>}
    </div>
    <div className="final-list-actions">
      <PolicySelect copy={copy} asks={tool.asks} label={copy.permissionFor.replace('{name}', tool.display_name)} value={policyOf(tool.policy)} onChange={(policy) => change.mutate({ tool, policy })} />
      {tool.has_override && <Button size="sm" variant="ghost" loading={reset.isPending && reset.variables !== undefined && toolKey(reset.variables) === toolKey(tool)} onClick={() => reset.mutate(tool)}>{copy.useUsual}</Button>}
    </div>
  </div>)}</div>
}

function Addresses({ skillId, part, copy, onChanged }: { skillId: string; part: SkillPart; copy: SkillCopy; onChanged: () => Promise<unknown> }) {
  const notices = useNotices(), fail = useSkillFailure(copy)
  const [host, setHost] = useState(''), [invalid, setInvalid] = useState(false)
  const access = useMutation({ mutationFn: async (allowed: boolean) => { await skillsApi.setNetworkAccess(skillId, part.id, allowed); await onChanged() }, onSuccess: () => notices.success(copy.saved), onError: (error) => fail(error, copy.saveFailed) })
  const add = useMutation({
    mutationFn: async () => { await skillsApi.allowHost(skillId, part.id, host.trim()); await onChanged() },
    onSuccess: () => { setHost(''); notices.success(copy.saved) },
    onError: (error) => { if (error instanceof ApiError && error.code === 'invalid_request') setInvalid(true); else fail(error, copy.saveFailed) },
  })
  const remove = useMutation({ mutationFn: async (value: string) => { await skillsApi.removeHost(skillId, part.id, value); await onChanged() }, onSuccess: () => notices.success(copy.saved), onError: (error) => fail(error, copy.saveFailed) })
  return <div className="skill-addresses">
    <SwitchRow title={copy.internetOn} description={copy.internetOnBody} checked={part.network_access_policy !== 'deny'} onChange={(next) => { if (!access.isPending) access.mutate(next) }} />
    {part.host_policies.length > 0 && <div className="final-list">{part.host_policies.map((rule) => <div className="final-list-row" key={rule.host}>
      <div className="final-list-copy"><strong>{rule.host}</strong><small>{rule.source === 'custom' ? copy.addressYours : copy.addressBuiltIn}</small></div>
      <div className="final-list-actions">
        <StatusBadge tone={rule.policy === 'allow' ? 'success' : 'danger'}>{rule.policy === 'allow' ? copy.addressAllowed : copy.addressBlocked}</StatusBadge>
        {rule.removable && <Button size="sm" variant="ghost" aria-label={`${copy.remove}: ${rule.host}`} loading={remove.isPending && remove.variables === rule.host} onClick={() => remove.mutate(rule.host)}>{copy.remove}</Button>}
      </div>
    </div>)}</div>}
    <form className="final-inline-fields" onSubmit={(event) => { event.preventDefault(); if (host.trim()) add.mutate() }}>
      <Field label={copy.address} error={invalid ? copy.addressInvalid : undefined}><Input value={host} onChange={(event) => { setHost(event.target.value); setInvalid(false) }} placeholder="example.com" autoComplete="off" autoCapitalize="none" spellCheck={false} /></Field>
      <Button type="submit" loading={add.isPending} disabled={!host.trim()}>{copy.addressAdd}</Button>
    </form>
  </div>
}

function Rating({ skillId, copy }: { skillId: string; copy: SkillCopy }) {
  const notices = useNotices(), fail = useSkillFailure(copy)
  const [given, setGiven] = useState(0)
  const rate = useMutation({ mutationFn: (rating: number) => skillsApi.rate(skillId, rating), onSuccess: (_, rating) => { setGiven(rating); notices.success(copy.ratingSaved) }, onError: (error) => fail(error, copy.ratingFailed) })
  return <Section title={copy.rating} description={copy.ratingBody}>
    <div className="skill-rating" role="group" aria-label={copy.rating}>{[1, 2, 3, 4, 5].map((value) => <button
      key={value}
      type="button"
      className={value <= given ? 'is-given' : undefined}
      aria-label={copy.stars.replace('{count}', String(value))}
      aria-pressed={value === given}
      disabled={rate.isPending}
      onClick={() => rate.mutate(value)}
    ><Star aria-hidden="true" /></button>)}</div>
  </Section>
}

const PROBLEM_COPY: Record<DeclarationProblemKind, keyof SkillCopy> = {
  tool: 'watchProblemTool', notReadOnly: 'watchProblemNotReadOnly', label: 'watchProblemLabel', path: 'watchProblemPath', concept: 'watchProblemConcept',
  kind: 'watchProblemKind', name: 'watchProblemName', value: 'watchProblemValue', format: 'watchProblemFormat', other: 'watchProblemOther',
}

/**
 * What the skill can watch, and what in its own description of that could not
 * be used. Rendered from what the server lists; a skill that offers nothing to
 * watch has no such section.
 */
function CanWatch({ groups, copy }: { groups: WatchGroup[]; copy: SkillCopy }) {
  if (groups.length === 0) return null
  const items = groups.flatMap((group) => group.items)
  const needsNewer = groups.some((group) => group.provider.needs_newer_selu)
  const unreadable = !needsNewer && items.length === 0 && groups.every((group) => group.provider.status === 'ignored')
  const problems = groups.flatMap((group) => group.provider.needs_newer_selu ? [] : problemsToShow(group.provider.problems))
  // A skill with several parts may name the same thing in more than one of them.
  const declared = namedOnce(groups.flatMap((group) => declaredThings(group)))
  return <Section title={copy.canWatch} description={copy.canWatchBody}>
    {needsNewer && <div className="final-callout" role="status"><strong>{copy.watchNeedsNewer}</strong><br />{copy.watchNeedsNewerBody}</div>}
    {unreadable && <div className="final-callout" role="status">{copy.watchUnreadable}</div>}
    {items.length > 0 && <div className="final-list">{items.map((item) => <div className="final-list-row" key={item.id}>
      <div className="final-list-copy"><strong>{item.name}</strong><small>{asLine(item.how_often)}{item.problem && <><br />{item.problem.message}</>}</small></div>
    </div>)}</div>}
    {items.length === 0 && !needsNewer && !unreadable && (declared.length > 0
      ? <><p className="management-muted">{copy.watchNotSetUp}</p><div className="final-list">{declared.map((thing) => <div className="final-list-row" key={thing.id}><div className="final-list-copy"><strong>{thing.name}</strong></div></div>)}</div></>
      : <p className="management-muted">{copy.watchNothingYet}</p>)}
    {items.length > 0 && <div className="final-actions"><Link to="/app/your-selu" className="text-link">{copy.watchOpen}</Link></div>}
    {problems.length > 0 && <div className="skill-left-out">
      {/* When nothing at all could be used, the sentence above already says so; only the reasons follow. */}
      {!unreadable && <><h4>{copy.watchLeftOut}</h4><p className="management-muted">{copy.watchLeftOutBody}</p></>}
      <ul>{problems.map((problem, index) => <li key={`${problem.at}:${problem.code}:${index}`}>
        <span>{problem.message?.trim() || copy[PROBLEM_COPY[declarationProblemKind(problem.code)]]}</span>
        {problem.at && <small>{copy.watchProblemWhere.split('{where}')[0]}<code>{problem.at}</code>{copy.watchProblemWhere.split('{where}')[1]}</small>}
      </li>)}</ul>
    </div>}
  </Section>
}

function SwitchRow({ title, description, checked, disabled = false, onChange }: { title: string; description: string; checked: boolean; disabled?: boolean; onChange: (checked: boolean) => void }) {
  return <div className="final-switch-row"><span><strong>{title}</strong><small>{description}</small></span><button type="button" role="switch" className="final-switch" aria-checked={checked} aria-label={title} disabled={disabled} onClick={() => onChange(!checked)} /></div>
}
