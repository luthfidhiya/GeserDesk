// The sequence parameter set of an H.264 stream, made to say that pictures come in the
// order they are shown.
//
// Encoders may leave that out. A decoder then has to expect pictures out of order and keeps
// some back; WebKitGTK's does. The server waits for an answer after three pictures, so
// neither would ever go on and the screen stayed black.

/** Profiles whose set also describes the colour format. */
const WITH_FORMAT = new Set([100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135])

class Bits {
  readonly out: number[] = []
  private at = 0
  private readonly from: number[]

  constructor(bytes: number[]) {
    this.from = bytes
  }

  /** The next bits, which are also copied to `out`. */
  u(n: number): number {
    let v = 0
    for (let i = 0; i < n; i++) {
      const byte = this.from[this.at >> 3]
      if (byte === undefined) throw new RangeError('the parameter set ends early')
      const bit = (byte >> (7 - (this.at & 7))) & 1
      this.at++
      this.out.push(bit)
      v = v * 2 + bit
    }
    return v
  }

  /** An unsigned number of any length (Exp-Golomb). */
  ue(): number {
    let zeros = 0
    while (this.u(1) === 0) if (++zeros > 32) throw new RangeError('not a number')
    return 2 ** zeros - 1 + this.u(zeros)
  }

  se(): number {
    const v = this.ue()
    return v % 2 ? (v + 1) / 2 : -v / 2
  }

  putUe(v: number) {
    const bits = (v + 1).toString(2)
    this.out.push(...Array<number>(bits.length - 1).fill(0), ...[...bits].map(Number))
  }
}

function skipScalingList(b: Bits, size: number) {
  let last = 8
  let next = 8
  for (let i = 0; i < size; i++) {
    if (next !== 0) next = (last + b.se() + 256) % 256
    last = next === 0 ? last : next
  }
}

function skipHrd(b: Bits) {
  const count = b.ue() + 1
  b.u(8)
  for (let i = 0; i < count; i++) {
    b.ue()
    b.ue()
    b.u(1)
  }
  b.u(20)
}

/** The set's bytes (from its header, without escapes) with the promise added; null when it is there already. */
function promise(bytes: number[]): number[] | null {
  const b = new Bits(bytes)
  b.u(8)
  const profile = b.u(8)
  b.u(16)
  b.ue()
  if (WITH_FORMAT.has(profile)) {
    const format = b.ue()
    if (format === 3) b.u(1)
    b.ue()
    b.ue()
    b.u(1)
    if (b.u(1)) for (let i = 0; i < (format === 3 ? 12 : 8); i++) if (b.u(1)) skipScalingList(b, i < 6 ? 16 : 64)
  }
  b.ue()
  const order = b.ue()
  if (order === 0) b.ue()
  else if (order === 1) {
    b.u(1)
    b.se()
    b.se()
    for (let n = b.ue(); n > 0; n--) b.se()
  }
  const references = b.ue()
  b.u(1)
  b.ue()
  b.ue()
  if (!b.u(1)) b.u(1)
  b.u(1)
  if (b.u(1)) for (let i = 0; i < 4; i++) b.ue()

  if (b.u(1)) {
    if (b.u(1) && b.u(8) === 255) b.u(32)
    if (b.u(1)) b.u(1)
    if (b.u(1)) {
      b.u(4)
      if (b.u(1)) b.u(24)
    }
    if (b.u(1)) {
      b.ue()
      b.ue()
    }
    if (b.u(1)) b.u(65)
    const nal = b.u(1)
    if (nal) skipHrd(b)
    const vcl = b.u(1)
    if (vcl) skipHrd(b)
    if (nal || vcl) b.u(1)
    b.u(1)
    if (b.u(1)) return null
    b.out.pop()
  } else {
    // No such part at all: one with nothing in it but this.
    b.out.pop()
    b.out.push(1, 0, 0, 0, 0, 0, 0, 0, 0)
  }
  b.out.push(1, 1)
  // Bytes a picture, bits a block, how far things move: no limits said. Then none out of
  // order, and no more kept than are referred to.
  for (const v of [0, 0, 16, 16, 0, references]) b.putUe(v)
  b.out.push(1)
  while (b.out.length % 8) b.out.push(0)
  const bytesOut: number[] = []
  for (let i = 0; i < b.out.length; i += 8) bytesOut.push(b.out.slice(i, i + 8).reduce((v, bit) => v * 2 + bit, 0))
  return bytesOut
}

/** Where the set is in a picture (Annex B): from its header to the next start code. */
function find(data: Uint8Array): [number, number] | null {
  let start = -1
  for (let i = 0; i + 3 < data.length; i++) {
    if (data[i] !== 0 || data[i + 1] !== 0) continue
    if (start >= 0 && data[i + 2] <= 1) return [start, i]
    if (start < 0 && data[i + 2] === 1 && (data[i + 3] & 0x1f) === 7) start = i + 3
  }
  return start >= 0 ? [start, data.length] : null
}

/** The same picture, saying that none comes out of order. As it was when it cannot be read. */
export function inOrder(data: Uint8Array<ArrayBuffer>): Uint8Array<ArrayBuffer> {
  const place = find(data)
  if (!place) return data
  const [start, end] = place
  // Inside a unit 0 0 3 stands for 0 0, so that no start code appears there by accident.
  const plain: number[] = []
  for (let i = start, zeros = 0; i < end; i++) {
    if (zeros >= 2 && data[i] === 3) {
      zeros = 0
      continue
    }
    zeros = data[i] === 0 ? zeros + 1 : 0
    plain.push(data[i])
  }
  let changed: number[] | null
  try {
    changed = promise(plain)
  } catch {
    return data
  }
  if (!changed) return data
  const escaped: number[] = []
  let zeros = 0
  for (const byte of changed) {
    if (zeros >= 2 && byte <= 3) {
      escaped.push(3)
      zeros = 0
    }
    zeros = byte === 0 ? zeros + 1 : 0
    escaped.push(byte)
  }
  const out = new Uint8Array(start + escaped.length + data.length - end)
  out.set(data.subarray(0, start))
  out.set(escaped, start)
  out.set(data.subarray(end), start + escaped.length)
  return out
}
