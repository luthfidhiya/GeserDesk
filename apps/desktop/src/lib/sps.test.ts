import { expect, test } from 'vitest'
import { inOrder } from '@/lib/sps'

const bytes = (hex: string) => new Uint8Array(hex.trim().split(/\s+/).map((b) => parseInt(b, 16)))
const START = '00 00 00 01 '
const REST = ' 00 00 00 01 68 ee 3c 80 00 00 01 65 88 84 00 10'

// As Intel's encoder and x264 made them. ffmpeg's `trace_headers` read the changed one as
// "max_num_reorder_frames = 0, max_dec_frame_buffering = 1".
const INTEL = '67 4d 40 1f 9e 21 00 a0 0b 67 fe 00 02 00 02 20 00 00 03 00 20 00 00 07 92 80'
const INTEL_IN_ORDER = '67 4d 40 1f 9e 21 00 a0 0b 67 fe 00 02 00 02 20 00 00 03 00 20 00 00 07 93 e1 10 8d 40'
const X264 = '67 4d 40 28 d9 00 78 02 27 e5 c0 5a 80 80 80 a0 00 00 03 00 20 00 00 07 91 e3 06 49'

test('a stream that does not say so is made to say its pictures come in order', () => {
  expect(inOrder(bytes(START + INTEL + REST))).toEqual(bytes(START + INTEL_IN_ORDER + REST))
})

test('one that says so already is left as it is', () => {
  for (const set of [X264, INTEL_IN_ORDER]) {
    const picture = bytes(START + set + REST)
    expect(inOrder(picture)).toBe(picture)
  }
})

test('a set without the optional part gets one', () => {
  // Baseline, 640x480, nothing optional: it is longer after, and then complete.
  const picture = bytes(START + '67 42 00 1e f4 05 01 e8' + REST)
  const once = inOrder(picture)
  expect(once.length).toBeGreaterThan(picture.length)
  expect(inOrder(once)).toBe(once)
})

test('what cannot be read is passed on untouched', () => {
  for (const hex of ['', '00 00 01', START + '65 88 84', START + '67 4d', START + '67 ff ff ff ff ff']) {
    const picture = hex ? bytes(hex) : new Uint8Array()
    expect(inOrder(picture)).toBe(picture)
  }
})
