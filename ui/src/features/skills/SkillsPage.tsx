import { useCallback, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { AlertTriangle, Puzzle, RefreshCw, ShieldCheck, Sparkles } from 'lucide-react'
import { ApiError } from '../../api'
import { useTranslations } from '../../i18n'
import { useNotices, useQueryErrorNotice } from '../../notices'
import { Button, EmptyState, PageHeader, StatusBadge } from '../../shared/ui'
import { ManagementLoading, ManagementSection, OverviewCard, OverviewGrid } from '../management/Management'
import '../management/final-management.css'
import { AppPageShell } from '../shell/AppPageShell'
import { SystemBackLink } from '../system/SystemBackLink'
import { skillsApi } from './api'
import { skillMessages } from './messages'
import { SkillSheet, useSkillFailure } from './SkillSheet'
import { useAudienceLine } from './WhoHasIt'
import { sheetView, skillState, skillsToAdd } from './skills'
import './SkillsPage.css'

export function SkillsPage() {
  const copy = useTranslations(skillMessages), notices = useNotices(), fail = useSkillFailure(copy), cache = useQueryClient()
  const snapshot = useQuery({ queryKey: ['skills'], queryFn: skillsApi.list, retry: false })
  const forbidden = snapshot.error instanceof ApiError && snapshot.error.status === 403
  useQueryErrorNotice(forbidden ? null : snapshot.error, copy.loadError)
  const [openId, setOpenId] = useState<string | null>(null)
  const [setup, setSetup] = useState<{ id: string; update: boolean } | null>(null)
  const [job, setJob] = useState<{ id: string; jobId: string } | null>(null)
  const refresh = useCallback(() => cache.invalidateQueries({ queryKey: ['skills'] }), [cache])
  const check = useMutation({ mutationFn: async () => { await skillsApi.checkUpdates(); await refresh() }, onSuccess: () => notices.success(copy.checked), onError: (error) => fail(error, copy.checkFailed) })
  const close = useCallback(() => { setOpenId(null); setSetup(null) }, [])
  const view = sheetView(snapshot.data, openId, setup, job?.id ?? null)
  const toAdd = snapshot.data ? skillsToAdd(snapshot.data) : []
  const whoHas = useAudienceLine()

  return <AppPageShell active="system" width="wide">
    <SystemBackLink />
    <PageHeader eyebrow={copy.eyebrow} title={copy.title} description={copy.description} actions={snapshot.data && <Button leadingIcon={<RefreshCw />} loading={check.isPending} onClick={() => check.mutate()}>{copy.checkUpdates}</Button>} />
    {snapshot.isPending ? <ManagementLoading /> : forbidden ? <EmptyState icon={<ShieldCheck />} title={copy.forbidden} description={copy.forbiddenBody} /> : snapshot.isError || !snapshot.data ? <EmptyState icon={<AlertTriangle />} title={copy.loadError} action={<Button onClick={() => void snapshot.refetch()}>{copy.retry}</Button>} /> : <div className="final-stack skills-page">
      <ManagementSection title={copy.yours}>
        {snapshot.data.installed.length ? <OverviewGrid>{snapshot.data.installed.map((skill) => {
          const state = skillState(skill)
          return <OverviewCard
            key={skill.id}
            icon={<Puzzle />}
            status={<StatusBadge tone={state === 'ready' ? 'success' : state === 'update' ? 'info' : 'warning'}>{state === 'setup' ? copy.setupNeeded : state === 'update' ? copy.updateReady : copy.ready}</StatusBadge>}
            title={skill.name}
            description={skill.is_bundled ? copy.included : copy.version.replace('{version}', skill.version || '—')}
            meta={skill.is_bundled ? undefined : whoHas(skill)}
            actions={<Button size="sm" variant={state === 'setup' ? 'primary' : 'secondary'} aria-label={`${state === 'setup' ? copy.finishSetup : copy.open}: ${skill.name}`} onClick={() => setOpenId(skill.id)}>{state === 'setup' ? copy.finishSetup : copy.open}</Button>}
          />
        })}</OverviewGrid> : <EmptyState icon={<Puzzle />} title={copy.noSkills} description={copy.noSkillsBody} />}
      </ManagementSection>
      <ManagementSection title={copy.toAdd} description={copy.toAddBody}>
        {snapshot.data.marketplace_error ? <div className="final-callout">{copy.catalogueError}</div> : toAdd.length ? <OverviewGrid>{toAdd.map((entry) => <OverviewCard
          key={entry.id}
          icon={<Sparkles />}
          status={entry.average_rating ? <StatusBadge tone="info" dot={false}>{copy.ratingBadge.replace('{rating}', entry.average_rating.toFixed(1))}</StatusBadge> : undefined}
          title={entry.name}
          description={entry.description}
          meta={copy.by.replace('{author}', entry.author)}
          actions={<Button size="sm" aria-label={`${copy.view}: ${entry.name}`} onClick={() => setOpenId(entry.id)}>{copy.view}</Button>}
        />)}</OverviewGrid> : <p className="management-muted">{copy.nothingToAdd}</p>}
      </ManagementSection>
    </div>}
    <SkillSheet
      view={view}
      copy={copy}
      jobId={job?.jobId ?? null}
      onClose={close}
      onRefresh={refresh}
      onSetup={(id, update) => setSetup({ id, update })}
      onSetupDone={() => setSetup(null)}
      onUpdateStarted={(id, jobId) => setJob({ id, jobId })}
      onUpdateEnded={() => setJob(null)}
    />
  </AppPageShell>
}
