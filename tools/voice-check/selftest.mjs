#!/usr/bin/env node
// Tests the check itself without AWS and without cost.
//
// Starts a stand-in for AWS on this machine and runs the two signed
// attempts against it with made-up keys. The stand-in verifies, with AWS's
// own JavaScript signer, the signature of the request and the signature
// chain over every frame, then plays back a short canned answer. So this
// proves that the frames the Rust attempt signs are signed the way AWS's
// SDK signs them, and that the conversation code reads an answer. It does
// not prove that AWS lets the account in; only a real run does.

import { spawn } from 'node:child_process'
import { createHash, createHmac } from 'node:crypto'
import fs from 'node:fs'
import http2 from 'node:http2'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

import { EventStreamCodec, HeaderMarshaller } from '@smithy/eventstream-codec'
import { SignatureV4 } from '@smithy/signature-v4'

const HERE = path.dirname(fileURLToPath(import.meta.url))
// AWS's documented example key: valid nowhere.
const KEY = { accessKeyId: 'AKIAIOSFODNN7EXAMPLE', secretAccessKey: 'wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY' }
const REGION = 'us-east-1'

class Sha256 {
  constructor(secret) {
    this.hash = secret ? createHmac('sha256', secret) : createHash('sha256')
  }
  update(data) {
    this.hash.update(typeof data === 'string' ? data : Buffer.from(data))
  }
  async digest() {
    return new Uint8Array(this.hash.digest())
  }
}

const utf8 = [(bytes) => Buffer.from(bytes).toString('utf8'), (text) => Buffer.from(text, 'utf8')]
const codec = new EventStreamCodec(...utf8)
const marshaller = new HeaderMarshaller(...utf8)
const signer = new SignatureV4({ credentials: KEY, region: REGION, service: 'bedrock', sha256: Sha256 })
// AWS's signer adds `x-amz-content-sha256` to a request without one. Selu's
// adapter sends none, as AWS's Rust SDK does on this operation, and signs
// over the hash of an empty body: that is checked without the addition.
const plainSigner = new SignatureV4({ credentials: KEY, region: REGION, service: 'bedrock', sha256: Sha256, applyChecksum: false })

function frame(event) {
  const text = { type: 'string' }
  return codec.encode({
    headers: {
      ':event-type': { ...text, value: 'chunk' },
      ':content-type': { ...text, value: 'application/json' },
      ':message-type': { ...text, value: 'event' },
    },
    body: Buffer.from(JSON.stringify({ bytes: Buffer.from(JSON.stringify({ event })).toString('base64') })),
  })
}

/** Half a second of a quiet tone, 24 kHz, as the model's "voice". */
function tone() {
  const pcm = Buffer.alloc(24000)
  for (let i = 0; i < 12000; i++) pcm.writeInt16LE(Math.round(3000 * Math.sin((2 * Math.PI * 440 * i) / 24000)), i * 2)
  return pcm.toString('base64')
}

function answer() {
  const [heard, plan, speech] = ['c1', 'c2', 'c3']
  return [
    { completionStart: {} },
    { contentStart: { contentId: heard, type: 'TEXT', role: 'USER', additionalModelFields: '{"generationStage":"FINAL"}' } },
    { textOutput: { contentId: heard, role: 'USER', content: 'hallo kannst du mich hören' } },
    { contentEnd: { contentId: heard, stopReason: 'PARTIAL_TURN' } },
    { contentStart: { contentId: plan, type: 'TEXT', role: 'ASSISTANT', additionalModelFields: '{"generationStage":"SPECULATIVE"}' } },
    { textOutput: { contentId: plan, role: 'ASSISTANT', content: 'Ja, ich höre dich. (Antwort des Selbsttests.)' } },
    { contentEnd: { contentId: plan, stopReason: 'PARTIAL_TURN' } },
    { contentStart: { contentId: speech, type: 'AUDIO', role: 'ASSISTANT' } },
    { audioOutput: { contentId: speech, content: tone() } },
    { audioOutput: { contentId: speech, content: tone() } },
    { contentEnd: { contentId: speech, stopReason: 'END_TURN' } },
    { usageEvent: { details: { total: { input: { speechTokens: 90, textTokens: 40 }, output: { speechTokens: 60, textTokens: 20 } } } } },
  ]
}

