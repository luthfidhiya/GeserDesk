// Pictures of the server's screen: read from the shell, decoded, and drawn.

import { inOrder } from '@/lib/sps'
import type { Size } from '@/types'

export interface Picture {
  seq: number
  /** It can be decoded without the ones before it. */
  key: boolean
  /** From the capture until the server knew it was shown, of a recent picture. */
  delayMs: number
  /** H.264, Annex B. */
  data: Uint8Array<ArrayBuffer>
}

const HEADER = 16

/** A picture as `commands/screen.rs` packs it. */
export function unpack(buffer: ArrayBuffer): Picture {
  const head = new DataView(buffer, 0, HEADER)
  return {
    key: head.getUint8(0) === 1,
    delayMs: head.getUint32(4, true),
    seq: Number(head.getBigUint64(8, true)),
    data: new Uint8Array(buffer, HEADER),
  }
}

/**
 * The codec string (`avc1.4D4028`) of a key frame: the three bytes after the header of
 * its sequence parameter set (NAL type 7). None when there is no such set in it.
 */
export function codecOf(data: Uint8Array): string | null {
  for (let i = 0; i + 6 < data.length; i++) {
    if (data[i] === 0 && data[i + 1] === 0 && data[i + 2] === 1 && (data[i + 3] & 0x1f) === 7) {
      const hex = [...data.subarray(i + 4, i + 7)].map((b) => b.toString(16).padStart(2, '0'))
      return `avc1.${hex.join('').toUpperCase()}`
    }
  }
  return null
}

/** How many pictures were shown in the last second. */
export class FrameCounter {
  private times: number[] = []

  add(now: number) {
    this.times.push(now)
    this.count(now)
  }

  count(now: number): number {
    while (this.times.length > 0 && now - this.times[0] >= 1000) this.times.shift()
    return this.times.length
  }
}

interface Events {
  /** The picture is drawn; the server may send another. */
  shown: (seq: number) => void
  /** Nothing can be decoded until a key frame comes. */
  needKey: () => void
  /** This machine cannot decode the picture at all. */
  failed: (why: string) => void
}

/** Decoders that broke one after another, with no picture in between, before giving up. */
const GIVE_UP = 4

/** Draws the pictures it is given on a canvas. */
export class Player {
  private readonly canvas: HTMLCanvasElement
  private readonly events: Events
  private readonly paint: CanvasRenderingContext2D | null
  private decoder: VideoDecoder | null = null
  private codec = ''
  private broken = 0
  private closed = false

  constructor(canvas: HTMLCanvasElement, events: Events) {
    this.canvas = canvas
    this.events = events
    this.paint = canvas.getContext('2d', { alpha: false, desynchronized: true })
  }

  /** Pictures of this size follow, beginning with a key frame. */
  start(size: Size) {
    this.reset()
    this.canvas.width = size.w
    this.canvas.height = size.h
  }

  show(p: Picture) {
    if (this.closed) return
    const codec = p.key ? codecOf(p.data) : null
    if (codec && (codec !== this.codec || !this.decoder)) this.open(codec)
    if (!this.decoder) {
      // Skipped, but it did arrive: without an answer the server would wait for one.
      this.events.shown(p.seq)
      if (!p.key) this.events.needKey()
      return
    }
    try {
      // The picture's number travels as its time, and comes back on what is decoded from it.
      this.decoder.decode(new EncodedVideoChunk({ type: p.key ? 'key' : 'delta', timestamp: p.seq, data: p.key ? inOrder(p.data) : p.data }))
    } catch (e) {
      this.lost(e)
      this.events.shown(p.seq)
    }
  }

  close() {
    this.closed = true
    this.reset()
  }

  private open(codec: string) {
    this.reset()
    const decoder: VideoDecoder = new VideoDecoder({
      output: (frame) => {
        // A decoder that was replaced may still have some to give.
        if (decoder === this.decoder) {
          this.broken = 0
          this.paint?.drawImage(frame, 0, 0, this.canvas.width, this.canvas.height)
        }
        const seq = frame.timestamp
        frame.close()
        if (!this.closed) this.events.shown(seq)
      },
      error: (e) => {
        if (decoder === this.decoder) this.lost(e)
      },
    })
    decoder.configure({
      codec,
      optimizeForLatency: true,
      // Said here as well as in the stream: without it, small pictures are taken for
      // standard definition and their colours come out slightly off.
      colorSpace: { primaries: 'bt709', transfer: 'bt709', matrix: 'bt709', fullRange: false },
    })
    this.decoder = decoder
    this.codec = codec
  }

  private lost(e: unknown) {
    this.reset()
    if (this.closed) return
    this.broken += 1
    if (this.broken >= GIVE_UP) this.events.failed(e instanceof Error ? e.message : String(e))
    else this.events.needKey()
  }

  private reset() {
    const old = this.decoder
    this.decoder = null
    this.codec = ''
    if (old && old.state !== 'closed') old.close()
  }
}
