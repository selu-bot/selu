#!/usr/bin/env node
// Opens a real Amazon Nova 2 Sonic voice session on Bedrock, four ways,
// and says for each whether it worked and, if not, what AWS answered.
//
// Credentials are read from the standard environment variables or from
// ~/.config/selu-voice-check/aws.env and are never printed or written.

import { execFileSync, spawn } from 'node:child_process'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import readline from 'node:readline'
import { fileURLToPath } from 'node:url'

import {
  BedrockRuntimeClient,
  InvokeModelWithBidirectionalStreamCommand,
} from '@aws-sdk/client-bedrock-runtime'
import { fromIni } from '@aws-sdk/credential-providers'
import { NodeHttp2Handler } from '@smithy/node-http-handler'

const HERE = path.dirname(fileURLToPath(import.meta.url))
const CREDENTIALS_FILE = path.join(os.homedir(), '.config', 'selu-voice-check', 'aws.env')
const SECRET_NAMES = [
  'AWS_BEARER_TOKEN_BEDROCK',
  'AWS_ACCESS_KEY_ID',
  'AWS_SECRET_ACCESS_KEY',
  'AWS_SESSION_TOKEN',
]
const SENTENCE = 'Hallo! Kannst du mich hören? Sag mir bitte in einem kurzen Satz, wie spät es ungefähr ist.'
const SYSTEM =
  'You are a friendly assistant in a short spoken test. Answer in German, in one short sentence.'

const EXAMPLE_KEY = { accessKeyId: 'AKIAIOSFODNN7EXAMPLE', secretAccessKey: 'wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY' }

const FIRST_EVENT_MS = 15_000
const WHOLE_MS = 40_000
const QUIET_AFTER_ANSWER_MS = 2_500
const HANDSHAKE_ONLY_MS = 5_000

// ── Options ────────────────────────────────────────────────────────────

const ATTEMPTS = ['sdk-key', 'sdk-iam', 'selu', 'signed']

function options() {
  const chosen = {
    region: 'us-east-1',
    model: 'amazon.nova-2-sonic-v1:0',
    voice: 'tina',
    only: ATTEMPTS,
    handshakeOnly: false,
    out: path.join(HERE, 'out'),
  }
  const args = process.argv.slice(2)
  for (let i = 0; i < args.length; i++) {
    const [name, inline] = args[i].split('=', 2)
    const value = () => inline ?? args[++i]
    if (name === '--region') chosen.region = value()
    else if (name === '--model') chosen.model = value()
    else if (name === '--voice') chosen.voice = value()
    else if (name === '--out') chosen.out = path.resolve(value())
    else if (name === '--only') chosen.only = value().split(',').map((part) => part.trim())
    else if (name === '--handshake-only') chosen.handshakeOnly = true
    else if (name === '--front') chosen.front = true
    // For selftest.mjs: a stand-in for AWS on this machine (signed attempts only).
    else if (name === '--endpoint') chosen.endpoint = value()
    else {
      console.log(`Usage: tools/voice-check/run [options]

  --region <region>     AWS region (default us-east-1)
  --model <id>          model id (default amazon.nova-2-sonic-v1:0)
  --voice <id>          the model's voice (default tina, a German voice)
  --only <list>         which attempts to run, comma separated:
                        ${ATTEMPTS.join(', ')} (default: all)
  --handshake-only      stop once connected; send no speech (costs next to nothing)
  --front               attempt selu only: open the model as a voice in front, which has
                        to hand every turn over and say the answer it is given
  --out <directory>     where the model's spoken answers are written (default tools/voice-check/out)

Credentials: AWS_BEARER_TOKEN_BEDROCK; AWS_ACCESS_KEY_ID + AWS_SECRET_ACCESS_KEY
(+ AWS_SESSION_TOKEN) or AWS_PROFILE; from the environment or from
${CREDENTIALS_FILE} (KEY=value lines).`)
      process.exit(name === '--help' || name === '-h' ? 0 : 2)
    }
  }
  const unknown = chosen.only.filter((name) => !ATTEMPTS.includes(name))
  if (!chosen.region || !chosen.model || unknown.length) {
    console.error(unknown.length ? `Unknown attempt: ${unknown.join(', ')}` : 'An option is missing its value.')
    process.exit(2)
  }
  return chosen
}

// ── Credentials: read once, taken out of the environment, never shown ──

