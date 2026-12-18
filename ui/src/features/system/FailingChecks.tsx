import { useQuery } from '@tanstack/react-query'
import { AlertTriangle } from 'lucide-react'
import { api } from '../../api'
import { defineTranslations, useLanguage, useTranslations } from '../../i18n'
import { formatInTimeZone } from '../../shared/dateTime'
import { serverTime } from '../home/ForYou'
import { ManagementSection } from '../management/Management'
import { FAILING_CHECKS_KEY, causeKind, watchingApi, type CauseKind, type FailingCheck } from '../selu/watchingApi'

const messages = defineTranslations({
  title: 'What Selu couldn’t read',
  description: 'Things a Selu keeps an eye on that it couldn’t read the last time it looked. The person sees a short sentence on their “What I watch” list; here is what stood in the way. What a skill or a page actually said is never kept.',
  forPerson: 'for {person}',
  since: 'Since {time}',
  last: 'last tried {time}',
  timesOne: '{count} try',
  timesMany: '{count} tries',
  resting: 'resting until {time}',
  next: 'next try {time}',
  details: 'For looking it up',
  timedOut: 'It took too long to answer.',
  startFailed: 'The skill couldn’t be started.',
  busy: 'The skill was busy with other things.',
  callFailed: 'The skill stopped answering.',
  toolError: 'The skill said that something went wrong.',
  badAnswer: 'The answer wasn’t in the form Selu expects.',
  notStored: 'Selu could read it but couldn’t keep it.',
  badAddress: 'The address can’t be used.',
  notPublic: 'The address is on this machine or a private network, where Selu doesn’t look.',
  unreachable: 'The address didn’t answer.',
  tooLarge: 'There is more there than Selu reads at once.',
  notOffered: 'The skill no longer offers this.',
  notInstalled: 'The skill isn’t here any more.',
  notSetUp: 'The skill needs to be set up again for this person.',
  blocked: 'This person has blocked what Selu would need for this.',
  other: 'It didn’t work.',
}, {
  title: 'Was Selu nicht lesen konnte',
  description: 'Dinge, auf die ein Selu achtet und die es beim letzten Nachsehen nicht lesen konnte. Die Person sieht dazu einen kurzen Satz unter „Worauf ich achte“; hier steht, woran es lag. Was ein Skill oder eine Seite tatsächlich gesagt hat, wird nie aufbewahrt.',
  forPerson: 'für {person}',
  since: 'Seit {time}',
  last: 'zuletzt versucht {time}',
  timesOne: '{count} Versuch',
  timesMany: '{count} Versuche',
  resting: 'Pause bis {time}',
  next: 'nächster Versuch {time}',
  details: 'Zum Nachschlagen',
  timedOut: 'Die Antwort hat zu lange gedauert.',
  startFailed: 'Der Skill ließ sich nicht starten.',
  busy: 'Der Skill war mit anderem beschäftigt.',
  callFailed: 'Der Skill hat nicht mehr geantwortet.',
  toolError: 'Der Skill hat gemeldet, dass etwas schiefging.',
  badAnswer: 'Die Antwort hatte nicht die Form, die Selu erwartet.',
  notStored: 'Selu konnte es lesen, aber nicht ablegen.',
  badAddress: 'Die Adresse lässt sich nicht verwenden.',
  notPublic: 'Die Adresse liegt auf diesem Rechner oder in einem privaten Netz – dort schaut Selu nicht nach.',
  unreachable: 'Die Adresse hat nicht geantwortet.',
  tooLarge: 'Dort ist mehr, als Selu auf einmal liest.',
  notOffered: 'Der Skill bietet das nicht mehr an.',
  notInstalled: 'Den Skill gibt es hier nicht mehr.',
  notSetUp: 'Der Skill muss für diese Person noch einmal eingerichtet werden.',
  blocked: 'Diese Person hat gesperrt, was Selu dafür bräuchte.',
  other: 'Es hat nicht geklappt.',
})

/** The codes an administrator can look up in the log: which case, and what was asked. Never a sentence from outside. */
export function lookupLine(check: Pick<FailingCheck, 'cause' | 'provider' | 'watch' | 'tool'>): string {
  return [check.cause, check.provider.id, check.watch, check.tool].filter(Boolean).join(' · ')
}

/**
 * System: what could not be read, for whoever looks after this Selu. It is
 * only there while something is failing; a Selu where all is well shows nothing.
 */
export function FailingChecks() {
  const copy = useTranslations(messages)
  const locale = useLanguage() === 'de' ? 'de-DE' : 'en-US'
  const session = useQuery({ queryKey: ['session'], queryFn: api.session, staleTime: 60_000 })
  const timezone = session.data?.timezone ?? 'UTC'
  const checks = useQuery({ queryKey: FAILING_CHECKS_KEY, queryFn: watchingApi.failingChecks, enabled: session.data?.is_admin === true, retry: false, staleTime: 30_000 })
  if (!checks.data?.length) return null
  const when = (value: string) => formatInTimeZone(serverTime(value), locale, timezone, { dateStyle: 'medium', timeStyle: 'short' })
  const cause = (kind: CauseKind) => copy[kind]
  return <ManagementSection title={copy.title} description={copy.description}>
    <ul className="system-checks">
      {checks.data.map((check) => <li key={check.id}>
        <AlertTriangle aria-hidden="true" />
        <div>
          <strong>{check.provider.name === check.name ? check.name : `${check.provider.name} – ${check.name}`}{check.person && <span> {copy.forPerson.replace('{person}', check.person)}</span>}</strong>
          <p>{cause(causeKind(check.cause))}</p>
          <small>{[
            check.first_failed_at ? copy.since.replace('{time}', when(check.first_failed_at)) : null,
            check.last_failed_at ? copy.last.replace('{time}', when(check.last_failed_at)) : null,
            (check.failed_count === 1 ? copy.timesOne : copy.timesMany).replace('{count}', String(check.failed_count)),
            check.resting_until ? copy.resting.replace('{time}', when(check.resting_until)) : check.next_try_at ? copy.next.replace('{time}', when(check.next_try_at)) : null,
          ].filter(Boolean).join(' · ')}</small>
          <small className="system-check-lookup">{copy.details}: <code>{lookupLine(check)}</code></small>
        </div>
      </li>)}
    </ul>
  </ManagementSection>
}
