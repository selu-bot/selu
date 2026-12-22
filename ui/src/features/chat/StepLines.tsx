import { Check, ChevronDown, Sparkles, TriangleAlert } from 'lucide-react'
import { defineTranslations, t, useTranslations } from '../../i18n'
import { stepLines, toldSteps, type Step, type StepKind, type StepsSummary } from './stepFolding'

const messages = defineTranslations(
  {
    calendar: 'Worked with the calendar',
    document: 'Worked with a document',
    email: 'Worked on an email',
    image: 'Worked with an image',
    location: 'Looked up a place',
    memory: 'Checked saved information',
    other: 'Completed another step',
    weather: 'Checked the weather',
    webSearch: 'Searched the web',
    shortCalendar: 'Calendar', shortDocument: 'Document', shortEmail: 'Email', shortImage: 'Image', shortLocation: 'Places',
    shortMemory: 'Memory', shortWeather: 'Weather', shortWebSearch: 'Web',
    stepsOne: '1 step', stepsMany: '{count} steps',
    failedOne: '1 step didn’t work', failedMany: '{count} steps didn’t work',
    soFarOne: '1 step so far', soFarMany: '{count} steps so far',
    showSteps: 'Show the steps', hideSteps: 'Hide the steps',
    times: '×{count}',
  },
  {
    calendar: 'Mit dem Kalender gearbeitet',
    document: 'Mit einem Dokument gearbeitet',
    email: 'An einer E-Mail gearbeitet',
    image: 'Mit einem Bild gearbeitet',
    location: 'Einen Ort nachgeschlagen',
    memory: 'Gespeicherte Informationen geprüft',
    other: 'Einen weiteren Schritt erledigt',
    weather: 'Das Wetter geprüft',
    webSearch: 'Im Web gesucht',
    shortCalendar: 'Kalender', shortDocument: 'Dokument', shortEmail: 'E-Mail', shortImage: 'Bild', shortLocation: 'Orte',
    shortMemory: 'Gedächtnis', shortWeather: 'Wetter', shortWebSearch: 'Web',
    stepsOne: '1 Schritt', stepsMany: '{count} Schritte',
    failedOne: '1 Schritt hat nicht geklappt', failedMany: '{count} Schritte haben nicht geklappt',
    soFarOne: '1 Schritt bisher', soFarMany: '{count} Schritte bisher',
    showSteps: 'Schritte zeigen', hideSteps: 'Schritte ausblenden',
    times: '×{count}',
  },
)

type Copy = Record<keyof typeof messages.en, string>

const SHORT: Record<Exclude<StepKind, 'other'>, keyof Copy> = {
  calendar: 'shortCalendar', document: 'shortDocument', email: 'shortEmail', image: 'shortImage', location: 'shortLocation',
  memory: 'shortMemory', weather: 'shortWeather', webSearch: 'shortWebSearch',
}

const counted = (count: number, one: string, many: string) => count === 1 ? one : many.replace('{count}', String(count))
const kindsOf = (summary: StepsSummary, copy: Copy) => summary.kinds.flatMap((kind) => kind === 'other' ? [] : [copy[SHORT[kind]]]).join(', ')

/**
 * What the Selu did on the way to an answer, as one line above the answer;
 * opened, it lists the steps under itself, and each step opens what came
 * back. Steps that did not work have a line of their own, so they are seen
 * without opening anything.
 */
export function StepLines({ steps, open, failedOpen, onToggle, onToggleFailed }: { steps: Step[]; open: boolean; failedOpen: boolean; onToggle: () => void; onToggleFailed: () => void }) {
  const copy = useTranslations(messages)
  const lines = stepLines(steps)
  return <div className="step-lines">
    {lines.done && <StepLine summary={lines.done} steps={steps.filter((step) => !step.failed)} open={open} onToggle={onToggle} copy={copy} />}
    {lines.failed && <StepLine summary={lines.failed} steps={steps.filter((step) => step.failed)} open={failedOpen} onToggle={onToggleFailed} copy={copy} failed />}
  </div>
}

function StepLine({ summary, steps, open, onToggle, copy, failed = false }: { summary: StepsSummary; steps: Step[]; open: boolean; onToggle: () => void; copy: Copy; failed?: boolean }) {
  const count = failed ? counted(summary.count, copy.failedOne, copy.failedMany) : counted(summary.count, copy.stepsOne, copy.stepsMany)
  const kinds = kindsOf(summary, copy)
  return <>
    <button type="button" className={`fold-line${failed ? ' is-warning' : ''}`} aria-expanded={open} aria-label={`${[count, kinds].filter(Boolean).join(', ')}. ${open ? copy.hideSteps : copy.showSteps}`} onClick={onToggle}>
      <span className="fold-line-mark" aria-hidden="true">{failed ? <TriangleAlert /> : <Check />}</span>
      <span>{kinds ? `${count} · ${kinds}` : count}</span>
      <ChevronDown className="fold-line-chevron" aria-hidden="true" />
    </button>
    {open && <ul className="step-list">
      {toldSteps(steps).map((step, index) => {
        const label = step.count > 1 ? `${copy[step.kind]} ${copy.times.replace('{count}', String(step.count))}` : copy[step.kind]
        return <li key={index}>
          {step.results.length === 0 ? <span>{label}</span> : <details>
            <summary><span>{label}</span><ChevronDown className="fold-line-chevron" aria-hidden="true" /></summary>
            {step.results.map((result) => <pre key={result.id}>{result.content}</pre>)}
          </details>}
        </li>
      })}
    </ul>}
  </>
}

/** While the Selu works on an answer: the one line that says what it is doing right now, and how much it has done. */
export function LiveStepLine({ label, count }: { label: string | null; count: number }) {
  const copy = useTranslations(messages)
  return <p className="step-live" role="status" aria-live="polite">
    <span className="step-live-mark" aria-hidden="true"><Sparkles /></span>
    <span>{label || t('working')}{count > 0 && ` · ${counted(count, copy.soFarOne, copy.soFarMany)}`}</span>
  </p>
}
