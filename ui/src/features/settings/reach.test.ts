import { describe, expect, it } from 'vitest'
import { cleanAddress, localPort, onlyAtHome, phoneCanUse, verdict, type PhoneReach } from './reach'
import { encodeMobilePairingPayload } from './mobilePairing'
import { reachMessages } from './ReachSheet'

const phone = (results: PhoneReach['results'], tested = true): PhoneReach => ({ id: 'd1', name: 'Phone', last_seen_at: null, tested_at: tested ? '2026-12-17 10:00:00' : null, results })

describe('reaching Selu away from home', () => {
  it('keeps only full web addresses, without a trailing slash', () => {
    expect(cleanAddress(' https://Selu.Example.com/ ')).toBe('https://selu.example.com')
    expect(cleanAddress('http://my-mac.tail1234.ts.net:3000')).toBe('http://my-mac.tail1234.ts.net:3000')
    expect(cleanAddress('https://example.com/selu/')).toBe('https://example.com/selu')
    for (const wrong of ['', 'my-mac', 'ftp://example.com', 'https://example.com/?a=1', 'https://me:secret@example.com']) expect(cleanAddress(wrong)).toBeNull()
  })

  it('tells home-network addresses from ones that work anywhere', () => {
    for (const home of ['http://192.168.1.20:3000', 'http://10.0.0.4:3000', 'http://172.20.1.1', 'http://localhost:3000', 'http://mini.local:3000']) expect(onlyAtHome(home)).toBe(true)
    for (const anywhere of ['http://100.101.102.103:3000', 'http://my-mac.tail1234.ts.net:3000', 'https://selu.example.com', 'http://172.32.0.1']) expect(onlyAtHome(anywhere)).toBe(false)
  })

  it('reads a phone’s last check', () => {
    expect(verdict(phone([], false))).toBe('unchecked')
    expect(verdict(phone([]))).toBe('unchecked')
    expect(verdict(phone([{ address: 'http://192.168.1.20:3000', ok: false }]))).toBe('unreached')
    expect(verdict(phone([{ address: 'http://192.168.1.20:3000', ok: true, ms: 30 }, { address: 'http://my-mac.tail1234.ts.net:3000', ok: false }]))).toBe('home-only')
    expect(verdict(phone([{ address: 'http://192.168.1.20:3000', ok: false }, { address: 'http://my-mac.tail1234.ts.net:3000', ok: true, ms: 80 }]))).toBe('away-ready')
  })

  it('knows which addresses the phone app can use and which port the Tailscale command needs', () => {
    expect(phoneCanUse('https://my-mac.tail1234.ts.net')).toBe(true)
    expect(phoneCanUse('http://192.168.1.20:3000')).toBe(false)
    expect(phoneCanUse('nonsense')).toBe(false)
    expect(localPort('http://192.168.1.20:3000')).toBe('3000')
    expect(localPort('http://mini.local')).toBe('80')
    expect(localPort('https://selu.example.com')).toBe('443')
    expect(localPort('nonsense')).toBe('3000')
  })

  it('puts further addresses into the pairing code only when there are some', () => {
    expect(encodeMobilePairingPayload('https://selu.example', 't')).toBe('{"url":"https://selu.example","token":"t"}')
    expect(encodeMobilePairingPayload('https://selu.example', 't', [])).toBe('{"url":"https://selu.example","token":"t"}')
    expect(JSON.parse(encodeMobilePairingPayload('http://192.168.1.20:3000', 't', ['http://my-mac.tail1234.ts.net:3000']))).toEqual({ url: 'http://192.168.1.20:3000', token: 't', urls: ['http://my-mac.tail1234.ts.net:3000'] })
  })

  it('says in both languages when the last notification did not get through, without naming a code', () => {
    expect(reachMessages.en.routeStuck).toContain('did not get through')
    expect(reachMessages.de.routeStuck).toContain('nicht bei deinem Handy angekommen')
    for (const text of [reachMessages.en.routeStuck, reachMessages.de.routeStuck]) expect(text).not.toMatch(/relay\.|v1|v2|token/i)
  })
})
