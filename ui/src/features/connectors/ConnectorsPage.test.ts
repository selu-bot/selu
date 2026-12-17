import { describe, expect, it } from 'vitest'
import { connectorMessages } from './ConnectorsPage'

describe('Telegram set-up copy', () => {
  it('points to where the public web address is saved: System → Settings', () => {
    expect(connectorMessages.en.telegramHttpsBody).toContain('under System → Settings')
    expect(connectorMessages.de.telegramHttpsBody).toContain('unter System → Einstellungen')
    // The address used to live on the updates page; it does not any more.
    expect(connectorMessages.en.telegramHttpsBody).not.toMatch(/update/i)
    expect(connectorMessages.de.telegramHttpsBody).not.toMatch(/aktualisierung/i)
  })
})