function readCredentials() {
  const found = {}
  const from = {}
  for (const name of [...SECRET_NAMES, 'AWS_PROFILE']) {
    if (process.env[name]) {
      found[name] = process.env[name]
      from[name] = 'the environment'
    }
  }
  let fileUsed = false
  // The self-test runs on made-up keys only.
  if (!process.argv.includes('--endpoint') && fs.existsSync(CREDENTIALS_FILE)) {
    for (const line of fs.readFileSync(CREDENTIALS_FILE, 'utf8').split(/\r?\n/)) {
      const match = line.match(/^\s*(?:export\s+)?([A-Z_]+)\s*=\s*(.*?)\s*$/)
      if (!match || !(SECRET_NAMES.includes(match[1]) || match[1] === 'AWS_PROFILE')) continue
      const value = match[2].replace(/^(['"])(.*)\1$/, '$2')
      if (!value) continue
      found[match[1]] = value
      from[match[1]] = 'the file'
      fileUsed = true
    }
  }
  // Nothing started from here inherits them by accident.
  for (const name of SECRET_NAMES) delete process.env[name]
  return { found, from, fileUsed }
}

const CREDENTIALS = readCredentials()
const secrets = () =>
  SECRET_NAMES.map((name) => CREDENTIALS.found[name]).filter((value) => value && value.length >= 4)

/** Whatever is printed goes through here. */
function safe(text) {
  let clean = String(text ?? '')
  for (const secret of [...secrets(), ...resolvedSecrets]) clean = clean.split(secret).join('[hidden]')
  return clean
}
const resolvedSecrets = []

async function iamCredentials() {
  const { found, from } = CREDENTIALS
  if (found.AWS_ACCESS_KEY_ID && found.AWS_SECRET_ACCESS_KEY) {
    return {
      kind: `IAM access key from ${from.AWS_ACCESS_KEY_ID}${found.AWS_SESSION_TOKEN ? ', with a session token' : ''}`,
      value: {
        accessKeyId: found.AWS_ACCESS_KEY_ID,
        secretAccessKey: found.AWS_SECRET_ACCESS_KEY,
        ...(found.AWS_SESSION_TOKEN ? { sessionToken: found.AWS_SESSION_TOKEN } : {}),
      },
    }
  }
  if (found.AWS_PROFILE) {
    try {
      const value = await fromIni({ profile: found.AWS_PROFILE })()
      resolvedSecrets.push(value.accessKeyId, value.secretAccessKey)
      if (value.sessionToken) resolvedSecrets.push(value.sessionToken)
      return { kind: `IAM credentials of the profile named in AWS_PROFILE (${from.AWS_PROFILE})`, value }
    } catch (error) {
      return { missing: `the profile named in AWS_PROFILE could not be used (${safe(error.message)})` }
    }
  }
  return {
    missing:
      'no IAM credentials: set AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY (and AWS_SESSION_TOKEN for temporary ones) or AWS_PROFILE',
  }
}

// ── The sentence, as speech ────────────────────────────────────────────

let workDirectory
function work() {
  workDirectory ??= fs.mkdtempSync(path.join(os.tmpdir(), 'selu-voice-check-'))
  return workDirectory
}

const spoken = new Map()
/** The German sentence as 16-bit PCM, mono, at `rate` Hz — or null. */
function speech(rate) {
  if (spoken.has(rate)) return spoken.get(rate)
  let made = null
  try {
    const voices = execFileSync('say', ['-v', '?'], { encoding: 'utf8' })
      .split('\n')
      .filter((line) => /\bde_DE\b/.test(line))
      .map((line) => line.split(/\s+de_DE/)[0].replace(/\s*\(.*$/, '').trim())
    const voice = voices.includes('Anna') ? 'Anna' : voices[0]
    if (voice) {
      const file = path.join(work(), `sentence-${rate}.wav`)
      execFileSync('say', ['-v', voice, '-o', file, `--data-format=LEI16@${rate}`, SENTENCE])
      const wav = fs.readFileSync(file)
      let at = 12
      while (at + 8 <= wav.length) {
        const size = wav.readUInt32LE(at + 4)
        if (wav.toString('latin1', at, at + 4) === 'data') {
          made = { pcm: wav.subarray(at + 8, at + 8 + size), voice }
          break
        }
        at += 8 + size + (size % 2)
      }
    }
  } catch {
    // No `say` here (not a Mac) or no German voice: the sentence is typed.
  }
  spoken.set(rate, made)
  return made
}

function describeSent(rate) {
  const made = speech(rate)
  return made
    ? `${(made.pcm.length / 2 / rate).toFixed(1)} s of German speech (the Mac's voice ${made.voice}, ${rate / 1000} kHz): "${SENTENCE}"`
    : `no speech could be made on this machine, so the sentence was typed into the session: "${SENTENCE}"`
}

function writeWav(file, pcm, rate) {
  const header = Buffer.alloc(44)
  header.write('RIFF', 0)
  header.writeUInt32LE(36 + pcm.length, 4)
  header.write('WAVEfmt ', 8)
  header.writeUInt32LE(16, 16)
  header.writeUInt16LE(1, 20)
  header.writeUInt16LE(1, 22)
  header.writeUInt32LE(rate, 24)
  header.writeUInt32LE(rate * 2, 28)
  header.writeUInt16LE(2, 32)
  header.writeUInt16LE(16, 34)
  header.write('data', 36)
  header.writeUInt32LE(pcm.length, 40)
  fs.mkdirSync(path.dirname(file), { recursive: true })
  fs.writeFileSync(file, Buffer.concat([header, pcm]))
}

// ── Reading AWS's answer ───────────────────────────────────────────────

function reading(result) {
  const type = (result.errorType ?? '').split(':')[0]
  const message = result.message ?? ''
  const both = `${type} ${message}`
  if (result.status === 200 && !type) {
    if (result.answered) return 'Worked: a real conversation — speech went in, the model answered aloud.'
    if (result.firstEventMs != null) return 'Worked: the session is open and the model sent events.'
    return 'Connected (HTTP 200), but the model sent nothing in the time allowed.'
  }
  if (/does not support API Keys/i.test(message)) {
    return 'This kind of credential is not accepted for this operation: AWS refuses every Bedrock API key here, whatever the key.'
  }
  if (/UnrecognizedClient|InvalidSignature|ExpiredToken|IncompleteSignature|InvalidClientTokenId|MissingAuthenticationToken|security token|Invalid API Key|signature we calculated/i.test(both)) {
    return 'Credentials rejected: AWS does not accept this key or its signature.'
  }
  if (/not authorized to perform|explicit deny|no identity-based policy/i.test(message)) {
    return 'Not permitted: the credentials are valid, but their IAM policy does not allow bedrock:InvokeModel on this model.'
  }
  if (/ResourceNotFound/i.test(type) || /access to the model|model access|not enabled|use case details|is not supported in this region|model identifier is invalid|on-demand throughput/i.test(message)) {
    return 'Model not enabled for this account or region (or the model id is not known there).'
  }
  if (/AccessDenied/i.test(type)) return 'Not permitted (AWS gave no more than the message above).'
  if (/Validation|Serialization|BadRequest/i.test(type) || result.status === 400) {
    return 'Request malformed: AWS understood who is asking but not what was sent.'
  }
  if (/Throttling|ServiceUnavailable|InternalServer|ModelTimeout|ModelStreamError|ModelNotReady|ServiceQuota/i.test(type) || result.status >= 500) {
    return 'AWS-side trouble (busy, quota or a fault), not a question of how the request is made.'
  }
  if (result.local) return 'No answer from AWS: the attempt failed on this machine before or while connecting.'
  return 'Refused, for a reason this check does not know; AWS\'s words are above.'
}

function worked(result) {
  return result.status === 200 && !result.errorType && (result.answered || result.firstEventMs != null)
}

/** AWS error bodies are `{"message": "..."}` (sometimes `Message`). */
function messageOf(body) {
  try {
    const parsed = JSON.parse(body)
    return parsed.message ?? parsed.Message ?? body
  } catch {
    return body
  }
}

// ── The conversation, as events ────────────────────────────────────────

function openingEvents({ voice, prompt, audio, rate }) {
  const system = crypto.randomUUID()
  return [
    {
      sessionStart: {
        inferenceConfiguration: { maxTokens: 1024, topP: 0.9, temperature: 0.7 },
        turnDetectionConfiguration: { endpointingSensitivity: 'HIGH' },
      },
    },
    {
      promptStart: {
        promptName: prompt,
        textOutputConfiguration: { mediaType: 'text/plain' },
        audioOutputConfiguration: {
          mediaType: 'audio/lpcm',
          sampleRateHertz: 24000,
          sampleSizeBits: 16,
          channelCount: 1,
          voiceId: voice,
          encoding: 'base64',
          audioType: 'SPEECH',
        },
      },
    },
    ...textBlock(prompt, system, 'SYSTEM', false, SYSTEM),
    {
      contentStart: {
        promptName: prompt,
        contentName: audio,
        type: 'AUDIO',
        interactive: true,
        role: 'USER',
        audioInputConfiguration: {
          mediaType: 'audio/lpcm',
          sampleRateHertz: rate,
          sampleSizeBits: 16,
          channelCount: 1,
          audioType: 'SPEECH',
          encoding: 'base64',
        },
      },
    },
  ]
}

function textBlock(prompt, content, role, interactive, text) {
  return [
    {
      contentStart: {
        promptName: prompt,
        contentName: content,
        type: 'TEXT',
        interactive,
        role,
        textInputConfiguration: { mediaType: 'text/plain' },
      },
    },
    { textInput: { promptName: prompt, contentName: content, content: text } },
    { contentEnd: { promptName: prompt, contentName: content } },
  ]
}

/** What goes up, as the endless input the SDK reads from. */
class Feed {
  queue = []
  closed = false
  wake = null
  push(event) {
    this.queue.push(event)
    this.wake?.()
  }
  close() {
    this.closed = true
    this.wake?.()
  }
  async *[Symbol.asyncIterator]() {
    const encoder = new TextEncoder()
    for (;;) {
      while (this.queue.length) {
        yield { chunk: { bytes: encoder.encode(JSON.stringify({ event: this.queue.shift() })) } }
      }
      if (this.closed) return
      await new Promise((resolve) => (this.wake = resolve))
      this.wake = null
    }
  }
}

/** Collects what the model says, whichever way the events arrive. */
class Heard {
  blocks = new Map()
  user = []
  planned = []
  final = []
  audio = []
  used = null
  onEvent(event) {
    if (event.contentStart) {
      const fields = event.contentStart.additionalModelFields ?? ''
      this.blocks.set(event.contentStart.contentId, {
        role: event.contentStart.role,
        speculative: String(fields).includes('SPECULATIVE'),
      })
    } else if (event.textOutput) {
      const block = this.blocks.get(event.textOutput.contentId)
      const text = event.textOutput.content ?? ''
      if (!block || text.includes('"interrupted"')) return
      this.said(block.role === 'USER' ? 'user' : 'model', text, !block.speculative)
    } else if (event.audioOutput) {
      this.audio.push(Buffer.from(event.audioOutput.content ?? '', 'base64'))
      return true
    } else if (event.usageEvent) {
      const total = event.usageEvent.details?.total
      this.used = {
        speechIn: total?.input?.speechTokens ?? 0,
        textIn: total?.input?.textTokens ?? 0,
        speechOut: total?.output?.speechTokens ?? 0,
        textOut: total?.output?.textTokens ?? 0,
      }
    }
    return false
  }
  said(who, text, done) {
    if (who === 'user') this.user.push(text)
    else (done ? this.final : this.planned).push(text)
  }
  into(result, name, out) {
    result.userSaid = this.user.join(' ')
    result.modelSaid = (this.final.length ? this.final : this.planned).join(' ')
    result.used = this.used ?? result.used
    const pcm = Buffer.concat(this.audio)
    if (pcm.length) {
      result.answered = true
      result.wav = path.join(out, `answer-${name}.wav`)
      result.wavSeconds = pcm.length / 2 / 24000
      writeWav(result.wav, pcm, 24000)
    }
  }
}

// ── Attempts 1 and 2: the AWS SDK for JavaScript ───────────────────────

async function sdkAttempt(opts, name, credential) {
  const result = { sent: [] }
  const handler = new NodeHttp2Handler({ requestTimeout: WHOLE_MS + 20_000, sessionTimeout: WHOLE_MS + 20_000 })
  const client = new BedrockRuntimeClient({
    region: opts.region,
    ...(opts.endpoint ? { endpoint: opts.endpoint } : {}),
    requestHandler: handler,
    maxAttempts: 1,
    // The SDK's own remarks stay out of the report.
    logger: { trace() {}, debug() {}, info() {}, warn() {}, error() {} },
    // With a bearer key the SDK still signs every frame with SigV4 and
    // would go looking for IAM credentials on this machine to do it. It
    // gets a made-up key instead (AWS's documented example), so that it
    // looks nowhere and the request goes out.
    ...(credential.token
      ? { token: { token: credential.token }, authSchemePreference: ['httpBearerAuth'], credentials: EXAMPLE_KEY }
      : { credentials: credential.iam, authSchemePreference: ['sigv4'] }),
  })
  client.middlewareStack.add(
    (next) => async (args) => {
      const request = args.request
      const authorization = request.headers.authorization ?? request.headers.Authorization ?? ''
      result.sent.push(
        `POST ${request.protocol}//${request.hostname}${request.port ? `:${request.port}` : ''}${request.path}`,
        `Authorization: ${authorization.split(' ')[0]} [hidden]; x-amz-content-sha256: ${request.headers['x-amz-content-sha256'] ?? '(none)'}; frames ${authorization.startsWith('AWS4') ? 'each signed' : 'signed with a made-up key (the SDK cannot send them unsigned)'}`,
      )
      const output = await next(args)
      result.status = output.response.statusCode
      result.requestId = output.response.headers['x-amzn-requestid']
      if (output.response.statusCode !== 200) result.errorType = output.response.headers['x-amzn-errortype']
      return output
    },
    { step: 'finalizeRequest', priority: 'low', name: 'voiceCheckRecorder' },
  )

  const rate = 16000
  const prompt = crypto.randomUUID()
  const audio = crypto.randomUUID()
  const feed = new Feed()
  for (const event of openingEvents({ voice: opts.voice, prompt, audio, rate })) feed.push(event)
  const heard = new Heard()
  let microphone
  const started = Date.now()
  try {
    // The microphone runs from the start: the SDK hands the stream over
    // only once the first frame of the answer is there.
    if (!opts.handshakeOnly) {
      const made = speech(rate)
      result.sentSpeech = describeSent(rate)
      if (!made) for (const event of textBlock(prompt, crypto.randomUUID(), 'USER', true, SENTENCE)) feed.push(event)
      const pcm = made?.pcm ?? Buffer.alloc(0)
      const chunk = (rate * 2 * 32) / 1000
      let at = 0
      microphone = setInterval(() => {
        const piece = at < pcm.length ? pcm.subarray(at, at + chunk) : Buffer.alloc(chunk)
        at += chunk
        feed.push({ audioInput: { promptName: prompt, contentName: audio, content: piece.toString('base64') } })
      }, 32)
    }
    const response = await within(
      client.send(new InvokeModelWithBidirectionalStreamCommand({ modelId: opts.model, body: feed })),
      opts.handshakeOnly ? HANDSHAKE_ONLY_MS : FIRST_EVENT_MS,
      null,
    )
    result.status ??= response.$metadata.httpStatusCode
    result.requestId ??= response.$metadata.requestId

    const events = response.body[Symbol.asyncIterator]()
    let lastAudio = null
    for (;;) {
      const now = Date.now()
      const limit = result.firstEventMs == null ? (opts.handshakeOnly ? HANDSHAKE_ONLY_MS : FIRST_EVENT_MS) : WHOLE_MS
      let until = started + limit
      if (lastAudio) until = Math.min(until, lastAudio + QUIET_AFTER_ANSWER_MS)
      if (until <= now) break
      const next = await within(events.next(), until - now, null).catch((error) => {
        if (error === TIMED_OUT) return TIMED_OUT
        throw error
      })
      if (next === TIMED_OUT || next.done) break
      const bytes = next.value?.chunk?.bytes
      if (!bytes) continue
      result.firstEventMs ??= Date.now() - started
      if (heard.onEvent(JSON.parse(Buffer.from(bytes).toString('utf8')).event ?? {})) lastAudio = Date.now()
      if (opts.handshakeOnly) break
    }
  } catch (error) {
    if (error === TIMED_OUT) {
      // Connected or not, nothing more came in the time allowed.
      if (!result.status) {
        result.local = true
        result.message = 'AWS did not answer in time'
      }
    } else {
      noteError(result, error)
    }
  } finally {
    clearInterval(microphone)
    feed.push({ contentEnd: { promptName: prompt, contentName: audio } })
    feed.push({ promptEnd: { promptName: prompt } })
    feed.push({ sessionEnd: {} })
    feed.close()
    await new Promise((resolve) => setTimeout(resolve, 500))
    client.destroy()
    handler.destroy()
  }
  if (result.status !== 200) delete result.sentSpeech
  heard.into(result, name, opts.out)
  return result
}

function noteError(result, error) {
  if (error?.$metadata?.httpStatusCode) result.status ??= error.$metadata.httpStatusCode
  result.requestId ??= error?.$metadata?.requestId
  result.errorType ??= error?.name && error.name !== 'Error' ? error.name : undefined
  result.message = error?.message ?? String(error)
  if (!result.status) result.local = true
  else if (result.status === 200) result.errorType ??= 'error during the session'
}

const TIMED_OUT = Symbol('timed out')
function within(promise, ms, message) {
  let timer
  return Promise.race([
    promise,
    new Promise((_, reject) => {
      timer = setTimeout(() => reject(message ? new Error(message) : TIMED_OUT), ms)
    }),
  ]).finally(() => clearTimeout(timer))
}

// ── Attempts 3 and 4: Rust ─────────────────────────────────────────────

let rustBinary
/** Builds the Rust half once. Returns a reason when it cannot be used. */
function buildRust() {
  if (rustBinary !== undefined) return rustBinary
  const crate = path.join(HERE, 'selu-adapter')
  try {
    execFileSync('cargo', ['--version'], { stdio: 'ignore' })
  } catch {
    return (rustBinary = { missing: 'Rust (`cargo`) is not installed here, and this attempt runs Rust code' })
  }
  const lock = path.join(crate, 'Cargo.lock')
  const serverLock = path.join(HERE, '..', '..', 'Cargo.lock')
  // Start from the server's lock file so the same versions are built.
  if (!fs.existsSync(lock) && fs.existsSync(serverLock)) fs.copyFileSync(serverLock, lock)
  process.stdout.write('   (building the Rust half; the first time takes a minute or two)\n')
  try {
    execFileSync('cargo', ['build', '--release', '--quiet'], { cwd: crate, stdio: ['ignore', 'pipe', 'pipe'] })
  } catch (error) {
    const lines = safe(String(error.stderr ?? error.message)).trim().split('\n')
    const first = lines.find((line) => line.startsWith('error')) ?? lines[0]
    return (rustBinary = {
      missing: `the Rust half did not build — if Selu's adapter (crates/selu-orchestrator/src/voice/nova_sonic.rs) has changed since 2026-12-19, the stand-in types in tools/voice-check/selu-adapter/src/voice/link.rs need to follow. First error: ${first}`,
    })
  }
  return (rustBinary = { file: path.join(crate, 'target', 'release', 'selu-voice-check-adapter') })
}

/** Runs the Rust half and hands back the lines it wrote. */
async function runRust(binary, mode, opts, env) {
  const made = opts.handshakeOnly ? null : speech(24000)
  const pcmOut = path.join(work(), `answer-${mode}.pcm`)
  let pcmIn = ''
  if (made) {
    pcmIn = path.join(work(), 'sentence-24000.pcm')
    fs.writeFileSync(pcmIn, made.pcm)
  }
  const child = spawn(binary, [mode], {
    stdio: ['ignore', 'pipe', 'pipe'],
    env: {
      PATH: process.env.PATH,
      HOME: process.env.HOME,
      VC_REGION: opts.region,
      VC_MODEL: opts.model,
      VC_VOICE: opts.voice,
      VC_SYSTEM: SYSTEM,
      VC_PCM_IN: pcmIn,
      VC_TEXT: opts.handshakeOnly || made ? '' : SENTENCE,
      VC_PCM_OUT: pcmOut,
      VC_FRONT: opts.front ? '1' : '',
      ...env,
    },
  })
  const lines = []
  const heard = new Heard()
  const started = Date.now()
  let firstEventMs
  let stderr = ''
  child.stderr.on('data', (data) => (stderr += data))
  for await (const line of readline.createInterface({ input: child.stdout })) {
    let parsed
    try {
      parsed = JSON.parse(line)
    } catch {
      continue
    }
    lines.push(parsed)
    if (parsed.type === 'first_event') {
      firstEventMs = Date.now() - started
      if (opts.handshakeOnly) child.kill()
    } else if (parsed.type === 'said') heard.said(parsed.who, parsed.text, parsed.done)
    else if (parsed.type === 'used') {
      heard.used = { speechIn: parsed.speech_in ?? 0, textIn: parsed.text_in ?? 0, speechOut: parsed.speech_out ?? 0, textOut: parsed.text_out ?? 0 }
    }
  }
  await new Promise((resolve) => (child.exitCode === null && !child.killed ? child.once('close', resolve) : resolve()))
  if (fs.existsSync(pcmOut)) heard.audio.push(fs.readFileSync(pcmOut))
  return { lines, heard, firstEventMs, stderr, sentSpeech: opts.handshakeOnly ? undefined : describeSent(24000) }
}

async function seluAttempt(opts, binary, iam) {
  // Straight to AWS: the adapter signs the address it calls, so nothing can
  // stand in between. What AWS refuses with is in the adapter's own log
  // line (status, error type, body) — the line the server writes too.
  const result = {
    sent: [
      `POST ${opts.endpoint ?? `https://bedrock-runtime.${opts.region}.amazonaws.com`}/model/${opts.model.replace(':', '%3A')}/invoke-with-bidirectional-stream`,
      "Authorization: AWS4-HMAC-SHA256 [hidden], over the hash of an empty body (as AWS's Rust SDK signs it); every frame inside a signed envelope (:date, :chunk-signature)",
    ],
  }
  const ran = await runRust(binary, 'adapter', opts, {
    AWS_ACCESS_KEY_ID: iam.accessKeyId,
    AWS_SECRET_ACCESS_KEY: iam.secretAccessKey,
    VC_ENDPOINT: opts.endpoint ?? '',
  })
  const refused = ran.lines.find((line) => line.type === 'refused')
  const connected = ran.lines.find((line) => line.type === 'connected')
  const failed = ran.lines.find((line) => line.type === 'error')
  const closed = ran.lines.find((line) => line.type === 'closed')
  // The adapter's log, as the server would write it.
  const logged = safe(ran.stderr)
    .split('\n')
    .filter((line) => line.includes('refused') || line.includes('WARN') || line.includes('ERROR'))
    .map((line) => line.trim())
  if (refused) {
    // `… status=403 error_type="AccessDeniedException" body={"message":"…"} reason="…"`
    const line = logged.findLast((entry) => entry.includes('refused the connection')) ?? ''
    const status = Number(line.match(/\bstatus=(\d+)/)?.[1])
    result.adapterSays = refused.adapter_says
    result.status = status || undefined
    result.errorType = line.match(/\berror_type="([^"]*)"/)?.[1] || 'refused when connecting'
    result.message = messageOf(line.match(/\bbody=(.*?)(?: reason="?\w+"?)?$/)?.[1] ?? '') || refused.adapter_says
    if (!status) result.local = true
  } else if (connected) {
    result.status = 200
    result.firstEventMs = ran.firstEventMs
    result.sentSpeech = ran.sentSpeech
    if (closed && closed.reason !== 'closed' && !ran.heard.audio.length) {
      result.errorType = 'error during the session'
      result.message = `the adapter closed the conversation: ${closed.reason}${logged.length ? ` — ${logged.at(-1)}` : ''}`
    }
  } else {
    result.local = true
    result.message = failed?.message ?? (safe(ran.stderr).trim().split('\n').pop() || 'the adapter ended without a word')
  }
  ran.heard.into(result, 'selu', opts.out)
  if (opts.front && connected) {
    // A voice in front: every turn has to be handed over, and what comes back is what is said.
    const handed = ran.lines.filter((line) => line.type === 'handed_over')
    // Who handed over says whether Amazon's forced tool choice held: "voice" is the model's own
    // call, "server" means the model spoke or did nothing and the server took the words itself.
    const byVoice = handed.filter((line) => line.by !== 'server').length
    const byServer = handed.length - byVoice
    // What the model said by itself is not passed on; the adapter's log counts it.
    const withheld = safe(ran.stderr).split('\n').filter((line) => line.includes('withheld what the voice said by itself')).length
    const kept = [...safe(ran.stderr).matchAll(/kept_to="?([0-9.]+)"?.*the voice says what it was given/g)].map((found) => found[1])
    result.front = handed.length
      ? `handed over ${handed.length} time(s): ${byVoice} by the model's own call, ${byServer} by the server without it; ` +
        `${withheld} sentence(s) of the model's own withheld; ` +
        `kept to the given words: ${kept.length ? kept.join(', ') : 'nothing of them was said'}; ` +
        `given to say: "${handed[0].answered_with}" — compare with what the model said`
      : 'the turn was NOT handed over, neither by the model nor by the server: no words of the person were recognised'
  }
  return result
}

async function signedAttempt(opts, binary, iam) {
  const result = {
    sent: [
      `POST ${opts.endpoint ?? `https://bedrock-runtime.${opts.region}.amazonaws.com`}/model/${opts.model.replace(':', '%3A')}/invoke-with-bidirectional-stream`,
      'Authorization: AWS4-HMAC-SHA256 [hidden]; x-amz-content-sha256: STREAMING-AWS4-HMAC-SHA256-EVENTS; Selu\'s frames, each inside a signed envelope (:date, :chunk-signature)',
    ],
  }
  const ran = await runRust(binary, 'signed', opts, {
    AWS_ACCESS_KEY_ID: iam.accessKeyId,
    AWS_SECRET_ACCESS_KEY: iam.secretAccessKey,
    AWS_SESSION_TOKEN: iam.sessionToken ?? '',
    VC_ENDPOINT: opts.endpoint ?? '',
  })
  const refused = ran.lines.find((line) => line.type === 'refused')
  const connected = ran.lines.find((line) => line.type === 'connected')
  const exception = ran.lines.find((line) => line.type === 'exception')
  const failed = ran.lines.find((line) => line.type === 'error')
  if (refused) {
    result.status = refused.status
    result.errorType = refused.error_type
    result.requestId = refused.request_id
    result.message = messageOf(refused.body)
  } else if (connected) {
    result.status = connected.status
    result.requestId = connected.request_id
    result.firstEventMs = ran.firstEventMs
    result.sentSpeech = ran.sentSpeech
    if (exception) {
      result.errorType = exception.error_type ?? 'error during the session'
      result.message = messageOf(exception.body)
    }
  } else {
    result.local = true
    result.message = failed?.message ?? (safe(ran.stderr).trim().split('\n').pop() || 'ended without a word')
  }
  ran.heard.into(result, 'signed', opts.out)
  return result
}

// ── The report ─────────────────────────────────────────────────────────

function row(label, text) {
  const [first, ...rest] = safe(text).split('\n')
  console.log(`   ${label.padEnd(9)} ${first}`)
  for (const line of rest) console.log(`   ${''.padEnd(9)} ${line}`)
}

function show(result) {
  if (result.skipped) {
    row('Skipped', result.skipped)
    return
  }
  if (result.sent?.length) row('Sent', result.sent.join('\n'))
  if (result.status) {
    const first = result.firstEventMs != null ? `, first event from the model after ${(result.firstEventMs / 1000).toFixed(1)} s` : ''
    row('Answer', `HTTP ${result.status}${first}`)
  } else row('Answer', 'none')
  if (result.errorType) row('Error', result.errorType.split(':')[0])
  if (result.message) row('Message', result.message)
  if (result.requestId) row('Request', result.requestId)
  if (result.adapterSays) row('Selu says', result.adapterSays)
  if (result.sentSpeech) row('Spoken', result.sentSpeech)
  if (result.front) row('In front', result.front)
  if (result.userSaid) row('It heard', `"${result.userSaid}"`)
  if (result.modelSaid) row('It said', `"${result.modelSaid}"`)
  if (result.wav) row('Audio', `${result.wav} (${result.wavSeconds.toFixed(1)} s)`)
  if (result.used) {
    const used = result.used
    row('Used', `tokens — speech in ${used.speechIn}, text in ${used.textIn}, speech out ${used.speechOut}, text out ${used.textOut}`)
  }
  row('Reading', reading(result))
}

async function main() {
  const opts = options()
  const { found, from, fileUsed } = CREDENTIALS
  const token = found.AWS_BEARER_TOKEN_BEDROCK
  const iam = await iamCredentials()

  console.log('Selu voice check — Amazon Nova 2 Sonic on Bedrock')
  console.log(`Region ${opts.region}, model ${opts.model}, voice ${opts.voice}${opts.handshakeOnly ? ', handshake only' : ''}`)
  if (!opts.endpoint) console.log(`Credentials file ${CREDENTIALS_FILE}: ${fileUsed ? 'used' : fs.existsSync(CREDENTIALS_FILE) ? 'present, nothing usable in it' : 'not there'}`)
  console.log(`  Bedrock API key (bearer): ${token ? `present, from ${from.AWS_BEARER_TOKEN_BEDROCK}` : 'none'}`)
  console.log(`  IAM credentials (SigV4):  ${iam.value ? iam.kind : 'none'}`)
  console.log()

  const plan = [
    {
      name: 'sdk-key',
      title: 'AWS SDK for JavaScript, with the Bedrock API key (bearer)',
      run: () => {
        if (opts.endpoint) return { skipped: 'not part of the self-test' }
        return token ? sdkAttempt(opts, 'sdk-key', { token }) : { skipped: 'no Bedrock API key: set AWS_BEARER_TOKEN_BEDROCK' }
      },
    },
    {
      name: 'sdk-iam',
      title: 'AWS SDK for JavaScript, with IAM credentials (SigV4)',
      run: () => (iam.value ? sdkAttempt(opts, 'sdk-iam', { iam: iam.value }) : { skipped: iam.missing }),
    },
    {
      name: 'selu',
      title: "Selu's own adapter, as it is in this repository (its real code, driven from a small Rust program), with an IAM access key (SigV4)",
      run: () => {
        if (!iam.value) return { skipped: iam.missing }
        if (iam.value.sessionToken) {
          return { skipped: "Selu's voice settings hold an access key of an IAM user (key ID and secret), not temporary credentials with a session token" }
        }
        const rust = buildRust()
        return rust.missing ? { skipped: rust.missing } : seluAttempt(opts, rust.file, iam.value)
      },
    },
    {
      name: 'signed',
      title: "Selu's frames, signed independently of the adapter with IAM credentials (SigV4), the body announced as AWS's JavaScript SDK does",
      run: () => {
        if (!iam.value) return { skipped: iam.missing }
        const rust = buildRust()
        return rust.missing ? { skipped: rust.missing } : signedAttempt(opts, rust.file, iam.value)
      },
    },
  ]

  const results = []
  let number = 0
  for (const attempt of plan) {
    number += 1
    if (!opts.only.includes(attempt.name)) continue
    console.log(`${number}. ${attempt.title}`)
    let result
    try {
      result = await attempt.run()
    } catch (error) {
      result = { local: true, message: error?.message ?? String(error) }
    }
    show(result)
    console.log()
    results.push({ number, ...attempt, result })
  }

  console.log('Summary')
  for (const { number, name, result } of results) {
    const state = result.skipped ? 'skipped' : worked(result) ? (result.answered ? 'WORKED (conversation)' : 'WORKED (connected)') : 'failed'
    const why = result.skipped || worked(result) ? '' : ` — ${safe(result.message ?? reading(result))}`
    console.log(`   ${number}. ${name.padEnd(8)} ${state}${why}`)
  }
  const good = results.filter(({ result }) => worked(result))
  console.log()
  if (good.length) {
    console.log(`A voice session can be opened: ${good.map(({ name }) => name).join(', ')}.`)
  } else if (!iam.value) {
    console.log('Nothing connected, and the two signed attempts could not be tried: there are no IAM credentials.')
    console.log(`Put an IAM access key into ${CREDENTIALS_FILE} (see tools/voice-check/README.md) and run this again.`)
  } else {
    console.log('Nothing connected. AWS\'s own words for each refusal are above.')
  }
  console.log('This output contains no credentials; it can be passed on as it is.')

  if (workDirectory) fs.rmSync(workDirectory, { recursive: true, force: true })
  process.exit(good.length ? 0 : 1)
}

main().catch((error) => {
  console.error(safe(error?.stack ?? error))
  process.exit(1)
})
