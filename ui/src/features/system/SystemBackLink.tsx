import { Link } from '@tanstack/react-router'
import { ArrowLeft } from 'lucide-react'
import { defineTranslations, useTranslations } from '../../i18n'
import '../management/final-management.css'
import './system.css'

const messages = defineTranslations(
  { back: 'Back to System' },
  { back: 'Zurück zu System' },
)

/** The small way back shown at the top of every page under System. */
export function SystemBackLink() {
  const copy = useTranslations(messages)
  return <Link className="final-back" to="/app/system"><ArrowLeft aria-hidden="true" />{copy.back}</Link>
}
