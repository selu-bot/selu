import { useQuery } from '@tanstack/react-query'
import { defineTranslations, useLanguage, useTranslations } from '../../i18n'
import { useQueryErrorNotice } from '../../notices'
import { Button, Tabs } from '../../shared/ui'
import { ManagementLoading, ManagementSection } from '../management/Management'
import { connectionsApi, type UsagePeriod } from './api'
import { formatAmount, isUnused, modelRows, reusedShare, roleRows, voiceMinutes, voiceRows, type UsageRole } from './usage'

export const usageMessages = defineTranslations({
  title: 'How much Selu has used',
  description: 'Every time Selu thinks, it sends a request to an AI service. This is how often that happened and how much was read and written, for everyone on this Selu.',
  loadError: 'The usage could not be loaded',
  retry: 'Try again',
  periods: 'Time span',
  today: 'Today',
  week: 'Last 7 days',
  month: 'Last 30 days',
  nothing: 'Selu has not used an AI service in this time.',
  requests: 'Requests',
  requestsHint: 'Times Selu asked an AI service',
  read: 'Read',
  readHint: 'Tokens the AI was given to read',
  written: 'Written',
  writtenHint: 'Tokens the AI wrote back',
  reused: '{percent}% of what was read had been read shortly before. AI services charge much less for that part.',
  byRole: 'What it was used for',
  roleMain: 'Answering you and doing things',
  roleUtility: 'Background thinking',
  byModel: 'Which models did the work',
  row: '{requests} requests · {tokens} tokens',
  rowOne: '{requests} request · {tokens} tokens',
  percent: '{percent}%',
  voice: 'Talking with Selu',
  voiceHint: 'Conversations held with a voice service. These are billed by how long you talk, or by the sound sent back and forth — not counted in the tokens above.',
  voiceRow: '{conversations} conversations · {minutes} min',
  voiceRowOne: '{conversations} conversation · {minutes} min',
  footnote: 'A token is the unit AI services count and bill in — roughly three quarters of a word. Selu does not know your prices, so what this costs is on the bill from your AI service.',
}, {
  title: 'Wie viel Selu verbraucht hat',
  description: 'Jedes Mal, wenn Selu nachdenkt, schickt es eine Anfrage an einen KI-Dienst. Hier siehst du, wie oft das passiert ist und wie viel dabei gelesen und geschrieben wurde – für alle auf diesem Selu.',
  loadError: 'Der Verbrauch konnte nicht geladen werden',
  retry: 'Erneut versuchen',
  periods: 'Zeitraum',
  today: 'Heute',
  week: 'Letzte 7 Tage',
  month: 'Letzte 30 Tage',
  nothing: 'Selu hat in dieser Zeit keinen KI-Dienst verwendet.',
  requests: 'Anfragen',
  requestsHint: 'So oft hat Selu einen KI-Dienst gefragt',
  read: 'Gelesen',
  readHint: 'Tokens, die die KI zu lesen bekam',
  written: 'Geschrieben',
  writtenHint: 'Tokens, die die KI zurückgeschrieben hat',
  reused: '{percent} % des Gelesenen wurde kurz zuvor schon einmal gelesen. Für diesen Teil berechnen KI-Dienste deutlich weniger.',
  byRole: 'Wofür es verwendet wurde',
  roleMain: 'Dir antworten und Dinge erledigen',
  roleUtility: 'Denken im Hintergrund',
  byModel: 'Welche Modelle die Arbeit gemacht haben',
  row: '{requests} Anfragen · {tokens} Tokens',
  rowOne: '{requests} Anfrage · {tokens} Tokens',
  percent: '{percent} %',
  voice: 'Mit Selu sprechen',
  voiceHint: 'Gespräche über einen Sprachdienst. Sie werden nach Gesprächsdauer oder nach dem hin- und hergeschickten Ton abgerechnet – und sind in den Tokens oben nicht enthalten.',
  voiceRow: '{conversations} Gespräche · {minutes} Min.',
  voiceRowOne: '{conversations} Gespräch · {minutes} Min.',
  footnote: 'Ein Token ist die Einheit, in der KI-Dienste zählen und abrechnen – ungefähr drei Viertel eines Wortes. Selu kennt deine Preise nicht; was das kostet, steht auf der Rechnung deines KI-Dienstes.',
})
type Copy = { [K in keyof typeof usageMessages.en]: string }
type Service = { id: string; display_name: string }

