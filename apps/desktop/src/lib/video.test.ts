import { describe, expect, it } from 'vitest'
import { codecOf, FrameCounter, unpack } from '@/lib/video'

describe('unpack', () => {
  it('reads a picture as the shell packs it', () => {
    // The same bytes as the test of `pack` in src-tauri/src/commands/screen.rs.
    const p = unpack(new Uint8Array([1, 0, 0, 0, 7, 0, 0, 0, 2, 1, 0, 0, 0, 0, 0, 0, 9, 8]).buffer)
    expect({ ...p, data: [...p.data] }).toEqual({ seq: 0x0102, key: true, delayMs: 7, data: [9, 8] })
  })
})

describe('codecOf', () => {
  it('finds the parameter set behind other units, with short or long start codes', () => {
    const delimiter = [0, 0, 0, 1, 0x09, 0x10]
    expect(codecOf(new Uint8Array([...delimiter, 0, 0, 0, 1, 0x67, 0x4d, 0x40, 0x28, 0xaa]))).toBe('avc1.4D4028')
    expect(codecOf(new Uint8Array([0, 0, 1, 0x27, 0x64, 0x00, 0x0a, 0xaa]))).toBe('avc1.64000A')
  })

  it('says nothing when there is none', () => {
    expect(codecOf(new Uint8Array([0, 0, 0, 1, 0x65, 1, 2, 3, 4, 5]))).toBeNull()
    expect(codecOf(new Uint8Array())).toBeNull()
  })
})

describe('FrameCounter', () => {
  it('counts only the last second', () => {
    const c = new FrameCounter()
    for (const t of [0, 100, 500, 1050]) c.add(t)
    expect(c.count(1050)).toBe(3)
    expect(c.count(1500)).toBe(1)
    expect(c.count(5000)).toBe(0)
  })
})
