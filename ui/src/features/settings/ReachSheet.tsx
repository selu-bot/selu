import { useEffect, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { CircleCheck, CircleDashed, CircleX, Smartphone, Trash2 } from 'lucide-react'
import { ApiError } from '../../api'
import { defineTranslations, useLanguage, useTranslations } from '../../i18n'
import { useNotices, useQueryErrorNotice } from '../../notices'
import { Button, Field, Input, StatusBadge } from '../../shared/ui'
import { ManagementLoading, ManagementSheet } from '../management/Management'
import { parseMobilePairingTimestamp } from './mobilePairing'
import { TAILSCALE_EXAMPLE, cleanAddress, localPort, onlyAtHome, phoneCanUse, reachApi, verdict, type PhoneReach, type Verdict } from './reach'

export const reachMessages = defineTranslations({
  card: 'Away from home', cardBody: 'See whether your phone reaches your Selu when you are not on your home network.', open: 'Show',
  title: 'Reaching your Selu away from home', description: 'Your phone talks to this machine directly. At home that just works. Away from home it needs an address that also works there.', close: 'Close panel',
  addresses: 'Addresses your phone tries', thisAddress: 'The address you are using right now', homeOnly: 'Works at home', anywhere: 'Works anywhere',
  add: 'Add', addLabel: 'Another address', addHint: 'A full address starting with https://. Phones pick it up the next time the app is opened.', notForPhone: 'Not for the phone app', needsSecure: 'The phone app only uses secure addresses — ones that start with https://. An address that starts with http:// works in a browser, but the app leaves it out.', remove: 'Remove', adminOnly: 'Only an administrator can change these addresses.',
  invalid: 'That is not a full web address. It should start with http:// or https://.', tooMany: 'That is more than five addresses. Keep the ones you really use.', duplicate: 'That address is already in the list.', saved: 'Addresses saved', saveFailed: 'The addresses were not saved', loadError: 'This could not be loaded',
  phones: 'What your phones found', noPhones: 'No phone is connected yet. Pair one under “Phone”.', checked: 'Checked {date}', reached: 'Reached · {ms} ms', reachedPlain: 'Reached', notReached: 'Not reached',
  verdictUnchecked: 'Has not checked yet', verdictHomeOnly: 'Works at home only', verdictAwayReady: 'Ready for away from home', verdictUnreached: 'Nothing answered',
  howToCheck: 'To check: open the Selu app, go to Connection in its settings and tap “Check the connection”. Do it once at home and once on mobile data.',
  tailscale: 'The easy way: Tailscale', tailscaleBody: 'Tailscale connects your own devices privately. Nothing is opened to the internet — only your devices can use the address.',
  step1: 'Install Tailscale on the machine your Selu runs on and on your phone. Sign in with the same account on both.', step2: 'On that machine, open Terminal and type this. Tailscale then shows a secure address for your Selu: {command}', step3: 'Add that address here as another address. It looks like this: {example}', step4: 'Open the Selu app. It learns the new address by itself and uses it whenever the home address does not answer.',
  ownAddress: 'Have your own secure web address for this machine? Add it the same way.',
  notifications: 'Notifications', routeRelay: 'Notifications reach your phone even when it cannot reach this machine. They travel through the Selu relay, which can see their title and text.', routeSealed: 'Notifications reach your phone even when it cannot reach this machine. The Selu relay passes them on sealed — only your phone can read them.', routeOwnKey: 'Notifications go from this machine straight to Apple, sealed, with your own key. Only your phone can read them.', routeOff: 'Notifications to phones are switched off for this Selu.', routeStuck: 'The last notification did not get through to your phone. Your Selu tries again with the next one. If this stays, whoever looks after this Selu can find the reason in its log.',
}, {
  card: 'Unterwegs', cardBody: 'Sieh nach, ob dein Handy dein Selu erreicht, wenn du nicht in deinem Heimnetz bist.', open: 'Anzeigen',
  title: 'Dein Selu unterwegs erreichen', description: 'Dein Handy spricht direkt mit diesem Rechner. Zu Hause klappt das einfach so. Unterwegs braucht es eine Adresse, die auch dort funktioniert.', close: 'Bereich schließen',
  addresses: 'Adressen, die dein Handy ausprobiert', thisAddress: 'Die Adresse, die du gerade verwendest', homeOnly: 'Funktioniert zu Hause', anywhere: 'Funktioniert überall',
  add: 'Hinzufügen', addLabel: 'Weitere Adresse', addHint: 'Eine vollständige Adresse, die mit https:// beginnt. Handys übernehmen sie, sobald die App das nächste Mal geöffnet wird.', notForPhone: 'Nicht für die Handy-App', needsSecure: 'Die Handy-App verwendet nur sichere Adressen – solche, die mit https:// beginnen. Eine Adresse mit http:// funktioniert im Browser, aber die App lässt sie weg.', remove: 'Entfernen', adminOnly: 'Nur Administratoren können diese Adressen ändern.',
  invalid: 'Das ist keine vollständige Webadresse. Sie sollte mit http:// oder https:// beginnen.', tooMany: 'Das sind mehr als fünf Adressen. Behalte die, die du wirklich nutzt.', duplicate: 'Diese Adresse steht schon in der Liste.', saved: 'Adressen gespeichert', saveFailed: 'Die Adressen wurden nicht gespeichert', loadError: 'Das konnte nicht geladen werden',
  phones: 'Was deine Handys herausgefunden haben', noPhones: 'Noch ist kein Handy verbunden. Verbinde eines unter „Handy“.', checked: 'Geprüft {date}', reached: 'Erreicht · {ms} ms', reachedPlain: 'Erreicht', notReached: 'Nicht erreicht',
  verdictUnchecked: 'Hat noch nicht geprüft', verdictHomeOnly: 'Funktioniert nur zu Hause', verdictAwayReady: 'Bereit für unterwegs', verdictUnreached: 'Nichts hat geantwortet',
  howToCheck: 'So prüfst du: Öffne die Selu-App, gehe in ihren Einstellungen zu „Verbindung“ und tippe auf „Verbindung prüfen“. Mach das einmal zu Hause und einmal mit mobilen Daten.',
  tailscale: 'Der einfache Weg: Tailscale', tailscaleBody: 'Tailscale verbindet deine eigenen Geräte privat miteinander. Nichts wird ins Internet geöffnet – nur deine Geräte können die Adresse verwenden.',
  step1: 'Installiere Tailscale auf dem Rechner, auf dem dein Selu läuft, und auf deinem Handy. Melde dich auf beiden mit demselben Konto an.', step2: 'Öffne auf diesem Rechner das Terminal und gib das hier ein. Tailscale zeigt dann eine sichere Adresse für dein Selu: {command}', step3: 'Füge diese Adresse hier als weitere Adresse hinzu. Sie sieht so aus: {example}', step4: 'Öffne die Selu-App. Sie lernt die neue Adresse von selbst und verwendet sie, sobald die Adresse von zu Hause nicht antwortet.',
  ownAddress: 'Du hast eine eigene sichere Webadresse für diesen Rechner? Füge sie genauso hinzu.',
  notifications: 'Mitteilungen', routeRelay: 'Mitteilungen erreichen dein Handy auch dann, wenn es diesen Rechner nicht erreicht. Sie laufen über das Selu-Relay, das Titel und Text sehen kann.', routeSealed: 'Mitteilungen erreichen dein Handy auch dann, wenn es diesen Rechner nicht erreicht. Das Selu-Relay reicht sie versiegelt weiter – nur dein Handy kann sie lesen.', routeOwnKey: 'Mitteilungen gehen von diesem Rechner direkt an Apple, versiegelt und mit deinem eigenen Schlüssel. Nur dein Handy kann sie lesen.', routeOff: 'Mitteilungen an Handys sind für dieses Selu ausgeschaltet.', routeStuck: 'Die letzte Mitteilung ist nicht bei deinem Handy angekommen. Dein Selu versucht es mit der nächsten wieder. Bleibt das so, findet die Person, die sich um dieses Selu kümmert, den Grund im Protokoll.',
})
type Copy = { [K in keyof typeof reachMessages.en]: string }

const verdictCopy = (copy: Copy, value: Verdict) => ({ unchecked: copy.verdictUnchecked, 'home-only': copy.verdictHomeOnly, 'away-ready': copy.verdictAwayReady, unreached: copy.verdictUnreached })[value]
const verdictTone = (value: Verdict) => (value === 'away-ready' ? 'success' : value === 'unreached' ? 'danger' : value === 'home-only' ? 'warning' : 'neutral') as 'success' | 'danger' | 'warning' | 'neutral'

/** Addresses phones try, what each phone found, the Tailscale steps and how notifications travel. */
export function ReachSheet({ open, onClose }: { open: boolean; onClose: () => void }) {
  const copy = useTranslations(reachMessages), language = useLanguage(), notices = useNotices(), cache = useQueryClient()
  const reach = useQuery({ queryKey: ['reach'], queryFn: reachApi.get, enabled: open })
  useQueryErrorNotice(reach.error, copy.loadError)
  const [draft, setDraft] = useState(''), [problem, setProblem] = useState('')
  useEffect(() => { if (open) { setDraft(''); setProblem('') } }, [open])
  const save = useMutation({
    mutationFn: reachApi.setAddresses,
    onSuccess: () => { notices.success(copy.saved); setDraft(''); setProblem(''); void cache.invalidateQueries({ queryKey: ['reach'] }) },
    onError: (error) => {
      if (error instanceof ApiError && error.code === 'reach.invalid_address') setProblem(copy.invalid)
      else if (error instanceof ApiError && error.code === 'reach.too_many_addresses') setProblem(copy.tooMany)
      else notices.error(error, copy.saveFailed)
    },
  })
  const data = reach.data
  const add = () => {
    if (!data) return
    const address = cleanAddress(draft)
    if (!address) { setProblem(copy.invalid); return }
    if (address === data.main || data.addresses.includes(address)) { setProblem(copy.duplicate); return }
    if (data.addresses.length >= 5) { setProblem(copy.tooMany); return }
    save.mutate([...data.addresses, address])
  }
  const route = data && { relay: copy.routeRelay, sealed_relay: copy.routeSealed, own_key: copy.routeOwnKey, off: copy.routeOff }[data.notifications]
  return <ManagementSheet open={open} title={copy.title} description={copy.description} closeLabel={copy.close} onClose={onClose} busy={save.isPending}>
    {!data ? <ManagementLoading /> : <div className="reach">
      <section aria-labelledby="reach-addresses">
        <h3 id="reach-addresses">{copy.addresses}</h3>
        <ul className="reach-addresses">
          <li><span><code>{data.main}</code><small>{copy.thisAddress}</small></span><AddressBadge address={data.main} copy={copy} /></li>
          {data.addresses.map((address) => <li key={address}>
            <span><code>{address}</code></span>
            <AddressBadge address={address} copy={copy} />
            {data.may_change && <Button size="sm" variant="ghost" leadingIcon={<Trash2 />} aria-label={`${copy.remove}: ${address}`} disabled={save.isPending} onClick={() => save.mutate(data.addresses.filter((other) => other !== address))}>{copy.remove}</Button>}
          </li>)}
        </ul>
        {[data.main, ...data.addresses].some((address) => !phoneCanUse(address)) && <p className="management-muted">{copy.needsSecure}</p>}
        {data.may_change ? <form className="management-form" onSubmit={(event) => { event.preventDefault(); add() }}>
          {problem && <div className="management-inline-error" role="alert">{problem}</div>}
          <Field label={copy.addLabel} hint={copy.addHint}><div className="settings-address-fields"><Input type="url" value={draft} onChange={(event) => { setDraft(event.target.value); setProblem('') }} placeholder={TAILSCALE_EXAMPLE} /><Button size="sm" type="submit" loading={save.isPending} disabled={!draft.trim()}>{copy.add}</Button></div></Field>
        </form> : <p className="management-muted">{copy.adminOnly}</p>}
      </section>

      <section aria-labelledby="reach-phones">
        <h3 id="reach-phones">{copy.phones}</h3>
        {data.phones.length ? data.phones.map((phone) => <PhoneResult key={phone.id} phone={phone} copy={copy} language={language} />) : <p className="management-muted">{copy.noPhones}</p>}
        {data.phones.length > 0 && <p className="management-muted">{copy.howToCheck}</p>}
      </section>

      <section aria-labelledby="reach-tailscale">
        <h3 id="reach-tailscale">{copy.tailscale}</h3>
        <p className="management-muted">{copy.tailscaleBody}</p>
        <ol className="reach-steps">
          <li>{copy.step1}</li>
          <li>{copy.step2.split('{command}')[0]}<code>tailscale serve --bg {localPort(data.main)}</code>{copy.step2.split('{command}')[1]}</li>
          <li>{copy.step3.split('{example}')[0]}<code>{TAILSCALE_EXAMPLE}</code>{copy.step3.split('{example}')[1]}</li>
          <li>{copy.step4}</li>
        </ol>
        <p className="management-muted">{copy.ownAddress}</p>
      </section>

      <section aria-labelledby="reach-notifications">
        <h3 id="reach-notifications">{copy.notifications}</h3>
        <p className="management-muted">{route}</p>
        {data.notifications_stuck && <p className="management-muted" role="status"><strong>{copy.routeStuck}</strong></p>}
      </section>
    </div>}
  </ManagementSheet>
}

function AddressBadge({ address, copy }: { address: string; copy: Copy }) {
  return phoneCanUse(address) ? <StatusBadge>{onlyAtHome(address) ? copy.homeOnly : copy.anywhere}</StatusBadge> : <StatusBadge tone="warning">{copy.notForPhone}</StatusBadge>
}

function PhoneResult({ phone, copy, language }: { phone: PhoneReach; copy: Copy; language: string }) {
  const result = verdict(phone)
  const checked = phone.tested_at ? formatWhen(phone.tested_at, language) : ''
  return <div className="reach-phone">
    <header><Smartphone aria-hidden="true" /><strong>{phone.name}</strong><StatusBadge tone={verdictTone(result)}>{verdictCopy(copy, result)}</StatusBadge></header>
    {phone.results.length > 0 && <ul>
      {phone.results.map((tried) => <li key={tried.address}>
        {tried.ok ? <CircleCheck aria-hidden="true" className="is-ok" /> : <CircleX aria-hidden="true" className="is-off" />}
        <code>{tried.address}</code>
        <small>{tried.ok ? (tried.ms == null ? copy.reachedPlain : copy.reached.replace('{ms}', String(tried.ms))) : copy.notReached}</small>
      </li>)}
    </ul>}
    {result === 'unchecked' ? <small className="reach-phone__when"><CircleDashed aria-hidden="true" /> {copy.verdictUnchecked}</small> : checked && <small className="reach-phone__when">{copy.checked.replace('{date}', checked)}</small>}
  </div>
}

function formatWhen(value: string, language: string) {
  const date = new Date(parseMobilePairingTimestamp(value))
  return Number.isNaN(date.valueOf()) ? '' : new Intl.DateTimeFormat(language, { dateStyle: 'medium', timeStyle: 'short' }).format(date)
}