/** A plain summary of `GET /api/v1/usage`: requests and tokens, by purpose and by model. No prices — the server has none. */
export function UsageSection({ services }: { services: readonly Service[] }) {
  const copy = useTranslations(usageMessages), language = useLanguage()
  const usage = useQuery({ queryKey: ['usage'], queryFn: connectionsApi.usage, retry: false })
  useQueryErrorNotice(usage.error, copy.loadError)
  return <ManagementSection title={copy.title} description={copy.description}>
    {usage.isPending ? <ManagementLoading cards={3} /> : usage.isError || !usage.data ? <div className="final-callout ai-services-retry"><span>{copy.loadError}</span><Button size="sm" loading={usage.isFetching} onClick={() => void usage.refetch()}>{copy.retry}</Button></div> : <>
      <Tabs label={copy.periods} tabs={[
        { id: 'today', label: copy.today, panel: <UsagePeriodPanel period={usage.data.today} services={services} copy={copy} language={language} /> },
        { id: 'week', label: copy.week, panel: <UsagePeriodPanel period={usage.data.last_7_days} services={services} copy={copy} language={language} /> },
        { id: 'month', label: copy.month, panel: <UsagePeriodPanel period={usage.data.last_30_days} services={services} copy={copy} language={language} /> },
      ]} />
      <p className="management-muted ai-services-footnote">{copy.footnote}</p>
    </>}
  </ManagementSection>
}

export function UsagePeriodPanel({ period, services, copy, language }: { period: UsagePeriod; services: readonly Service[]; copy: Copy; language: string }) {
  if (isUnused(period)) return <p className="management-muted ai-services-flush">{copy.nothing}</p>
  const amount = (value: number) => formatAmount(value, language)
  const row = (calls: number, tokens: number) => (calls === 1 ? copy.rowOne : copy.row).replace('{requests}', amount(calls)).replace('{tokens}', amount(tokens))
  const roleName = (role: UsageRole) => role === 'main' ? copy.roleMain : copy.roleUtility
  const reused = reusedShare(period.totals)
  const voiceRow = (conversations: number, seconds: number) => (conversations === 1 ? copy.voiceRowOne : copy.voiceRow).replace('{conversations}', amount(conversations)).replace('{minutes}', voiceMinutes(seconds, language))
  const voices = voiceRows(period, services)
  const tiles = [
    { label: copy.requests, hint: copy.requestsHint, value: period.totals.calls },
    { label: copy.read, hint: copy.readHint, value: period.totals.input_tokens },
    { label: copy.written, hint: copy.writtenHint, value: period.totals.output_tokens },
  ]
  return <div className="usage-panel">
    <dl className="usage-tiles">{tiles.map((tile) => <div className="final-metric" key={tile.label}><dt>{tile.label}</dt><dd><strong>{amount(tile.value)}</strong><span>{tile.hint}</span></dd></div>)}</dl>
    {reused !== null && <p className="management-muted ai-services-flush">{copy.reused.replace('{percent}', String(reused))}</p>}
    {voices.length > 0 && period.voice && <section className="usage-voice"><h3>{copy.voice}</h3>
      <p className="management-muted ai-services-flush">{copy.voiceHint}</p>
      <ul className="usage-rows">{voices.map((item) => <li key={item.key}><span><strong>{item.model}</strong><small>{item.service} · {voiceRow(item.conversations, item.seconds)}</small></span></li>)}</ul>
    </section>}
    <div className="usage-breakdowns">
      <section><h3>{copy.byRole}</h3><ul className="usage-rows">{roleRows(period).map((item) => <li key={item.role}><span><strong>{roleName(item.role)}</strong><small>{row(item.calls, item.tokens)}</small></span><em>{copy.percent.replace('{percent}', String(item.percent))}</em></li>)}</ul></section>
      <section><h3>{copy.byModel}</h3><ul className="usage-rows">{modelRows(period, services).map((item) => <li key={item.key}><span><strong>{item.model}</strong><small>{item.service} · {row(item.calls, item.tokens)}</small></span><em>{copy.percent.replace('{percent}', String(item.percent))}</em></li>)}</ul></section>
    </div>
  </div>
}