const connections = []
const server = http2.createServer()
server.on('stream', async (stream, headers) => {
  const seen = { frames: 0, events: [], badFrames: 0, audioBytes: 0, ended: false }
  connections.push(seen)

  // The request's signature, recomputed from what arrived.
  const authorization = headers.authorization ?? ''
  const names = (authorization.match(/SignedHeaders=([^,]+)/)?.[1] ?? '').split(';')
  const signed = {}
  for (const name of names) signed[name] = name === 'host' ? (headers[':authority'] ?? headers.host) : headers[name]
  const amzDate = headers['x-amz-date'] ?? ''
  const when = new Date(amzDate.replace(/^(\d{4})(\d\d)(\d\d)T(\d\d)(\d\d)(\d\d)Z$/, '$1-$2-$3T$4:$5:$6Z'))
  let expected = ''
  try {
    const [hostname, port] = String(signed.host).split(':')
    const again = await ('x-amz-content-sha256' in headers ? signer : plainSigner).sign(
      { method: headers[':method'], protocol: 'http:', hostname, port: Number(port), path: headers[':path'], query: {}, headers: { ...signed } },
      { signingDate: when },
    )
    expected = again.headers.authorization
  } catch (error) {
    seen.requestError = error.message
  }
  seen.requestSigned = expected !== '' && expected === authorization
  let prior = authorization.match(/Signature=([0-9a-f]+)/)?.[1] ?? ''

  stream.respond({ ':status': 200, 'content-type': 'application/vnd.amazon.eventstream', 'x-amzn-requestid': 'selftest' })

  let pending = Buffer.alloc(0)
  let answered = false
  let work = Promise.resolve()
  stream.on('data', (data) => {
    pending = Buffer.concat([pending, data])
    while (pending.length >= 4 && pending.length >= pending.readUInt32BE(0)) {
      const bytes = pending.subarray(0, pending.readUInt32BE(0))
      pending = pending.subarray(bytes.length)
      work = work.then(() => take(bytes))
    }
  })
  stream.on('error', () => {})

  async function take(bytes) {
    seen.frames += 1
    let outer
    try {
      outer = codec.decode(bytes)
      const date = outer.headers[':date'].value
      const signature = Buffer.from(outer.headers[':chunk-signature'].value).toString('hex')
      const expected = await signer.signEvent(
        { headers: marshaller.format({ ':date': { type: 'timestamp', value: date } }), payload: outer.body },
        { signingDate: date, priorSignature: prior },
      )
      if (expected !== signature) seen.badFrames += 1
      prior = signature
    } catch {
      seen.badFrames += 1
      return
    }
    if (outer.body.length === 0) {
      seen.ended = true
      if (!stream.destroyed) stream.end()
      return
    }
    let event = {}
    try {
      const inner = codec.decode(outer.body)
      event = JSON.parse(Buffer.from(JSON.parse(Buffer.from(inner.body).toString()).bytes, 'base64').toString()).event ?? {}
    } catch {
      seen.badFrames += 1
    }
    const name = Object.keys(event)[0] ?? '?'
    if (seen.events.at(-1) !== name) seen.events.push(name)
    if (event.audioInput) seen.audioBytes += Buffer.from(event.audioInput.content, 'base64').length
    // "The person has spoken": a second and a half of audio came in.
    if (!answered && seen.audioBytes > 48000) {
      answered = true
      for (const reply of answer()) if (!stream.destroyed) stream.write(frame(reply))
    }
  }
})

server.listen(0, '127.0.0.1', () => {
  const out = fs.mkdtempSync(path.join(os.tmpdir(), 'selu-voice-check-selftest-'))
  const child = spawn(
    process.execPath,
    [path.join(HERE, 'check.mjs'), '--endpoint', `http://127.0.0.1:${server.address().port}`, '--only', 'sdk-iam,selu,signed', '--region', REGION, '--out', out],
    {
      stdio: ['ignore', 'pipe', 'inherit'],
      env: { PATH: process.env.PATH, HOME: process.env.HOME, AWS_ACCESS_KEY_ID: KEY.accessKeyId, AWS_SECRET_ACCESS_KEY: KEY.secretAccessKey },
    },
  )
  let output = ''
  child.stdout.on('data', (data) => (output += data))
  child.on('close', () => {
    server.close()
    fs.rmSync(out, { recursive: true, force: true })
    console.log(output.trimEnd().split('\n').map((line) => `  | ${line}`).join('\n'))
    console.log()
    const names = ["AWS's JavaScript SDK", "Selu's own adapter", "Selu's frames, signed in Rust"]
    let good = connections.length === 3
    connections.forEach((seen, index) => {
      const fine = seen.requestSigned && seen.frames > 0 && seen.badFrames === 0 && seen.ended
      good &&= fine
      console.log(
        `${fine ? 'ok  ' : 'FAIL'} ${names[index] ?? 'connection'}: request signature ${seen.requestSigned ? 'valid' : 'INVALID'}; ` +
          `${seen.frames} frames, ${seen.badFrames} with a wrong signature; closing empty frame ${seen.ended ? 'seen' : 'MISSING'}; events: ${seen.events.join(' → ')}`,
      )
    })
    const conversations = (output.match(/WORKED \(conversation\)/g) ?? []).length
    good &&= conversations === 3
    console.log(`${conversations === 3 ? 'ok  ' : 'FAIL'} the check read a spoken answer in ${conversations} of 3 attempts`)
    console.log(good ? '\nSelf-test passed (no call to AWS was made).' : '\nSelf-test FAILED.')
    process.exit(good ? 0 : 1)
  })
})
