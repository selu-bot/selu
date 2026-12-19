// What the audio thread offers a worklet, and how Vite hands over a worklet's address.

declare const sampleRate: number

declare class AudioWorkletProcessor {
  readonly port: MessagePort
  constructor()
}

declare function registerProcessor(name: string, processor: new () => AudioWorkletProcessor): void

declare module '*?worker&url' {
  const url: string
  export default url
}
